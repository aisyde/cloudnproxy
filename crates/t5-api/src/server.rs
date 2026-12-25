//! HTTP 服务装配、鉴权中间件、严格监听解析与优雅退出。

use crate::auth::{bearer_token, Authenticator, Claims};
use crate::cors::{cors_middleware, CorsConfig};
use crate::error::ApiError;
use crate::json::is_api_path;
use crate::routes;
use crate::static_files;
use crate::trusted_proxy::TrustedProxies;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::Router;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;
use t5_core::Controller;

pub struct AppState {
    pub ctrl: Controller,
    pub auth: Arc<Authenticator>,
    pub trusted_proxies: Arc<TrustedProxies>,
    pub serve_static: bool,
    pub static_dir: Option<String>,
    pub shutdown: watch::Receiver<bool>,
}

impl Clone for AppState {
    fn clone(&self) -> Self {
        Self {
            ctrl: self.ctrl.clone(),
            auth: self.auth.clone(),
            trusted_proxies: self.trusted_proxies.clone(),
            serve_static: self.serve_static,
            static_dir: self.static_dir.clone(),
            shutdown: self.shutdown.clone(),
        }
    }
}

/// 严格解析 `[web].listen`，绝不回退到 `0.0.0.0`（保留给测试与兜底校验）。
/// 返回 `(host, port)`；host 可能是 IP 或合法主机名（如 localhost）。
#[cfg(test)]
pub fn parse_listen_strict(listen: &str) -> Result<(String, u16), ApiError> {
    let text = listen.trim();
    if text.is_empty() || text.contains('/') || text.chars().any(char::is_whitespace) {
        return Err(ApiError::validation(format!("非法 Web 监听地址：{listen}")));
    }
    let (host, port_str) = if let Some(rest) = text.strip_prefix('[') {
        let Some((h, tail)) = rest.split_once(']') else {
            return Err(ApiError::validation(format!("IPv6 监听地址缺少右括号：{listen}")));
        };
        let Some(p) = tail.strip_prefix(':') else {
            return Err(ApiError::validation(format!("Web 监听地址缺少端口：{listen}")));
        };
        (h, p)
    } else {
        let Some((h, p)) = text.rsplit_once(':') else {
            return Err(ApiError::validation(format!("Web 监听地址缺少端口：{listen}")));
        };
        if h.contains(':') {
            return Err(ApiError::validation(format!("IPv6 监听地址需使用方括号：{listen}")));
        }
        (h, p)
    };
    if host.trim().is_empty() {
        return Err(ApiError::validation(format!("Web 监听 host 不能为空：{listen}")));
    }
    if !port_str.bytes().all(|b| b.is_ascii_digit()) || port_str.is_empty() {
        return Err(ApiError::validation(format!("Web 监听端口非法：{listen}")));
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| ApiError::validation(format!("Web 监听端口超出范围：{listen}")))?;
    Ok((host.to_string(), port))
}

pub struct ServerHandle {
    local_addr: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
    join: Option<tokio::task::JoinHandle<()>>,
}

impl ServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn abort(&self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(j) = &self.join {
            j.abort();
        }
    }

    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(join) = self.join.take() {
            let _ = join.await;
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

pub async fn require_auth(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    match authenticate(&state, req.headers()) {
        Ok(claims) => {
            if claims.pwd {
                return ApiError::password_change_required().into_response();
            }
            req.extensions_mut().insert(claims);
            next.run(req).await
        }
        Err(err) => err.into_response(),
    }
}

pub async fn require_auth_for_password_change(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    match authenticate(&state, req.headers()) {
        Ok(claims) => {
            req.extensions_mut().insert(claims);
            next.run(req).await
        }
        Err(err) => err.into_response(),
    }
}

fn authenticate(state: &AppState, headers: &axum::http::HeaderMap) -> Result<Claims, ApiError> {
    let token = bearer_token(headers).ok_or_else(|| ApiError::unauthorized("缺少或非法的 Bearer 令牌"))?;
    state
        .auth
        .verify(&token)
        .ok_or_else(|| ApiError::unauthorized("令牌无效或已过期"))
}

async fn ensure_connect_info(mut req: Request, next: Next) -> Response {
    if req.extensions().get::<ConnectInfo<SocketAddr>>().is_none() {
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 0))));
    }
    next.run(req).await
}

async fn healthz() -> impl IntoResponse {
    axum::Json(serde_json::json!({ "status": "ok" }))
}

async fn readyz() -> impl IntoResponse {
    axum::Json(serde_json::json!({ "status": "ready" }))
}

async fn method_not_allowed() -> ApiError {
    ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed", "请求方法不支持")
}

async fn fallback(method: Method, uri: Uri, State(state): State<AppState>) -> Response {
    if is_api_path(uri.path()) || (method != Method::GET && method != Method::HEAD) {
        return ApiError::not_found("not_found", "接口或资源不存在").into_response();
    }
    if state.serve_static {
        let dir = state.static_dir.as_deref();
        return static_files::serve_path(uri.path(), dir).await;
    }
    ApiError::not_found("not_found", "资源不存在").into_response()
}

pub fn build_router(state: AppState, cors: CorsConfig) -> Router {
    let v1_public = Router::new()
        .route("/api/v1/auth/state", axum::routing::get(routes::auth_state))
        .route("/api/v1/auth/login", axum::routing::post(routes::login));

    let v1_pwd_change = Router::new()
        .route(
            "/api/v1/auth/password",
            axum::routing::put(routes::change_password),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_auth_for_password_change,
        ));

    let v1_protected = routes::protected_router().route_layer(
        middleware::from_fn_with_state(state.clone(), require_auth),
    );

    Router::new()
        .route("/healthz", axum::routing::get(healthz))
        .route("/readyz", axum::routing::get(readyz))
        .merge(v1_public)
        .merge(v1_pwd_change)
        .merge(v1_protected)
        .method_not_allowed_fallback(method_not_allowed)
        .fallback(fallback)
        .with_state(state)
        .layer(middleware::from_fn(ensure_connect_info))
        .layer(middleware::from_fn_with_state(
            cors,
            |State(cors): State<CorsConfig>, req: Request, next: Next| async move {
                cors_middleware(cors, req, next).await
            },
        ))
}

pub async fn init_authenticator(ctrl: &Controller) -> Result<Arc<Authenticator>, ApiError> {
    crate::routes::init_authenticator(ctrl.clone()).await
}

pub async fn start(ctrl: Controller) -> Result<ServerHandle, ApiError> {
    let web = ctrl.config().await.web;
    let (host, port) = web.listen_parts().map_err(|m| ApiError::validation(m))?;
    let cors = CorsConfig::new(web.cors_origins.clone())
        .map_err(|e| ApiError::validation(format!("非法 CORS 配置：{}", e.detail)))?;
    let trusted = TrustedProxies::new(&web.trusted_proxies)
        .map_err(|e| ApiError::validation(format!("非法 trusted_proxies 配置：{}", e.detail)))?;

    // 先 bind 端口再初始化认证：端口冲突直接失败返回，不会生成/落盘初始密码散列。
    let listener = TcpListener::bind((host.as_str(), port)).await.map_err(|e| {
        ApiError::internal(format!("Web 监听绑定失败 {host}:{port}：{e}"))
    })?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| ApiError::internal(format!("读取监听地址失败：{e}")))?;

    // 若认证初始化失败，`?` 提前返回会自动 drop 已绑定的 listener 并释放端口。
    let auth = init_authenticator(&ctrl).await?;

    if !local_addr.ip().is_loopback() {
        ctrl.logs.warn(
            "Web 管理面监听在非回环地址且使用明文 HTTP：请通过防火墙限制来源，或使用 HTTPS 反向代理",
        );
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let state = AppState {
        ctrl: ctrl.clone(),
        auth,
        trusted_proxies: Arc::new(trusted),
        serve_static: web.serve_static,
        static_dir: if web.static_dir.trim().is_empty() {
            None
        } else {
            Some(web.static_dir.trim().to_string())
        },
        shutdown: shutdown_rx.clone(),
    };
    let app = build_router(state, cors);
    ctrl.logs.info(format!("t5d Web 地址: {local_addr} (http://{local_addr}/api/v1)"));

    let join = tokio::spawn(async move {
        let server = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
            .with_graceful_shutdown(async move {
                let mut rx = shutdown_rx;
                loop {
                    if *rx.borrow() {
                        break;
                    }
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            });
        let _ = server.await;
    });

    Ok(ServerHandle {
        local_addr,
        shutdown_tx,
        join: Some(join),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_listen_parsing_never_falls_back_to_any() {
        assert_eq!(parse_listen_strict("127.0.0.1:10110").unwrap(), ("127.0.0.1".into(), 10110));
        assert_eq!(parse_listen_strict(" [::1]:10111 ").unwrap(), ("::1".into(), 10111));
        assert_eq!(parse_listen_strict("localhost:0").unwrap(), ("localhost".into(), 0));
        for bad in ["", ":8080", "127.0.0.1", "127.0.0.1:abc", "127.0.0.1:70000", "::1:8080", "0.0.0.0:8080/path", "http://127.0.0.1:80"] {
            assert!(parse_listen_strict(bad).is_err(), "应当拒绝：{bad}");
        }
    }
}

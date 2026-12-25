//! `/api/v1` 端点处理函数。

use crate::auth::{Authenticator, Claims};
use crate::dto::*;
use crate::error::ApiError;
use crate::json::{
    parse_log_filter, parse_speed_url_delete_query, validate_speed_url, ApiJson,
};
use crate::mapping::{
    bench_result_dto, config_view, core_error, engine_status_dto, egress_dto, filter_logs,
    interface_dto, node_dto, speed_list_from_snapshot, stats_snapshot_dto, update_info_dto,
    NotFoundScope,
};
use crate::server::AppState;
use crate::sse::{spawn_forwarder, SseStream};
use crate::API_VERSION;
use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use std::net::SocketAddr;
use std::sync::Arc;
use t5_core::Controller;

pub fn protected_router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/status", get(get_status))
        .route("/api/v1/config", get(get_config).put(put_config).patch(patch_config))
        .route("/api/v1/proxy/start", post(start_proxy))
        .route("/api/v1/proxy/stop", post(stop_proxy))
        .route("/api/v1/nodes", get(get_nodes))
        .route("/api/v1/nodes/resolve", post(resolve_nodes))
        .route("/api/v1/nodes/current", put(put_current_node))
        .route("/api/v1/nodes/benchmark", post(benchmark_one))
        .route("/api/v1/benchmark-runs", post(start_benchmark_run))
        .route("/api/v1/benchmark-runs/latest", get(latest_benchmark_run))
        .route("/api/v1/benchmark-runs/{run_id}", get(get_benchmark_run))
        .route("/api/v1/speed-urls", get(get_speed_urls).delete(delete_speed_url))
        .route("/api/v1/speed-urls/current", put(put_speed_url))
        .route("/api/v1/interfaces", get(get_interfaces))
        .route("/api/v1/logs", get(get_logs).delete(clear_logs))
        .route("/api/v1/update", get(check_update))
        .route("/api/v1/system/reset", post(reset_system))
        .route("/api/v1/events", get(events))
}

// ---------------- 认证 ----------------

pub async fn auth_state(State(state): State<AppState>) -> Json<AuthState> {
    Json(AuthState {
        username: state.auth.username(),
        version: t5_core::VERSION.to_string(),
        api_version: API_VERSION.to_string(),
    })
}

pub async fn login(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ApiJson(req): ApiJson<LoginRequest>,
) -> Result<Json<LoginResult>, ApiError> {
    if req.username.trim().is_empty() || req.password.is_empty() {
        return Err(ApiError::validation("用户名与密码不能为空"));
    }
    let client_ip = state.trusted_proxies.client_ip(peer.ip(), &headers);
    state
        .auth
        .login(client_ip, &req.username, &req.password)
        .await
        .map(Json)
}

pub async fn change_password(
    State(state): State<AppState>,
    Extension(claims): Extension<Claims>,
    ApiJson(body): ApiJson<ChangePasswordRequest>,
) -> Result<Json<LoginResult>, ApiError> {
    state
        .auth
        .change_password(&claims, &body.new_password)
        .await
        .map(Json)
}

// ---------------- 状态与配置 ----------------

async fn engine_dto_of(state: &AppState) -> EngineStatusDto {
    let snap = state.ctrl.status_snapshot().await;
    let mut dto = engine_status_dto(&snap.engine, &snap.configured_node, snap.last_error);
    dto.effective_node = snap.effective_node;
    dto
}

async fn get_status(State(state): State<AppState>) -> Json<StatusPayload> {
    let snap = state.ctrl.status_snapshot().await;
    let mut engine = engine_status_dto(&snap.engine, &snap.configured_node, snap.last_error.clone());
    engine.effective_node = snap.effective_node;
    Json(StatusPayload {
        version: t5_core::VERSION.to_string(),
        api_version: API_VERSION.to_string(),
        engine,
        stats: stats_snapshot_dto(&snap.stats),
        node_count: snap.node_count,
        resolve_domain: snap.resolve_domain,
        egress: egress_dto(&snap.egress),
        active_benchmark_id: snap.active_benchmark_id,
    })
}

async fn get_config(State(state): State<AppState>) -> Json<ConfigView> {
    let cfg = state.ctrl.config().await;
    let rev = cfg.config_revision;
    Json(config_view(&cfg, rev))
}

async fn put_config(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<ConfigMutation>,
) -> Result<Json<ConfigView>, ApiError> {
    update_config(state, body, true).await
}

async fn patch_config(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<ConfigMutation>,
) -> Result<Json<ConfigView>, ApiError> {
    update_config(state, body, false).await
}

async fn update_config(
    state: AppState,
    body: ConfigMutation,
    full: bool,
) -> Result<Json<ConfigView>, ApiError> {
    let (base_rev, changes) = body.into_changes(full)?;
    let patch = crate::mapping::to_core_config_patch(changes);
    let cfg = state
        .ctrl
        .apply_config_changes(base_rev, patch)
        .await
        .map_err(|e| match e {
            // 配置字段/跨字段校验统一返回契约主口径 validation_failed（含 chain_addr 组合错误）。
            t5_core::CoreError::InvalidConfig(msg) => {
                core_error(t5_core::CoreError::Validation(msg), NotFoundScope::Generic)
            }
            other => core_error(other, NotFoundScope::Generic),
        })?;
    let rev = cfg.config_revision;
    Ok(Json(config_view(&cfg, rev)))
}

// ---------------- 引擎 ----------------

async fn start_proxy(State(state): State<AppState>) -> Result<Json<EngineStatusDto>, ApiError> {
    crate::routes_core::start_engine(&state.ctrl)
        .await
        .map_err(|e| core_error(e, NotFoundScope::Generic))?;
    Ok(Json(engine_dto_of(&state).await))
}

async fn stop_proxy(State(state): State<AppState>) -> Json<EngineStatusDto> {
    crate::routes_core::stop_engine(&state.ctrl).await;
    Json(engine_dto_of(&state).await)
}

// ---------------- 节点与测速 ----------------

fn node_list_from_snapshot(s: t5_core::NodeListSnapshot) -> NodeList {
    NodeList {
        items: s.items.iter().map(node_dto).collect(),
        configured_node: s.configured_node,
        effective_node: s.effective_node,
        revision: s.revision,
    }
}

async fn node_list_dto(state: &AppState) -> NodeList {
    node_list_from_snapshot(state.ctrl.nodes_snapshot().await)
}

async fn get_nodes(State(state): State<AppState>) -> Json<NodeList> {
    Json(node_list_dto(&state).await)
}

pub async fn resolve_nodes(
    State(state): State<AppState>,
    ApiJson(req): ApiJson<DomainRequest>,
) -> Result<Json<ResolveResult>, ApiError> {
    let outcome = state
        .ctrl
        .resolve_nodes_v1(req.domain)
        .await
        .map_err(|e| core_error(e, NotFoundScope::Node))?;
    let resolved_count = outcome.resolved_count;
    let items: Vec<NodeDto> = outcome.resolved_items.iter().map(node_dto).collect();
    Ok(Json(ResolveResult {
        domain: outcome.domain,
        resolved_count,
        resolved_items: items,
        nodes: node_list_from_snapshot(outcome.nodes),
    }))
}

fn validate_target_ip_port(req: &NodeTargetRequest) -> Result<(String, u16), ApiError> {
    let ip = req.ip.trim();
    if ip.is_empty() {
        return Err(ApiError::validation("ip 不能为空"));
    }
    let port = req.effective_port();
    if port == 0 {
        return Err(ApiError::validation("port 必须在 1-65535 之间"));
    }
    Ok((ip.to_string(), port))
}

async fn put_current_node(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<NodeTargetRequest>,
) -> Result<Json<NodeSelection>, ApiError> {
    let (ip, port) = validate_target_ip_port(&body)?;
    let sel = state
        .ctrl
        .select_node(&ip, port)
        .await
        .map_err(|e| core_error(e, NotFoundScope::Node))?;
    let snap = state.ctrl.status_snapshot().await;
    let mut engine = engine_status_dto(&snap.engine, &snap.configured_node, snap.last_error);
    engine.effective_node = snap.effective_node;
    Ok(Json(NodeSelection {
        configured_node: snap.configured_node,
        effective_node: sel.effective_node,
        engine,
        revision: sel.revision,
    }))
}

async fn benchmark_one(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<NodeTargetRequest>,
) -> Result<Json<BenchResultDto>, ApiError> {
    let (ip, port) = validate_target_ip_port(&body)?;
    let cfg_before = state.ctrl.config().await;
    let res = state
        .ctrl
        .benchmark_one_v1(&ip, port)
        .await
        .map_err(|e| core_error(e, NotFoundScope::Node))?;
    Ok(Json(bench_result_dto(&res, Some(&cfg_before.t5_auth))))
}

async fn start_benchmark_run(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<BenchmarkStartRequest>,
) -> Result<Response, ApiError> {
    let run = state
        .ctrl
        .start_batch_benchmark(body.only_missing, body.auto_pick)
        .await
        .map_err(|e| core_error(e, NotFoundScope::Generic))?;
    let dto = crate::mapping::benchmark_run_dto(&run, None);
    let location = format!("/api/v1/benchmark-runs/{}", dto.run_id);
    let mut resp = (StatusCode::ACCEPTED, Json(dto)).into_response();
    if let Ok(value) = HeaderValue::from_str(&location) {
        resp.headers_mut().insert(header::LOCATION, value);
    }
    Ok(resp)
}

async fn latest_benchmark_run(
    State(state): State<AppState>,
) -> Result<Json<BenchmarkRunDto>, ApiError> {
    state
        .ctrl
        .latest_benchmark_run()
        .await
        .map(|r| Json(crate::mapping::benchmark_run_dto(&r, None)))
        .ok_or_else(|| ApiError::not_found("benchmark_not_found", "暂无测速任务记录"))
}

async fn get_benchmark_run(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
) -> Result<Json<BenchmarkRunDto>, ApiError> {
    state
        .ctrl
        .benchmark_run(&run_id)
        .await
        .map(|r| Json(crate::mapping::benchmark_run_dto(&r, None)))
        .ok_or_else(|| ApiError::not_found("benchmark_not_found", "测速任务不存在或已过期"))
}

// ---------------- 测速链接 ----------------

async fn get_speed_urls(State(state): State<AppState>) -> Json<SpeedUrlList> {
    let snap = state.ctrl.speed_snapshot().await;
    Json(speed_list_from_snapshot(&snap))
}

async fn put_speed_url(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<SpeedUrlRequest>,
) -> Result<Json<SpeedUrlList>, ApiError> {
    let url = validate_speed_url(&body.url)?;
    state
        .ctrl
        .set_speed_url_v1(&url)
        .await
        .map_err(|e| core_error(e, NotFoundScope::SpeedUrl))?;
    let snap = state.ctrl.speed_snapshot().await;
    Ok(Json(speed_list_from_snapshot(&snap)))
}

async fn delete_speed_url(
    State(state): State<AppState>,
    uri: Uri,
) -> Result<Json<SpeedUrlList>, ApiError> {
    let q = parse_speed_url_delete_query(uri.query())?;
    state
        .ctrl
        .remove_speed_url_v1(&q.url)
        .await
        .map_err(|e| core_error(e, NotFoundScope::SpeedUrl))?;
    let snap = state.ctrl.speed_snapshot().await;
    Ok(Json(speed_list_from_snapshot(&snap)))
}

// ---------------- 网卡、日志、更新、重置 ----------------

async fn get_interfaces() -> Json<serde_json::Value> {
    let items: Vec<InterfaceInfoDto> = tokio::task::spawn_blocking(t5_core::netinfo::list_interfaces)
        .await
        .unwrap_or_default()
        .iter()
        .map(interface_dto)
        .collect();
    Json(serde_json::json!({ "items": items }))
}

async fn get_logs(State(state): State<AppState>, uri: Uri) -> Result<Json<serde_json::Value>, ApiError> {
    let filter = parse_log_filter(uri.query())?;
    let items = filter_logs(state.ctrl.logs_snapshot(), &filter);
    Ok(Json(serde_json::json!({ "items": items })))
}

async fn clear_logs(State(state): State<AppState>) -> StatusCode {
    state.ctrl.clear_logs();
    StatusCode::NO_CONTENT
}

async fn check_update(State(state): State<AppState>) -> Result<Json<UpdateInfoDto>, ApiError> {
    match state.ctrl.check_update().await {
        Ok(info) => Ok(Json(update_info_dto(&info))),
        Err(e) => Err(crate::mapping::update_error(e)),
    }
}

async fn reset_system(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<ResetRequest>,
) -> Result<Json<ResetResult>, ApiError> {
    if body.confirmation != "RESET" {
        return Err(ApiError::validation("confirmation 必须为 RESET"));
    }
    let cfg = state
        .ctrl
        .reset_v1()
        .await
        .map_err(|e| core_error(e, NotFoundScope::Generic))?;
    let rev = cfg.config_revision;
    Ok(Json(ResetResult {
        config: config_view(&cfg, rev),
        engine: engine_dto_of(&state).await,
    }))
}

// ---------------- SSE ----------------

async fn events(State(state): State<AppState>) -> SseStream {
    let (tx, rx) = tokio::sync::mpsc::channel(crate::sse::SSE_CHANNEL_CAPACITY);
    let core_rx = state.ctrl.v1_events.subscribe();
    let shutdown = state.shutdown.clone();
    let ctrl = state.ctrl.clone();
    spawn_forwarder(core_rx, shutdown, tx, move |event| {
        let ctrl = ctrl.clone();
        async move { crate::routes_core::map_event(&ctrl, event).await }
    });
    crate::sse::into_sse_response(rx)
}

// ---------------- 认证初始化与持久化回调 ----------------

pub fn web_auth_persist_callback(ctrl: Controller) -> crate::auth::PersistAuthFn {
    Arc::new(move |update| {
        let ctrl = ctrl.clone();
        Box::pin(async move {
            ctrl.persist_web_auth(
                &update.password_hash,
                &update.jwt_secret,
                update.must_change_password,
            )
            .await
            .map_err(|e| core_error(e, NotFoundScope::Generic))
        })
    })
}

pub async fn init_authenticator(ctrl: Controller) -> Result<Arc<Authenticator>, ApiError> {
    let cfg = ctrl.config().await;
    let mut password_hash = cfg.web.password_hash.clone();
    let mut jwt_secret = cfg.web.jwt_secret.clone();
    let mut must_change = cfg.web.must_change_password;
    let persist = web_auth_persist_callback(ctrl.clone());

    let mut dirty = false;
    let mut generated_password = None;
    if password_hash.trim().is_empty() {
        let plain = crate::auth::random_password();
        password_hash = crate::auth::hash_password_async(plain.clone()).await?;
        must_change = true;
        generated_password = Some(plain);
        dirty = true;
    }
    if jwt_secret.trim().is_empty() {
        jwt_secret = crate::auth::random_secret();
        dirty = true;
    }
    if dirty {
        persist(crate::auth::WebAuthUpdate {
            password_hash: password_hash.clone(),
            jwt_secret: jwt_secret.clone(),
            must_change_password: must_change,
        })
        .await?;
    }
    if let Some(plain) = generated_password {
        // 仅写进程标准错误流一次，绝不进入 LogSink / SSE / 内存日志缓冲。
        eprintln!(
            "CloudNProxy Web 初始密码：{plain} 用户名：{}（仅此一次显示，请首次登录后立即修改密码）",
            cfg.web.username
        );
    }

    Ok(Authenticator::new(
        crate::auth::WebAuthSnapshot {
            username: cfg.web.username,
            password_hash,
            jwt_secret,
            must_change_password: must_change,
            token_ttl_hours: cfg.web.token_ttl_hours,
        },
        persist,
    ))
}

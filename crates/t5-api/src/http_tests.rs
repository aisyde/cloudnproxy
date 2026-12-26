//! 使用 tower oneshot 的端到端路由/中间件测试（不依赖外部网络）。

use crate::auth::{hash_password, Authenticator, PersistAuthFn, WebAuthSnapshot};
use crate::cors::CorsConfig;
use crate::server::{build_router, AppState};
use crate::TrustedProxies;
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use http_body_util::BodyExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tower::ServiceExt;
use t5_core::{Config, Controller, EventBus, LogSink, Stats};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("t5-api-http-test-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn config_path(&self) -> PathBuf {
        self.0.join("config.toml")
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_state(
    password_hash: String,
    must_change: bool,
    serve_static: bool,
    cors_origins: Vec<String>,
) -> (Router, TempDirGuard) {
    let (router, _ctrl, dir) = make_state_and_ctrl(password_hash, must_change, serve_static, cors_origins);
    (router, dir)
}

fn make_state_and_ctrl(
    password_hash: String,
    must_change: bool,
    serve_static: bool,
    cors_origins: Vec<String>,
) -> (Router, Controller, TempDirGuard) {
    make_state_with_cfg(password_hash, must_change, serve_static, cors_origins, None)
}

fn make_state_with_cfg(
    password_hash: String,
    must_change: bool,
    serve_static: bool,
    cors_origins: Vec<String>,
    base_cfg: Option<Config>,
) -> (Router, Controller, TempDirGuard) {
    let dir = TempDirGuard::new();
    let mut cfg = base_cfg.unwrap_or_default();
    cfg.web.password_hash = password_hash.clone();
    cfg.web.jwt_secret = crate::auth::random_secret();
    cfg.web.must_change_password = must_change;
    let jwt_secret = cfg.web.jwt_secret.clone();
    let ctrl = Controller::new(
        cfg,
        LogSink::new(2000),
        Stats::new(),
        EventBus::new(),
        dir.config_path(),
    );
    let persist: PersistAuthFn = crate::routes::web_auth_persist_callback(ctrl.clone());
    let auth = Authenticator::new(
        WebAuthSnapshot {
            username: "admin".to_string(),
            password_hash,
            jwt_secret,
            must_change_password: must_change,
            token_ttl_hours: 24,
        },
        persist,
    );
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    std::mem::forget(shutdown_tx);
    let state = AppState {
        ctrl: ctrl.clone(),
        auth,
        trusted_proxies: Arc::new(TrustedProxies::new(&["127.0.0.1/32".to_string()]).unwrap()),
        serve_static,
        static_dir: None,
        shutdown: shutdown_rx,
    };
    let cors = CorsConfig::new(cors_origins).unwrap();
    (build_router(state, cors), ctrl, dir)
}

async fn send(app: &Router, req: Request<Body>) -> Response {
    app.clone().oneshot(req).await.unwrap()
}

async fn body_json(resp: Response) -> serde_json::Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

fn req_json(method: &str, uri: &str, token: Option<&str>, body: &str) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    b.body(Body::from(body.to_string())).unwrap()
}

async fn login_token(app: &Router, password: &str) -> serde_json::Value {
    let resp = send(
        app,
        req_json(
            "POST",
            "/api/v1/auth/login",
            None,
            &serde_json::json!({"username":"admin","password":password}).to_string(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    body_json(resp).await
}

#[tokio::test]
async fn health_and_auth_state_public_and_legacy_absent() {
    let (app, _dir) = make_state(hash_password("InitPass123").unwrap(), false, false, vec![]);
    let h = send(&app, Request::get("/healthz").body(Body::empty()).unwrap()).await;
    assert_eq!(h.status(), StatusCode::OK);
    assert_eq!(body_json(h).await["status"], "ok");
    let r = send(&app, Request::get("/readyz").body(Body::empty()).unwrap()).await;
    assert_eq!(body_json(r).await["status"], "ready");

    let st = send(&app, Request::get("/api/v1/auth/state").body(Body::empty()).unwrap()).await;
    let st_json = body_json(st).await;
    assert_eq!(st_json["username"], "admin");
    assert_eq!(st_json["api_version"], "v1");
    assert!(st_json.get("password_hash").is_none());

    for legacy in ["/api/events", "/api/rpc/get_status"] {
        let resp = send(&app, Request::get(legacy).body(Body::empty()).unwrap()).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(resp.headers()[header::CONTENT_TYPE], "application/problem+json");
        assert_eq!(body_json(resp).await["code"], "not_found");
    }
}

#[tokio::test]
async fn bearer_pwd_restriction_and_password_rotation_flow() {
    let (app, _dir) = make_state(hash_password("InitPass123").unwrap(), true, false, vec![]);
    // 未带 token 401
    let unauth = send(&app, Request::get("/api/v1/logs").body(Body::empty()).unwrap()).await;
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(unauth).await["code"], "unauthorized");

    // 空参数 400 validation_failed
    let empty = send(
        &app,
        req_json("POST", "/api/v1/auth/login", None, r#"{"username":"admin","password":""}"#),
    )
    .await;
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(empty).await["code"], "validation_failed");

    // 错误密码 401 invalid_credentials
    let bad = send(
        &app,
        req_json("POST", "/api/v1/auth/login", None, r#"{"username":"admin","password":"WrongPass123"}"#),
    )
    .await;
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(bad).await["code"], "invalid_credentials");

    let login = login_token(&app, "InitPass123").await;
    assert_eq!(login["must_change_password"], true);
    let old_token = login["token"].as_str().unwrap().to_string();

    // pwd=true 调用其他受保护接口 403 password_change_required
    let forbidden = send(
        &app,
        Request::get("/api/v1/logs")
            .header(header::AUTHORIZATION, format!("Bearer {old_token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    assert_eq!(body_json(forbidden).await["code"], "password_change_required");

    // 纯数字密码 400
    let numeric = send(
        &app,
        req_json(
            "PUT",
            "/api/v1/auth/password",
            Some(&old_token),
            r#"{"new_password":"12345678"}"#,
        ),
    )
    .await;
    assert_eq!(numeric.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(numeric).await["code"], "validation_failed");

    // 改密成功返回新 token 与 expires_in
    let changed = send(
        &app,
        req_json(
            "PUT",
            "/api/v1/auth/password",
            Some(&old_token),
            r#"{"new_password":"NewPassw0rd!"}"#,
        ),
    )
    .await;
    assert_eq!(changed.status(), StatusCode::OK);
    let changed_json = body_json(changed).await;
    assert_eq!(changed_json["must_change_password"], false);
    assert!(changed_json["expires_in"].as_u64().unwrap() > 0);
    let new_token = changed_json["token"].as_str().unwrap().to_string();

    // 旧 token 失效 401，新 token 可访问
    let old_after = send(
        &app,
        Request::get("/api/v1/logs")
            .header(header::AUTHORIZATION, format!("Bearer {old_token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(old_after.status(), StatusCode::UNAUTHORIZED);
    let new_after = send(
        &app,
        Request::get("/api/v1/logs")
            .header(header::AUTHORIZATION, format!("Bearer {new_token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(new_after.status(), StatusCode::OK);
}

#[tokio::test]
async fn login_lockout_returns_429_with_retry_after() {
    let (app, _dir) = make_state(hash_password("InitPass123").unwrap(), false, false, vec![]);
    for i in 0..5 {
        let resp = send(
            &app,
            req_json(
                "POST",
                "/api/v1/auth/login",
                None,
                r#"{"username":"admin","password":"WrongPass123"}"#,
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "第 {} 次应 401", i + 1);
    }
    let locked = send(
        &app,
        req_json(
            "POST",
            "/api/v1/auth/login",
            None,
            r#"{"username":"admin","password":"InitPass123"}"#,
        ),
    )
    .await;
    assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(locked.headers().contains_key(header::RETRY_AFTER));
    assert_eq!(locked.headers()[header::CONTENT_TYPE], "application/problem+json");
    assert_eq!(body_json(locked).await["code"], "rate_limited");
}

#[tokio::test]
async fn json_errors_and_cors_headers_compose_on_errors() {
    let origin = "https://console.example.com";
    let (app, _dir) = make_state(hash_password("InitPass123").unwrap(), false, false, vec![origin.to_string()]);
    let login = login_token(&app, "InitPass123").await;
    let token = login["token"].as_str().unwrap();

    // 未知字段（ConfigMutation deny_unknown_fields 之外，普通 DTO 直接测）
    let unknown = {
        let mut r = req_json("POST", "/api/v1/auth/login", None, r#"{"username":"admin","password":"InitPass123","extra":1}"#);
        r.headers_mut().insert(header::ORIGIN, origin.parse().unwrap());
        r
    };
    let unknown_resp = send(&app, unknown).await;
    assert_eq!(unknown_resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(unknown_resp.headers()[header::CONTENT_TYPE], "application/problem+json");
    assert_eq!(unknown_resp.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], origin);
    assert_eq!(body_json(unknown_resp).await["code"], "validation_failed");

    // 语法错误 -> malformed_json，且带 CORS 头
    let mut bad_syntax = req_json("POST", "/api/v1/auth/login", None, "{broken");
    bad_syntax.headers_mut().insert(header::ORIGIN, origin.parse().unwrap());
    let bs = send(&app, bad_syntax).await;
    assert_eq!(bs.status(), StatusCode::BAD_REQUEST);
    assert_eq!(bs.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], origin);
    assert_eq!(body_json(bs).await["code"], "malformed_json");

    // 401 也带 CORS 头
    let mut unauth = req_json("GET", "/api/v1/config", None, "");
    unauth.headers_mut().insert(header::ORIGIN, origin.parse().unwrap());
    let unauth_resp = send(&app, unauth).await;
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(unauth_resp.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], origin);

    // OPTIONS 预检公开且 204
    let preflight = send(
        &app,
        Request::options("/api/v1/config")
            .header(header::ORIGIN, origin)
            .header("access-control-request-method", "PATCH")
            .header("access-control-request-headers", "authorization, content-type")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
    assert_eq!(preflight.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], origin);

    // 非白名单 Origin 不返回 Allow-Origin
    let disallowed = send(
        &app,
        Request::options("/api/v1/config")
            .header(header::ORIGIN, "https://evil.example.com")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert!(disallowed.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());

    // 413 请求体超限
    let big = serde_json::json!({"base_revision": 1, "config": {}, "pad": "x".repeat(1_100_000)});
    let mut big_req = req_json("PATCH", "/api/v1/config", Some(token), &big.to_string());
    big_req.headers_mut().insert(header::ORIGIN, origin.parse().unwrap());
    let big_resp = send(&app, big_req).await;
    assert_eq!(big_resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(big_resp.headers()[header::CONTENT_TYPE], "application/problem+json");
    assert_eq!(big_resp.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], origin);
    assert_eq!(body_json(big_resp).await["code"], "payload_too_large");

    // PUT /config 缺字段 -> 400 validation_failed（在进入核心方法前失败）
    let bad_put = send(
        &app,
        req_json("PUT", "/api/v1/config", Some(token), r#"{"base_revision":1,"config":{"listen_port":10801}}"#),
    )
    .await;
    assert_eq!(bad_put.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(bad_put).await["code"], "validation_failed");
}

#[tokio::test]
async fn static_fallback_respects_serve_static() {
    let (app_off, _d1) = make_state(hash_password("InitPass123").unwrap(), false, false, vec![]);
    let off = send(&app_off, Request::get("/").body(Body::empty()).unwrap()).await;
    assert_eq!(off.status(), StatusCode::NOT_FOUND);
    assert_eq!(off.headers()[header::CONTENT_TYPE], "application/problem+json");

    let (app_on, _d2) = make_state(hash_password("InitPass123").unwrap(), false, true, vec![]);
    let on = send(&app_on, Request::get("/").body(Body::empty()).unwrap()).await;
    assert_eq!(on.status(), StatusCode::OK);
    assert!(on.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/html"));
    assert!(on.headers().contains_key("content-security-policy"));

    let missing = send(&app_on, Request::get("/does-not-exist.js").body(Body::empty()).unwrap()).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn business_endpoints_config_nodes_speedurls_reset_benchmark() {
    let mut base = Config::default();
    base.nodes.push(t5_core::config::Node::new("1.2.3.4"));
    let (app, ctrl, _dir) = make_state_with_cfg(hash_password("InitPass123").unwrap(), false, false, vec![], Some(base));
    let token = login_token(&app, "InitPass123").await["token"].as_str().unwrap().to_string();

    // 配置视图不含敏感字段
    let r = send(&app, req_json("GET", "/api/v1/config", Some(&token), "")).await;
    assert_eq!(r.status(), StatusCode::OK);
    let cfg1 = body_json(r).await;
    assert_eq!(cfg1["t5_auth_configured"], true);
    assert!(cfg1.get("t5_auth").is_none());
    assert!(cfg1.get("web").is_none());
    let rev1 = cfg1["revision"].as_u64().unwrap();

    // PATCH 成功递增 revision
    let r = send(
        &app,
        req_json("PATCH", "/api/v1/config", Some(&token), &format!(r#"{{"base_revision":{rev1},"config":{{"log_level":"debug"}}}}"#)),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    let cfg2 = body_json(r).await;
    assert_eq!(cfg2["revision"], rev1 + 1);
    assert_eq!(cfg2["log_level"], "debug");

    // 过期 base_revision -> 409 config_conflict
    let r = send(
        &app,
        req_json("PATCH", "/api/v1/config", Some(&token), &format!(r#"{{"base_revision":{rev1},"config":{{"log_level":"info"}}}}"#)),
    )
    .await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert_eq!(body_json(r).await["code"], "config_conflict");

    // 状态接口不含 config_path，停止时 effective_node 为 null
    let r = send(&app, req_json("GET", "/api/v1/status", Some(&token), "")).await;
    let st = body_json(r).await;
    assert_eq!(st["api_version"], "v1");
    assert!(st.get("config_path").is_none());
    assert_eq!(st["engine"]["effective_node"], serde_json::Value::Null);
    assert_eq!(st["active_benchmark_id"], serde_json::Value::Null);

    // 选择不在库节点 404 node_not_found
    let r = send(&app, req_json("PUT", "/api/v1/nodes/current", Some(&token), r#"{"ip":"10.9.9.9","port":443}"#)).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_json(r).await["code"], "node_not_found");

    // 手动选已有节点成功且停止时 effective 为 null
    let r = send(&app, req_json("PUT", "/api/v1/nodes/current", Some(&token), r#"{"ip":"1.2.3.4"}"#)).await;
    assert_eq!(r.status(), StatusCode::OK);
    let sel = body_json(r).await;
    assert_eq!(sel["configured_node"], "1.2.3.4:443");
    assert_eq!(sel["effective_node"], serde_json::Value::Null);

    // 节点存在时 latest 也不存在测速任务：200 + null（不产生控制台 404 噪声）
    let r = send(&app, req_json("GET", "/api/v1/benchmark-runs/latest", Some(&token), "")).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await, serde_json::Value::Null);
    let r = send(&app, req_json("GET", "/api/v1/benchmark-runs/missing-id", Some(&token), "")).await;
    assert_eq!(body_json(r).await["code"], "benchmark_not_found");

    // 缺少必填 only_missing/auto_pick -> 400
    let r = send(&app, req_json("POST", "/api/v1/benchmark-runs", Some(&token), r#"{"only_missing":true}"#)).await;
    assert_eq!(body_json(r).await["code"], "validation_failed");

    // speed-urls 规则
    let r = send(&app, req_json("GET", "/api/v1/speed-urls", Some(&token), "")).await;
    let su = body_json(r).await;
    let su_rev = su["revision"].as_u64().unwrap();
    let su_items = su["items"].as_array().unwrap().len();
    assert!(su_items >= 1);

    // 删除不存在 404 speed_url_not_found
    let r = send(&app, req_json("DELETE", "/api/v1/speed-urls?url=https%3A%2F%2Fnot-in-list.example", Some(&token), "")).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_json(r).await["code"], "speed_url_not_found");

    // PUT 添加并选择
    let r = send(&app, req_json("PUT", "/api/v1/speed-urls/current", Some(&token), r#"{"url":"https://example.com/bench"}"#)).await;
    assert_eq!(r.status(), StatusCode::OK);
    let su2 = body_json(r).await;
    assert_eq!(su2["current"], "https://example.com/bench");
    assert_eq!(su2["revision"], su_rev + 1);
    assert_eq!(su2["items"].as_array().unwrap().len(), su_items + 1);

    // 非法 scheme 400 invalid_speed_url
    let r = send(&app, req_json("PUT", "/api/v1/speed-urls/current", Some(&token), r#"{"url":"ftp://example.com"}"#)).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(r).await["code"], "invalid_speed_url");

    // 删除非当前项 current 不变
    let r = send(&app, req_json("DELETE", "/api/v1/speed-urls?url=https%3A%2F%2Fexample.com%2Fbench", Some(&token), "")).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_ne!(body_json(r).await["current"], "https://example.com/bench");

    // 日志 limit 非法 400，level 大小写不敏感，DELETE 204
    let r = send(&app, req_json("GET", "/api/v1/logs?limit=0", Some(&token), "")).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let r = send(&app, req_json("GET", "/api/v1/logs?level=INFO&limit=5", Some(&token), "")).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(body_json(r).await["items"].is_array());
    let r = send(&app, req_json("DELETE", "/api/v1/logs", Some(&token), "")).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);

    // reset confirmation 错误 -> 400
    let r = send(&app, req_json("POST", "/api/v1/system/reset", Some(&token), r#"{"confirmation":"no"}"#)).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // 正确 RESET -> 200，revision 递增，认证密钥不变，token 仍有效
    let before_web = ctrl.config().await.web;
    let rev_before_reset = ctrl.revision().await;
    let r = send(&app, req_json("POST", "/api/v1/system/reset", Some(&token), r#"{"confirmation":"RESET"}"#)).await;
    assert_eq!(r.status(), StatusCode::OK);
    let reset = body_json(r).await;
    assert_eq!(reset["config"]["revision"], rev_before_reset + 1);
    assert_eq!(reset["engine"]["running"], false);
    let after_cfg = ctrl.config().await;
    assert_eq!(after_cfg.web.jwt_secret, before_web.jwt_secret);
    assert_eq!(after_cfg.web.password_hash, before_web.password_hash);
    let still_ok = send(&app, req_json("GET", "/api/v1/config", Some(&token), "")).await;
    assert_eq!(still_ok.status(), StatusCode::OK);
}

#[tokio::test]
async fn port_conflict_and_auth_init_failure_do_not_consume_password_or_hold_port() {
    // 1) 端口已被占用：start 失败且 password_hash/jwt_secret 仍为空，磁盘也未写入新口令
    let dir = TempDirGuard::new();
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let busy_port = occupied.local_addr().unwrap().port();

    let mut cfg = Config::default();
    cfg.web.listen = format!("127.0.0.1:{busy_port}");
    cfg.web.password_hash.clear();
    cfg.web.jwt_secret.clear();
    cfg.web.must_change_password = false;
    cfg.save(&dir.config_path()).unwrap();

    let ctrl = Controller::new(
        cfg,
        LogSink::new(64),
        Stats::new(),
        EventBus::new(),
        dir.config_path(),
    );
    let err = crate::start(ctrl.clone()).await.err().expect("端口占用时启动必须失败");
    assert!(err.detail.contains("绑定失败"), "{err}");
    let after = ctrl.config().await;
    assert!(after.web.password_hash.is_empty(), "端口冲突不得生成初始口令散列");
    assert!(after.web.jwt_secret.is_empty(), "端口冲突不得生成 JWT 密钥");
    assert!(!after.web.must_change_password);
    let disk_cfg = Config::load(&dir.config_path()).unwrap();
    assert!(disk_cfg.web.password_hash.is_empty() && disk_cfg.web.jwt_secret.is_empty());
    drop(occupied);

    // 2) 端口空闲但认证持久化写盘失败：返回 Err 且 listener 已释放（同一端口可立即重新绑定）
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let free_port = probe.local_addr().unwrap().port();
    drop(probe);

    let mut cfg2 = Config::default();
    cfg2.web.listen = format!("127.0.0.1:{free_port}");
    cfg2.web.password_hash.clear();
    cfg2.web.jwt_secret.clear();
    cfg2.web.must_change_password = false;
    let ctrl2 = Controller::new(
        cfg2,
        LogSink::new(64),
        Stats::new(),
        EventBus::new(),
        dir.0.join("second.toml"),
    );
    ctrl2.inject_save_failure(1);
    assert!(crate::start(ctrl2.clone()).await.is_err());
    assert!(ctrl2.config().await.web.password_hash.is_empty(), "写盘失败不得改内存口令");
    // 原 listener 已释放，端口可重新绑定（重试数次容忍刚关闭的瞬间调度）
    let mut rebound = None;
    for _ in 0..20 {
        match tokio::net::TcpListener::bind(("127.0.0.1", free_port)).await {
            Ok(l) => {
                rebound = Some(l);
                break;
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
        }
    }
    assert!(rebound.is_some(), "init_auth 失败后端口应已释放可重新绑定");
}

#[tokio::test]
async fn config_validation_base_revision_log_level_and_chain_combination() {
    let (app, _ctrl, _dir) = make_state_and_ctrl(hash_password("InitPass123").unwrap(), false, false, vec![]);
    let token = login_token(&app, "InitPass123").await["token"].as_str().unwrap().to_string();

    let zero_rev = send(&app, req_json("PATCH", "/api/v1/config", Some(&token), r#"{"base_revision":0,"config":{}}"#)).await;
    assert_eq!(zero_rev.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(zero_rev).await["code"], "validation_failed");

    for bad_level in [r#""INFO""#, r#"" info""#, r#""info ""#] {
        let body = format!(r#"{{"base_revision":1,"config":{{"log_level":{bad_level}}}}}"#);
        let r = send(&app, req_json("PATCH", "/api/v1/config", Some(&token), &body)).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body_json(r).await["code"], "validation_failed");
    }

    // chain_enabled=true 配非法 chain_addr 组合 -> 400 validation_failed（核心字段校验阶段即失败，不重启引擎）
    let chain_bad = send(
        &app,
        req_json("PATCH", "/api/v1/config", Some(&token), r#"{"base_revision":1,"config":{"chain_enabled":true,"chain_addr":"bad-no-port"}}"#),
    )
    .await;
    assert_eq!(chain_bad.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(chain_bad).await["code"], "validation_failed");
}

#[tokio::test]
async fn server_start_binds_and_serves_and_shuts_down() {
    let dir = TempDirGuard::new();
    let mut cfg = Config::default();
    cfg.web.listen = "127.0.0.1:0".to_string();
    cfg.web.password_hash = hash_password("InitPass123").unwrap();
    cfg.web.jwt_secret = crate::auth::random_secret();
    let ctrl = Controller::new(
        cfg.clone(),
        LogSink::new(2000),
        Stats::new(),
        EventBus::new(),
        dir.config_path(),
    );

    // 非法 CORS / CIDR 导致启动失败
    let mut bad_cors = cfg.clone();
    bad_cors.web.cors_origins = vec!["*".into()];
    let bad_ctrl = Controller::new(bad_cors, LogSink::new(64), Stats::new(), EventBus::new(), dir.0.join("bad.toml"));
    assert!(crate::start(bad_ctrl).await.is_err());

    let handle = crate::start(ctrl.clone()).await.unwrap();
    let addr = handle.local_addr();
    assert!(addr.ip().is_loopback());

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut buf = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(3), stream.read_to_end(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8_lossy(&buf);
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(text.contains("\"status\":\"ok\""));

    handle.shutdown().await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(tokio::net::TcpStream::connect(addr).await.is_err(), "关闭后端口应不再监听");
}

#[tokio::test]
async fn sse_requires_bearer_and_streams_v1_events() {
    let (app, ctrl, _dir) = make_state_and_ctrl(hash_password("InitPass123").unwrap(), false, false, vec![]);
    let no_auth = send(&app, Request::get("/api/v1/events").body(Body::empty()).unwrap()).await;
    assert_eq!(no_auth.status(), StatusCode::UNAUTHORIZED);

    let token = login_token(&app, "InitPass123").await["token"].as_str().unwrap().to_string();
    let req = Request::get("/api/v1/events").header(header::AUTHORIZATION, format!("Bearer {token}")).body(Body::empty()).unwrap();
    let resp = send(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[header::CONTENT_TYPE], "text/event-stream");
    let mut body = resp.into_body();
    ctrl.v1_events.publish(t5_core::V1Event::ConfigChanged {
        revision: 42,
        changed_fields: vec!["log_level".into()],
    });
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), body.frame())
        .await
        .expect("应在超时前收到 SSE 帧")
        .expect("流不应提前结束")
        .unwrap();
    let data = first.into_data().unwrap_or_default();
    let text = String::from_utf8_lossy(&data);
    assert!(text.starts_with("data: "), "{text}");
    let json_str = text.trim_start_matches("data: ").trim();
    let v: serde_json::Value = serde_json::from_str(json_str).unwrap();
    assert_eq!(v["type"], "config-changed");
    assert_eq!(v["payload"]["revision"], 42);
}

#[tokio::test]
async fn strict_null_content_type_level_length_and_405_contract() {
    let (app, _ctrl, _dir) = make_state_and_ctrl(hash_password("InitPass123").unwrap(), false, false, vec![]);
    let token = login_token(&app, "InitPass123").await["token"].as_str().unwrap().to_string();

    // Content-Type 非 application/json 或缺失 -> 400 malformed_json
    for ct in [None, Some("text/plain")] {
        let mut b = Request::builder().method("POST").uri("/api/v1/auth/login");
        if let Some(ct) = ct {
            b = b.header(header::CONTENT_TYPE, ct);
        }
        let r = send(&app, b.body(Body::from(r#"{"username":"admin","password":"InitPass123"}"#)).unwrap()).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body_json(r).await["code"], "malformed_json");
    }
    // application/json; charset=utf-8 接受
    let ok_ct = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/login")
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Body::from(r#"{"username":"admin","password":"InitPass123"}"#))
        .unwrap();
    assert_eq!(send(&app, ok_ct).await.status(), StatusCode::OK);

    // 显式 port:null / domain:null -> 400 validation_failed
    let r = send(&app, req_json("PUT", "/api/v1/nodes/current", Some(&token), r#"{"ip":"1.2.3.4","port":null}"#)).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(r).await["code"], "validation_failed");
    let r = send(&app, req_json("POST", "/api/v1/nodes/resolve", Some(&token), r#"{"domain":null}"#)).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(r).await["code"], "validation_failed");

    // logs level 严格枚举
    for bad in ["level=bogus", "level=WARNING", "level=", "level=%20"] {
        let r = send(&app, req_json("GET", &format!("/api/v1/logs?{bad}"), Some(&token), "")).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "{bad} 应 400");
        assert_eq!(body_json(r).await["code"], "validation_failed");
    }
    for ok in ["level=info", "level=INFO", "level=warn", "level=TRACE", "level=debug", "level=error"] {
        let r = send(&app, req_json("GET", &format!("/api/v1/logs?{ok}"), Some(&token), "")).await;
        assert_eq!(r.status(), StatusCode::OK, "{ok} 应 200");
    }

    // DELETE speed-urls url 长度越界 400
    let r = send(&app, req_json("DELETE", "/api/v1/speed-urls?url=", Some(&token), "")).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(r).await["code"], "validation_failed");
    let long_q = format!("/api/v1/speed-urls?url={}", "a".repeat(2049));
    let r = send(&app, req_json("DELETE", &long_q, Some(&token), "")).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // 405 code 与 title
    let r = send(&app, Request::post("/healthz").body(Body::empty()).unwrap()).await;
    assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(r.headers()[header::CONTENT_TYPE], "application/problem+json");
    let p = body_json(r).await;
    assert_eq!(p["code"], "method_not_allowed");
    assert_eq!(p["title"], "请求方法不支持");
}

#[tokio::test]
async fn ipv6_node_selection_and_speed_url_normalization_contract() {
    let mut base = Config::default();
    base.nodes.push(t5_core::config::Node::new("2001:db8::1"));
    base.speed_urls = Vec::new();
    base.speed_url = "https://custom.example/dl".to_string();
    let (app, ctrl, _dir) = make_state_with_cfg(hash_password("InitPass123").unwrap(), false, false, vec![], Some(base));
    let token = login_token(&app, "InitPass123").await["token"].as_str().unwrap().to_string();

    // IPv6 节点选择 configured_node 输出 [ip]:port
    let r = send(&app, req_json("PUT", "/api/v1/nodes/current", Some(&token), r#"{"ip":"2001:db8::1","port":443}"#)).await;
    assert_eq!(r.status(), StatusCode::OK);
    let sel = body_json(r).await;
    assert_eq!(sel["configured_node"], "[2001:db8::1]:443");
    let r = send(&app, req_json("GET", "/api/v1/config", Some(&token), "")).await;
    assert_eq!(body_json(r).await["configured_node"], "[2001:db8::1]:443");
    let r = send(&app, req_json("GET", "/api/v1/nodes", Some(&token), "")).await;
    assert_eq!(body_json(r).await["configured_node"], "[2001:db8::1]:443");

    // speed_urls 为空但 current 有自定义值：快照规范化后 current ∈ items 且删最后一项返回 400
    let r = send(&app, req_json("GET", "/api/v1/speed-urls", Some(&token), "")).await;
    assert_eq!(r.status(), StatusCode::OK);
    let list = body_json(r).await;
    let current = list["current"].as_str().unwrap().to_string();
    let items = list["items"].as_array().unwrap();
    assert!(items.iter().any(|v| v.as_str() == Some(current.as_str())), "current 必须属于 items: {list}");

    // 收敛到唯一一项后删除最后一项返回 400
    while ctrl.config().await.speed_urls.len() > 1 {
        let victim = ctrl.config().await.speed_urls[0].clone();
        let r = send(&app, req_json("DELETE", &format!("/api/v1/speed-urls?url={}", encode_test_query(&victim)), Some(&token), "")).await;
        assert_eq!(r.status(), StatusCode::OK);
    }
    let last = ctrl.config().await.speed_urls[0].clone();
    let r = send(&app, req_json("DELETE", &format!("/api/v1/speed-urls?url={}", encode_test_query(&last)), Some(&token), "")).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(r).await["code"], "validation_failed");
}

fn encode_test_query(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*b as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

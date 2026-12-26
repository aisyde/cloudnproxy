//! 内部核心模型到公开 DTO 的显式映射与错误边界转换。
//!
//! 任何接口都不得直接序列化 `t5_core::Config`。

use crate::dto::*;
use crate::error::ApiError;
use crate::timefmt::{unix_millis_to_rfc3339, unix_secs_to_rfc3339};
use axum::http::StatusCode;
use t5_core::bench::BenchResult;
use t5_core::config::{Config, Node};
use t5_core::control::UpdateInfo;
use t5_core::engine::EngineStatus;
use t5_core::logbuf::LogLine;
use t5_core::netinfo::{EgressInfo, InterfaceInfo};
use t5_core::stats::StatsSnapshot;

/// ConfigChanged 保守超集字段（核心事件未携带具体字段列表时使用）。
pub fn all_config_change_fields() -> Vec<String> {
    [
        "listen_host",
        "listen_port",
        "allow_lan",
        "resolve_domain",
        "auto_start",
        "fake_host",
        "t5_auth",
        "max_conns",
        "chain_enabled",
        "chain_addr",
        "egress_interface",
        "connect_timeout_ms",
        "tcp_nodelay",
        "tunnel_pool",
        "auto_reconnect",
        "auto_switch",
        "log_level",
        "log_file",
        "speed_url",
        "speed_urls",
        "configured_node",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

pub fn node_dto(node: &Node) -> NodeDto {
    NodeDto {
        ip: node.ip.clone(),
        port: node.port,
        region: node.region.clone(),
        entry_isp: node.entry_isp.clone(),
        exit_ip: node.exit_ip.clone(),
        exit_region: node.exit_region.clone(),
        exit_isp: node.exit_isp.clone(),
        exit_asn: node.exit_asn.clone(),
        latency_ms: node.latency_ms,
        speed_mbps: node.speed_mbps,
        measured_at: node.measured_at.map(unix_secs_to_rfc3339),
    }
}

pub fn config_view(cfg: &Config, revision: u64) -> ConfigView {
    ConfigView {
        revision,
        listen_host: cfg.listen_host.clone(),
        listen_port: cfg.listen_port,
        allow_lan: cfg.allow_lan,
        resolve_domain: cfg.resolve_domain.clone(),
        auto_start: cfg.auto_start,
        configured_node: configured_node(cfg),
        fake_host: cfg.fake_host.clone(),
        t5_auth_configured: !cfg.t5_auth.trim().is_empty(),
        max_conns: cfg.max_conns,
        chain_enabled: cfg.chain_enabled,
        chain_addr: cfg.chain_addr.clone(),
        egress_interface: cfg.egress_interface.clone(),
        connect_timeout_ms: cfg.connect_timeout_ms,
        tcp_nodelay: cfg.tcp_nodelay,
        tunnel_pool: cfg.tunnel_pool,
        auto_reconnect: cfg.auto_reconnect,
        auto_switch: cfg.auto_switch,
        log_level: cfg.log_level.clone(),
        log_file: cfg.log_file.clone(),
    }
}

/// 业务持久化的配置节点（优先 `current_node` 非空值，否则 `upstream`）。
pub fn configured_node(cfg: &Config) -> String {
    cfg.upstream_addr()
}

/// 构造公开 EngineStatus：停止时 effective_node 恒为 null，chain_addr 空表示直连。
pub fn engine_status_dto(
    status: &EngineStatus,
    configured_node: &str,
    last_error: Option<String>,
) -> EngineStatusDto {
    let chain_addr = if status.chain.trim() == "直连" {
        String::new()
    } else {
        status.chain.trim().to_string()
    };
    EngineStatusDto {
        running: status.running,
        listen_addr: status.addr.clone(),
        configured_node: configured_node.to_string(),
        effective_node: if status.running {
            Some(status.upstream.clone()).filter(|s| !s.is_empty())
        } else {
            None
        },
        chain_addr,
        tunnel_pool_size: status.tunnel_pool,
        last_error: last_error.map(|e| sanitize_error_text(&e, &[])),
    }
}

pub fn stats_snapshot_dto(s: &StatsSnapshot) -> StatsSnapshotDto {
    StatsSnapshotDto {
        up_bytes: s.up_bytes,
        down_bytes: s.down_bytes,
        conns: s.conns,
        sessions: s.sessions,
    }
}

pub fn egress_dto(e: &EgressInfo) -> EgressInfoDto {
    EgressInfoDto {
        target: e.target.clone(),
        interface: e.interface.clone(),
        via_tun: e.via_tun,
    }
}

pub fn interface_dto(i: &InterfaceInfo) -> InterfaceInfoDto {
    InterfaceInfoDto {
        name: i.name.clone(),
        id: i.id.clone(),
        guid: i.guid.clone(),
        index: i.index,
        ipv4: i.ipv4.clone(),
        description: i.description.clone(),
        media: i.media.clone(),
        is_up: i.is_up,
        is_tun: i.is_tun,
        is_virtual: i.is_virtual,
        is_loopback: i.is_loopback,
    }
}

pub fn log_line_dto(line: &LogLine) -> LogLineDto {
    LogLineDto {
        timestamp: unix_millis_to_rfc3339(line.ts),
        level: line.level.to_ascii_uppercase(),
        message: line.msg.clone(),
    }
}

pub fn update_info_dto(info: &UpdateInfo) -> UpdateInfoDto {
    UpdateInfoDto {
        has_update: info.has_update,
        current: info.current.clone(),
        latest: info.latest.clone(),
        url: info.url.clone(),
        published_at: if info.published_at.trim().is_empty() {
            None
        } else {
            Some(info.published_at.trim().to_string())
        },
        notes: info.notes.clone(),
    }
}

pub fn bench_result_dto(res: &BenchResult, secret: Option<&str>) -> BenchResultDto {
    let failed = !res.is_success();
    let error = res.error.as_ref().map(|e| match secret {
        Some(s) if !s.is_empty() => sanitize_error_text(e, &[s]),
        _ => sanitize_error_text(e, &[]),
    });
    BenchResultDto {
        status: if failed { "failed" } else { "success" }.to_string(),
        latency_ms: res.latency_ms,
        speed_mbps: res.speed_mbps,
        bytes: res.bytes,
        duration_ms: res.duration_ms(),
        url: res.url.clone(),
        region: res.region.clone(),
        entry_isp: res.entry_isp.clone(),
        exit_ip: res.exit_ip.clone(),
        exit_region: res.exit_region.clone(),
        exit_isp: res.exit_isp.clone(),
        exit_asn: res.exit_asn.clone(),
        error,
    }
}

/// 清理错误文本中可能出现的凭证与敏感值。
pub fn sanitize_error_text(text: &str, extra_secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for secret in extra_secrets {
        if !secret.trim().is_empty() {
            out = out.replace(secret, "***");
        }
    }
    // 抹除常见的鉴权头片段，避免外部错误信息把凭证带回响应或事件。
    for marker in ["X-T5-Auth:", "x-t5-auth:", "Authorization:", "authorization:", "Proxy-Authorization:"] {
        let mut search_from = 0usize;
        while search_from <= out.len() {
            let Some(rel_pos) = out[search_from..].find(marker) else {
                break;
            };
            let pos = search_from + rel_pos;
            let start = pos + marker.len();
            let end = out[start..]
                .find('\n')
                .map(|offset| start + offset)
                .unwrap_or(out.len());
            out.replace_range(start..end, " ***");
            search_from = start + 4;
        }
    }
    if out.chars().count() > 512 {
        out = out.chars().take(512).collect::<String>() + "…";
    }
    out
}

pub fn filter_logs(lines: Vec<LogLine>, filter: &crate::json::LogFilter) -> Vec<LogLineDto> {
    let level = filter.level.as_deref().map(|s| s.to_ascii_uppercase());
    let mut matched: Vec<LogLineDto> = lines
        .into_iter()
        .filter(|line| {
            let level_ok = level
                .as_deref()
                .map(|want| line.level.to_ascii_uppercase() == want)
                .unwrap_or(true);
            let q_ok = filter
                .q
                .as_deref()
                .map(|needle| line.msg.contains(needle))
                .unwrap_or(true);
            level_ok && q_ok
        })
        .map(|line| log_line_dto(&line))
        .collect();
    if matched.len() > filter.limit {
        matched.drain(..matched.len() - filter.limit);
    }
    matched
}

pub fn to_core_config_patch(changes: ConfigChanges) -> t5_core::ConfigPatch {
    use t5_core::SecretPatch as CoreSecret;
    let t5_auth = match changes.t5_auth {
        SecretPatch::Keep => CoreSecret::Keep,
        SecretPatch::Set(v) => CoreSecret::Set(v),
        SecretPatch::Clear => CoreSecret::Clear,
    };
    t5_core::ConfigPatch {
        listen_host: changes.listen_host,
        listen_port: changes.listen_port,
        allow_lan: changes.allow_lan,
        resolve_domain: changes.resolve_domain,
        auto_start: changes.auto_start,
        fake_host: changes.fake_host,
        t5_auth,
        max_conns: changes.max_conns,
        chain_enabled: changes.chain_enabled,
        chain_addr: changes.chain_addr,
        egress_interface: changes.egress_interface,
        connect_timeout_ms: changes.connect_timeout_ms,
        tcp_nodelay: changes.tcp_nodelay,
        tunnel_pool: changes.tunnel_pool,
        auto_reconnect: changes.auto_reconnect,
        auto_switch: changes.auto_switch,
        log_level: changes.log_level,
        log_file: changes.log_file,
    }
}

pub fn benchmark_run_dto(run: &t5_core::BenchmarkRun, secret: Option<&str>) -> BenchmarkRunDto {
    BenchmarkRunDto {
        run_id: run.run_id.clone(),
        kind: run.kind.as_str().to_string(),
        status: run.status.as_str().to_string(),
        total: run.total,
        completed: run.completed,
        succeeded: run.succeeded,
        failed: run.failed,
        current_ip: run.current_ip.clone(),
        current_port: run.current_port,
        only_missing: run.only_missing,
        auto_pick: run.auto_pick,
        result: run.result.as_ref().map(|r| bench_result_dto(r, secret)),
        started_at: unix_millis_to_rfc3339(run.started_at_ms),
        finished_at: run.finished_at_ms.map(unix_millis_to_rfc3339),
        error: run.error.as_ref().map(|e| match secret {
            Some(s) if !s.is_empty() => sanitize_error_text(e, &[s]),
            _ => sanitize_error_text(e, &[]),
        }),
    }
}

pub fn speed_list_from_snapshot(s: &t5_core::SpeedSnapshot) -> SpeedUrlList {
    SpeedUrlList {
        current: s.current.clone(),
        items: s.items.clone(),
        revision: s.revision,
    }
}

/// NotFound 错误的上下文。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotFoundScope {
    Node,
    SpeedUrl,
    Benchmark,
    Generic,
}

pub fn core_error(err: t5_core::CoreError, scope: NotFoundScope) -> ApiError {
    use t5_core::CoreError as C;
    match err {
        C::Validation(msg) => ApiError::new(StatusCode::BAD_REQUEST, "validation_failed", safe_client_detail(&msg)),
        C::InvalidConfig(msg) => ApiError::new(StatusCode::BAD_REQUEST, "invalid_config", safe_client_detail(&msg)),
        C::InvalidSpeedUrl(msg) => ApiError::new(StatusCode::BAD_REQUEST, "invalid_speed_url", safe_client_detail(&msg)),
        C::NoNodesToBenchmark(msg) => ApiError::new(StatusCode::BAD_REQUEST, "no_nodes_to_benchmark", safe_client_detail(&msg)),
        C::ConfigConflict(msg) => ApiError::conflict("config_conflict", safe_client_detail(&msg)),
        C::BenchmarkRunning(msg) => ApiError::conflict("benchmark_running", safe_client_detail(&msg)),
        C::NotFound(msg) => {
            let code = match scope {
                NotFoundScope::Node => "node_not_found",
                NotFoundScope::SpeedUrl => "speed_url_not_found",
                NotFoundScope::Benchmark => "benchmark_not_found",
                NotFoundScope::Generic => "not_found",
            };
            ApiError::not_found(code, safe_client_detail(&msg))
        }
        C::SaveFailed(_) => ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "config_save_failed", "配置保存失败，已保留原配置"),
        C::ApplyFailed(_) => ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "apply_config_failed", "配置应用失败，已尝试恢复原状态"),
        C::RollbackFailed(_) => ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "rollback_failed", "配置回滚失败，请检查服务端日志"),
        C::Upstream(msg) => ApiError::upstream("upstream_failed", safe_client_detail(&msg)),
        C::Timeout(msg) => ApiError::timeout("upstream_timeout", safe_client_detail(&msg)),
        C::Internal(_) => ApiError::internal("服务器内部处理失败"),
    }
}

pub fn update_error(err: t5_core::CoreError) -> ApiError {
    use t5_core::CoreError as C;
    match err {
        C::Timeout(_) => ApiError::timeout("update_check_timeout", "查询最新版本超时"),
        C::Upstream(_) | C::Internal(_) => ApiError::upstream("update_check_failed", "无法获取最新版本信息"),
        other => core_error(other, NotFoundScope::Generic),
    }
}

/// 4xx 客户端错误 detail 做基础脱敏与长度限制，不暴露内部路径。
fn safe_client_detail(msg: &str) -> String {
    let cleaned = sanitize_error_text(msg, &[]);
    if cleaned.is_empty() { "请求参数无效".to_string() } else { cleaned }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_view_never_contains_secrets_or_paths() {
        let mut cfg = Config::default();
        cfg.t5_auth = "super-secret-t5".to_string();
        cfg.web.password_hash = "hash-secret".to_string();
        cfg.web.jwt_secret = "jwt-secret".to_string();
        let view = config_view(&cfg, 7);
        let json = serde_json::to_value(view).unwrap();
        let s = serde_json::to_string(&json).unwrap();
        for forbidden in ["super-secret-t5", "hash-secret", "jwt-secret", "t5_auth\"", "password_hash", "jwt_secret", "config_path"] {
            if forbidden == "t5_auth\"" {
                assert!(!s.contains("\"t5_auth\""));
            } else {
                assert!(!s.contains(forbidden), "泄漏字段：{forbidden}");
            }
        }
        assert_eq!(json["t5_auth_configured"], true);
        assert_eq!(json["revision"], 7);
    }

    fn assert_no_sensitive_keys(value: &serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, val) in map {
                    assert!(
                        !matches!(key.as_str(), "password_hash" | "jwt_secret" | "t5_auth" | "config_path"),
                        "响应包含敏感或内部字段：{key}"
                    );
                    assert_no_sensitive_keys(val);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    assert_no_sensitive_keys(item);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn recursive_secret_scan_covers_wrappers() {
        let mut cfg = Config::default();
        cfg.t5_auth = "t5-secret-value".into();
        cfg.web.password_hash = "$argon2id$secret".into();
        cfg.web.jwt_secret = "jwt-secret-value".into();
        let nodes = vec![node_dto(&Node::new("1.2.3.4"))];
        let engine = engine_status_dto(&EngineStatus {
            running: false,
            addr: "127.0.0.1:10801".into(),
            upstream: String::new(),
            chain: "直连".into(),
            tunnel_pool: 0,
        }, "1.2.3.4:443", None);
        let view = config_view(&cfg, 1);
        let speed = speed_list_from_snapshot(&t5_core::SpeedSnapshot {
            current: cfg.effective_speed_url().to_string(),
            items: cfg.speed_urls.clone(),
            revision: 1,
        });
        let node_list = NodeList {
            items: nodes.clone(),
            configured_node: "1.2.3.4:443".into(),
            effective_node: None,
            revision: 1,
        };
        for value in [
            serde_json::to_value(&view).unwrap(),
            serde_json::to_value(&node_list).unwrap(),
            serde_json::to_value(&engine).unwrap(),
            serde_json::to_value(&speed).unwrap(),
        ] {
            assert_no_sensitive_keys(&value);
            let raw = value.to_string();
            assert!(!raw.contains("t5-secret-value"));
            assert!(!raw.contains("jwt-secret-value"));
            assert!(!raw.contains("argon2id"));
        }
    }

    #[test]
    fn engine_status_stopped_and_chain_normalization() {
        let stopped = EngineStatus {
            running: false,
            addr: "127.0.0.1:10801".into(),
            upstream: "1.2.3.4:443".into(),
            chain: "直连".into(),
            tunnel_pool: 0,
        };
        let dto = engine_status_dto(&stopped, "1.2.3.4:443", None);
        assert_eq!(dto.effective_node, None);
        assert_eq!(dto.chain_addr, "");
        assert_eq!(dto.configured_node, "1.2.3.4:443");

        let mut running = stopped.clone();
        running.running = true;
        running.upstream = "5.6.7.8:443".into();
        let dto = engine_status_dto(&running, "1.2.3.4:443", None);
        assert_eq!(dto.effective_node.as_deref(), Some("5.6.7.8:443"));
    }

    #[test]
    fn bench_and_sanitize() {
        let res = BenchResult {
            error: Some("CONNECT failed X-T5-Auth: abc1234567".into()),
            ..Default::default()
        };
        let dto = bench_result_dto(&res, Some("abc1234567"));
        assert_eq!(dto.status, "failed");
        let err = dto.error.unwrap();
        assert!(!err.contains("abc1234567"));
        assert_eq!(sanitize_error_text("X-T5-Auth:", &[]), "X-T5-Auth: ***");
        assert_eq!(sanitize_error_text("Authorization: a;b Authorization: c", &[]), "Authorization: ***");
        assert_eq!(sanitize_error_text("Authorization: a\nX-T5-Auth: b", &[]), "Authorization: ***\nX-T5-Auth: ***");
    }

    #[test]
    fn log_filter_case_insensitive_and_limit() {
        let lines = (0..5)
            .map(|i| LogLine {
                ts: i * 1000,
                level: if i % 2 == 0 { "info".into() } else { "WARN".into() },
                msg: format!("hello {i}"),
            })
            .collect();
        let out = filter_logs(lines, &crate::json::LogFilter {
            limit: 2,
            level: Some("warn".into()),
            q: Some("hello".into()),
        });
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].level, "WARN");
        assert!(out[0].timestamp.ends_with('Z'));
    }

    #[test]
    fn core_error_mapping_matrix() {
        use t5_core::CoreError as C;
        let cases = [
            (C::Validation("bad".into()), 400, "validation_failed"),
            (C::InvalidConfig("bad".into()), 400, "invalid_config"),
            (C::InvalidSpeedUrl("bad".into()), 400, "invalid_speed_url"),
            (C::NoNodesToBenchmark("none".into()), 400, "no_nodes_to_benchmark"),
            (C::ConfigConflict("conflict".into()), 409, "config_conflict"),
            (C::BenchmarkRunning("busy".into()), 409, "benchmark_running"),
            (C::SaveFailed("io /secret/path".into()), 500, "config_save_failed"),
            (C::ApplyFailed("apply".into()), 500, "apply_config_failed"),
            (C::RollbackFailed("rb".into()), 500, "rollback_failed"),
            (C::Upstream("502".into()), 502, "upstream_failed"),
            (C::Timeout("timeout".into()), 504, "upstream_timeout"),
            (C::Internal("secret detail".into()), 500, "internal_error"),
        ];
        for (err, status, code) in cases {
            let api = core_error(err, NotFoundScope::Generic);
            assert_eq!(api.status.as_u16(), status);
            assert_eq!(api.code, code);
        }
        assert_eq!(core_error(C::NotFound("x".into()), NotFoundScope::Node).code, "node_not_found");
        assert_eq!(core_error(C::NotFound("x".into()), NotFoundScope::SpeedUrl).code, "speed_url_not_found");
        assert_eq!(core_error(C::NotFound("x".into()), NotFoundScope::Benchmark).code, "benchmark_not_found");
        assert_eq!(core_error(C::NotFound("x".into()), NotFoundScope::Generic).code, "not_found");
        let internal = core_error(C::Internal("password_hash secret".into()), NotFoundScope::Generic);
        assert!(!internal.detail.contains("secret"));
        assert_eq!(update_error(C::Timeout("t".into())).code, "update_check_timeout");
        assert_eq!(update_error(C::Upstream("u".into())).code, "update_check_failed");
    }

    #[test]
    fn ipv6_configured_node_is_bracketed_in_views() {
        let mut cfg = Config::default();
        cfg.current_node = "[2001:db8::1]:443".into();
        cfg.upstream = "[2001:db8::1]:443".into();
        assert_eq!(configured_node(&cfg), "[2001:db8::1]:443");
        assert_eq!(config_view(&cfg, 1).configured_node, "[2001:db8::1]:443");
        cfg.current_node = "[2001:db8::1]:443".into();
        assert_eq!(configured_node(&cfg), "[2001:db8::1]:443");
    }
}

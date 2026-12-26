use crate::error::ApiError;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodeDto {
    pub ip: String,
    pub port: u16,
    pub region: String,
    pub entry_isp: String,
    pub exit_ip: String,
    pub exit_region: String,
    pub exit_isp: String,
    pub exit_asn: String,
    pub latency_ms: Option<u32>,
    pub speed_mbps: Option<f64>,
    pub measured_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineStatusDto {
    pub running: bool,
    pub listen_addr: String,
    pub configured_node: String,
    pub effective_node: Option<String>,
    pub chain_addr: String,
    pub tunnel_pool_size: usize,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatsSnapshotDto {
    pub up_bytes: u64,
    pub down_bytes: u64,
    pub conns: i64,
    pub sessions: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EgressInfoDto {
    pub target: String,
    pub interface: String,
    pub via_tun: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatusPayload {
    pub version: String,
    pub api_version: String,
    pub engine: EngineStatusDto,
    pub stats: StatsSnapshotDto,
    pub node_count: usize,
    pub resolve_domain: String,
    pub egress: EgressInfoDto,
    pub active_benchmark_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConfigView {
    pub revision: u64,
    pub listen_host: String,
    pub listen_port: u16,
    pub allow_lan: bool,
    pub resolve_domain: String,
    pub auto_start: bool,
    pub configured_node: String,
    pub fake_host: String,
    pub t5_auth_configured: bool,
    pub max_conns: u32,
    pub chain_enabled: bool,
    pub chain_addr: String,
    pub egress_interface: String,
    pub connect_timeout_ms: u64,
    pub tcp_nodelay: bool,
    pub tunnel_pool: bool,
    pub auto_reconnect: bool,
    pub auto_switch: bool,
    pub log_level: String,
    pub log_file: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretPatch {
    Keep,
    Set(String),
    Clear,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigChanges {
    pub listen_host: Option<String>,
    pub listen_port: Option<u16>,
    pub allow_lan: Option<bool>,
    pub resolve_domain: Option<String>,
    pub auto_start: Option<bool>,
    pub fake_host: Option<String>,
    pub t5_auth: SecretPatch,
    pub max_conns: Option<u32>,
    pub chain_enabled: Option<bool>,
    pub chain_addr: Option<String>,
    pub egress_interface: Option<String>,
    pub connect_timeout_ms: Option<u64>,
    pub tcp_nodelay: Option<bool>,
    pub tunnel_pool: Option<bool>,
    pub auto_reconnect: Option<bool>,
    pub auto_switch: Option<bool>,
    pub log_level: Option<String>,
    pub log_file: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigMutation {
    pub base_revision: u64,
    pub config: BTreeMap<String, Value>,
}

impl ConfigMutation {
    pub fn into_changes(self, full: bool) -> Result<(u64, ConfigChanges), ApiError> {
        if self.base_revision == 0 {
            return Err(ApiError::validation("base_revision 必须大于等于 1"));
        }
        let mut changes = ConfigChanges {
            listen_host: None,
            listen_port: None,
            allow_lan: None,
            resolve_domain: None,
            auto_start: None,
            fake_host: None,
            t5_auth: SecretPatch::Keep,
            max_conns: None,
            chain_enabled: None,
            chain_addr: None,
            egress_interface: None,
            connect_timeout_ms: None,
            tcp_nodelay: None,
            tunnel_pool: None,
            auto_reconnect: None,
            auto_switch: None,
            log_level: None,
            log_file: None,
        };
        for (key, value) in &self.config {
            match key.as_str() {
                "listen_host" => changes.listen_host = Some(read_value(value, key)?),
                "listen_port" => changes.listen_port = Some(read_value(value, key)?),
                "allow_lan" => changes.allow_lan = Some(read_value(value, key)?),
                "resolve_domain" => changes.resolve_domain = Some(read_value(value, key)?),
                "auto_start" => changes.auto_start = Some(read_value(value, key)?),
                "fake_host" => changes.fake_host = Some(read_value(value, key)?),
                "t5_auth" => {
                    changes.t5_auth = if value.is_null() {
                        SecretPatch::Clear
                    } else {
                        let secret: String = read_value(value, key)?;
                        if secret.trim().is_empty() {
                            return Err(ApiError::validation("t5_auth 不能为空字符串；清除请使用 null"));
                        }
                        SecretPatch::Set(secret)
                    }
                }
                "max_conns" => changes.max_conns = Some(read_value(value, key)?),
                "chain_enabled" => changes.chain_enabled = Some(read_value(value, key)?),
                "chain_addr" => changes.chain_addr = Some(read_value(value, key)?),
                "egress_interface" => changes.egress_interface = Some(read_value(value, key)?),
                "connect_timeout_ms" => changes.connect_timeout_ms = Some(read_value(value, key)?),
                "tcp_nodelay" => changes.tcp_nodelay = Some(read_value(value, key)?),
                "tunnel_pool" => changes.tunnel_pool = Some(read_value(value, key)?),
                "auto_reconnect" => changes.auto_reconnect = Some(read_value(value, key)?),
                "auto_switch" => changes.auto_switch = Some(read_value(value, key)?),
                "log_level" => {
                    let level: String = read_value(value, key)?;
                    if !matches!(level.as_str(), "trace" | "debug" | "info" | "warn" | "error") {
                        return Err(ApiError::validation(
                            "log_level 必须为小写 trace/debug/info/warn/error",
                        ));
                    }
                    changes.log_level = Some(level);
                }
                "log_file" => changes.log_file = Some(read_value(value, key)?),
                _ => return Err(ApiError::validation(format!("未知或只读配置字段：{key}"))),
            }
        }
        if full {
            let missing = [
                ("listen_host", changes.listen_host.is_none()),
                ("listen_port", changes.listen_port.is_none()),
                ("allow_lan", changes.allow_lan.is_none()),
                ("resolve_domain", changes.resolve_domain.is_none()),
                ("auto_start", changes.auto_start.is_none()),
                ("fake_host", changes.fake_host.is_none()),
                ("max_conns", changes.max_conns.is_none()),
                ("chain_enabled", changes.chain_enabled.is_none()),
                ("chain_addr", changes.chain_addr.is_none()),
                ("egress_interface", changes.egress_interface.is_none()),
                ("connect_timeout_ms", changes.connect_timeout_ms.is_none()),
                ("tcp_nodelay", changes.tcp_nodelay.is_none()),
                ("tunnel_pool", changes.tunnel_pool.is_none()),
                ("auto_reconnect", changes.auto_reconnect.is_none()),
                ("auto_switch", changes.auto_switch.is_none()),
                ("log_level", changes.log_level.is_none()),
                ("log_file", changes.log_file.is_none()),
            ]
            .into_iter()
            .find_map(|(name, absent)| if absent { Some(name) } else { None });
            if let Some(name) = missing {
                return Err(ApiError::validation(format!("PUT 缺少必填字段：{name}")));
            }
        }
        Ok((self.base_revision, changes))
    }
}

fn read_value<T: DeserializeOwned>(value: &Value, name: &str) -> Result<T, ApiError> {
    if value.is_null() {
        return Err(ApiError::validation(format!("{name} 不能为 null")));
    }
    serde_json::from_value(value.clone())
        .map_err(|_| ApiError::validation(format!("{name} 类型或格式不正确")))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BenchResultDto {
    pub status: String,
    pub latency_ms: Option<u32>,
    pub speed_mbps: Option<f64>,
    pub bytes: u64,
    pub duration_ms: Option<u64>,
    pub url: String,
    pub region: String,
    pub entry_isp: String,
    pub exit_ip: String,
    pub exit_region: String,
    pub exit_isp: String,
    pub exit_asn: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BenchmarkRunDto {
    pub run_id: String,
    pub kind: String,
    pub status: String,
    pub total: usize,
    pub completed: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub current_ip: Option<String>,
    pub current_port: Option<u16>,
    pub only_missing: Option<bool>,
    pub auto_pick: bool,
    pub result: Option<BenchResultDto>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodeList {
    pub items: Vec<NodeDto>,
    pub configured_node: String,
    pub effective_node: Option<String>,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResolveResult {
    pub domain: String,
    pub resolved_count: usize,
    pub resolved_items: Vec<NodeDto>,
    pub nodes: NodeList,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodeSelection {
    pub configured_node: String,
    pub effective_node: Option<String>,
    pub engine: EngineStatusDto,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SpeedUrlList {
    pub current: String,
    pub items: Vec<String>,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResetResult {
    pub config: ConfigView,
    pub engine: EngineStatusDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InterfaceInfoDto {
    pub name: String,
    pub id: String,
    pub guid: String,
    pub index: u32,
    pub ipv4: String,
    pub description: String,
    pub media: String,
    pub is_up: bool,
    pub is_tun: bool,
    pub is_virtual: bool,
    pub is_loopback: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LogLineDto {
    pub timestamp: String,
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateInfoDto {
    pub has_update: bool,
    pub current: String,
    pub latest: String,
    pub url: String,
    pub published_at: Option<String>,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthState {
    pub username: String,
    pub version: String,
    pub api_version: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangePasswordRequest {
    pub new_password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LoginResult {
    pub token: String,
    pub username: String,
    pub must_change_password: bool,
    pub expires_in: u64,
}

/// 字段省略时为 `None`；字段显式出现（包括 `null`）时必须能反序列化为 `T`。
fn non_null_opt<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    <T as serde::Deserialize<'de>>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainRequest {
    #[serde(default, deserialize_with = "non_null_opt")]
    pub domain: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeTargetRequest {
    pub ip: String,
    #[serde(default, deserialize_with = "non_null_opt")]
    pub port: Option<u16>,
}

impl NodeTargetRequest {
    pub fn effective_port(&self) -> u16 {
        self.port.unwrap_or(443)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchmarkStartRequest {
    pub only_missing: bool,
    pub auto_pick: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeedUrlRequest {
    pub url: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResetRequest {
    pub confirmation: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogQuery {
    pub limit: Option<usize>,
    pub level: Option<String>,
    pub q: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeedUrlDeleteQuery {
    pub url: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_requires_normal_fields_but_allows_omitted_secret() {
        let json = serde_json::json!({
            "base_revision": 3,
            "config": {
                "listen_host": "127.0.0.1", "listen_port": 10801, "allow_lan": false,
                "resolve_domain": "example.com", "auto_start": true, "fake_host": "example.com",
                "max_conns": 512, "chain_enabled": false, "chain_addr": "",
                "egress_interface": "", "connect_timeout_ms": 10000, "tcp_nodelay": true,
                "tunnel_pool": true, "auto_reconnect": true, "auto_switch": false,
                "log_level": "info", "log_file": ""
            }
        });
        let body: ConfigMutation = serde_json::from_value(json).unwrap();
        let (revision, changes) = body.into_changes(true).unwrap();
        assert_eq!(revision, 3);
        assert_eq!(changes.t5_auth, SecretPatch::Keep);
    }

    #[test]
    fn patch_distinguishes_missing_null_and_value() {
        let omitted: ConfigMutation = serde_json::from_value(serde_json::json!({
            "base_revision": 1, "config": {}
        }))
        .unwrap();
        assert_eq!(omitted.into_changes(false).unwrap().1.t5_auth, SecretPatch::Keep);

        let clear: ConfigMutation = serde_json::from_value(serde_json::json!({
            "base_revision": 1, "config": { "t5_auth": null }
        }))
        .unwrap();
        assert_eq!(clear.into_changes(false).unwrap().1.t5_auth, SecretPatch::Clear);

        let invalid: ConfigMutation = serde_json::from_value(serde_json::json!({
            "base_revision": 1, "config": { "listen_port": null }
        }))
        .unwrap();
        assert!(invalid.into_changes(false).is_err());
    }

    #[test]
    fn read_only_and_unknown_fields_are_rejected() {
        for field in ["configured_node", "t5_auth_configured", "web", "unknown"] {
            let body: ConfigMutation = serde_json::from_value(serde_json::json!({
                "base_revision": 1, "config": { field: "x" }
            }))
            .unwrap();
            assert!(body.into_changes(false).is_err());
        }
    }

    #[test]
    fn explicit_null_domain_and_port_are_rejected_but_omitted_ok() {
        let omitted_domain: DomainRequest = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(omitted_domain.domain, None);
        assert!(serde_json::from_value::<DomainRequest>(serde_json::json!({"domain": null})).is_err());

        let omitted_port: NodeTargetRequest = serde_json::from_value(serde_json::json!({"ip": "1.2.3.4"})).unwrap();
        assert_eq!(omitted_port.effective_port(), 443);
        assert!(serde_json::from_value::<NodeTargetRequest>(serde_json::json!({"ip": "1.2.3.4", "port": null})).is_err());
    }

    #[test]
    fn config_mutation_rejects_zero_base_revision_and_nonlowercase_log_level() {
        let zero: ConfigMutation = serde_json::from_value(serde_json::json!({
            "base_revision": 0, "config": {}
        }))
        .unwrap();
        assert_eq!(zero.into_changes(false).unwrap_err().code, "validation_failed");

        for bad in ["INFO", "INFO ", " info", " warning", "WARN"] {
            let body: ConfigMutation = serde_json::from_value(serde_json::json!({
                "base_revision": 1, "config": { "log_level": bad }
            }))
            .unwrap();
            let err = body.into_changes(false).unwrap_err();
            assert_eq!(err.code, "validation_failed", "{bad} 应返回 validation_failed");
        }
        for ok in ["trace", "debug", "info", "warn", "error"] {
            let body: ConfigMutation = serde_json::from_value(serde_json::json!({
                "base_revision": 1, "config": { "log_level": ok }
            }))
            .unwrap();
            assert_eq!(body.into_changes(false).unwrap().1.log_level.as_deref(), Some(ok));
        }
    }
}

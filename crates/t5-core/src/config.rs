//! 配置结构与 TOML 读写。
//!
//! - 所有 `Option` 字段带 `skip_serializing_if`（TOML 不支持 `None`）；
//! - 废弃的桌面字段保留在结构体上兼容读取，但 `skip_serializing` 不再写回文件；
//! - `save` 使用同目录临时文件 + `sync_all` + 原子替换，Unix 权限固定 0600；
//! - 首次迁移通过原始 `toml::Value` 区分新文件、缺 `[web]` 的旧文件与显式 `[web]`。

use crate::error::CoreError;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn default_port() -> u16 {
    443
}

/// 默认测速链接：1 MB 固定大小，便于快速采样。
pub const DEFAULT_SPEED_URL: &str = "https://speed.cloudflare.com/__down?bytes=1000000";

fn default_web_listen() -> String {
    "127.0.0.1:10110".to_string()
}

fn default_trusted_proxies() -> Vec<String> {
    vec!["127.0.0.1/32".to_string(), "::1/128".to_string()]
}

/// 内置可选的测速链接。
fn default_speed_urls() -> Vec<String> {
    vec![
        DEFAULT_SPEED_URL.to_string(),
        "https://speed.cloudflare.com/__down?bytes=10000000".to_string(),
        "https://speed.cloudflare.com/__down?bytes=99000000".to_string(),
    ]
}

/// 规范化的 `host:port` 格式化：IPv6 仅保留一层方括号（兼容已带括号的输入）。
pub fn format_host_port(host: &str, port: u16) -> String {
    let h = host.trim();
    let inner = h
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(h);
    if inner.contains(':') {
        format!("[{inner}]:{port}")
    } else {
        format!("{inner}:{port}")
    }
}

/// 从 `host:port` / `[v6]:port` / 裸主机地址中提取纯主机部分（去 `[]`），供探测等场景使用。
pub(crate) fn host_part(addr: &str) -> String {
    let s = addr.trim();
    if let Some(rest) = s.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return rest[..end].to_string();
        }
        return rest.to_string();
    }
    if s.parse::<std::net::Ipv6Addr>().is_ok() {
        return s.to_string();
    }
    match s.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => h.to_string(),
        _ => s.to_string(),
    }
}

fn is_valid_plain_host(h: &str) -> bool {
    !h.is_empty()
        && !h.contains(':')
        && !h.contains('[')
        && !h.contains(']')
        && !h.contains('/')
        && !h.contains('\\')
        && !h.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn parse_port_1_65535(p: &str) -> Option<u16> {
    if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    p.parse::<u16>().ok().filter(|&port| port != 0)
}

/// 严格解析并规范化上游节点地址；裸 IP（IPv4/IPv6）补默认端口，绝不产出 `[:]` 等畸形地址。
fn parse_canonical_node_addr(raw: &str, default_port: u16) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &rest[..close];
        let v6: std::net::Ipv6Addr = host.parse().ok()?;
        let tail = &rest[close + 1..];
        let port = if tail.is_empty() {
            default_port
        } else {
            parse_port_1_65535(tail.strip_prefix(':')?)?
        };
        return Some(format_host_port(&v6.to_string(), port));
    }
    if s.contains('[') || s.contains(']') {
        return None;
    }
    // 整个字符串本身是合法 IPv6：视为裸 IPv6 地址补默认端口（不把最后一个冒号段误当端口）。
    if let Ok(v6) = s.parse::<std::net::Ipv6Addr>() {
        return Some(format_host_port(&v6.to_string(), default_port));
    }
    if let Some((h, p)) = s.rsplit_once(':') {
        if !is_valid_plain_host(h) {
            return None;
        }
        let port = parse_port_1_65535(p)?;
        return Some(format_host_port(h, port));
    }
    if !is_valid_plain_host(s) {
        return None;
    }
    Some(format_host_port(s, default_port))
}

/// 一个候选 T5 节点及其最近一次探测结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Node {
    pub ip: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub region: String,
    pub entry_isp: String,
    pub exit_ip: String,
    pub exit_region: String,
    pub exit_isp: String,
    pub exit_asn: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_mbps: Option<f64>,
    /// 最近一次测速的 Unix 时间戳（秒）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_at: Option<u64>,
}

impl Default for Node {
    fn default() -> Self {
        Self {
            ip: String::new(),
            port: 443,
            region: String::new(),
            entry_isp: String::new(),
            exit_ip: String::new(),
            exit_region: String::new(),
            exit_isp: String::new(),
            exit_asn: String::new(),
            latency_ms: None,
            speed_mbps: None,
            measured_at: None,
        }
    }
}

impl Node {
    pub fn new(ip: impl Into<String>) -> Self {
        Self {
            ip: ip.into(),
            ..Default::default()
        }
    }

    pub fn addr(&self) -> String {
        format_host_port(&self.ip, self.port)
    }

    pub fn usable(&self) -> bool {
        self.latency_ms.is_some() || self.speed_mbps.is_some()
    }
}

/// Web 控制台配置。`Default` 面向**新配置文件**（启用并监听回环）。
/// 已存在文件缺少 `[web]` 时由迁移逻辑改为 `enabled = false`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct WebConfig {
    pub enabled: bool,
    pub listen: String,
    pub username: String,
    pub password_hash: String,
    pub must_change_password: bool,
    pub jwt_secret: String,
    pub token_ttl_hours: u64,
    pub cors_origins: Vec<String>,
    pub serve_static: bool,
    pub static_dir: String,
    pub trusted_proxies: Vec<String>,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            listen: default_web_listen(),
            username: "admin".to_string(),
            password_hash: String::new(),
            must_change_password: false,
            jwt_secret: String::new(),
            token_ttl_hours: 24,
            cors_origins: Vec::new(),
            serve_static: true,
            static_dir: String::new(),
            trusted_proxies: default_trusted_proxies(),
        }
    }
}

impl WebConfig {
    /// 严格解析 `listen` 为 `(host, port)`，绝不回退到 `0.0.0.0`。
    pub fn listen_parts(&self) -> Result<(String, u16), String> {
        let text = self.listen.trim();
        if text.is_empty() || text.contains('/') || text.chars().any(char::is_whitespace) {
            return Err(format!("非法 Web 监听地址：{}", self.listen));
        }
        let (host, port_str) = if let Some(rest) = text.strip_prefix('[') {
            let Some((h, tail)) = rest.split_once(']') else {
                return Err(format!("IPv6 监听地址缺少右括号：{}", self.listen));
            };
            let Some(p) = tail.strip_prefix(':') else {
                return Err(format!("Web 监听地址缺少端口：{}", self.listen));
            };
            if h.parse::<std::net::Ipv6Addr>().is_err() {
                return Err(format!("非法 IPv6 监听地址：{}", self.listen));
            }
            (h.to_string(), p)
        } else {
            let Some((h, p)) = text.rsplit_once(':') else {
                return Err(format!("Web 监听地址缺少端口：{}", self.listen));
            };
            if h.contains(':') {
                return Err(format!("IPv6 监听地址需使用方括号：{}", self.listen));
            }
            (h.to_string(), p)
        };
        if host.trim().is_empty() {
            return Err(format!("Web 监听 host 不能为空：{}", self.listen));
        }
        if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("Web 监听端口非法：{}", self.listen));
        }
        let port: u16 = port_str
            .parse()
            .map_err(|_| format!("Web 监听端口超出范围：{}", self.listen))?;
        Ok((host, port))
    }

    /// 是否绑定了非回环地址（解析失败时按对外暴露处理，确保给出告警）。
    pub fn exposed_to_network(&self) -> bool {
        match self.listen_parts() {
            Ok((host, _)) => {
                let h = host.trim();
                !(h == "127.0.0.1" || h.eq_ignore_ascii_case("localhost") || h == "::1")
            }
            Err(_) => true,
        }
    }
}

/// 从节点库中选出评分最高的可用节点，返回 `ip:port`。
pub fn pick_best(nodes: &[Node], exclude: Option<&str>) -> Option<String> {
    let mut best: Option<(&Node, f64)> = None;
    for n in nodes {
        let addr = n.addr();
        if exclude == Some(addr.as_str()) {
            continue;
        }
        if n.latency_ms.is_none() && n.speed_mbps.is_none() {
            continue;
        }
        let score = n.speed_mbps.unwrap_or(0.0) * 1000.0 - n.latency_ms.unwrap_or(9_999) as f64;
        if best.map(|(_, s)| score > s).unwrap_or(true) {
            best = Some((n, score));
        }
    }
    best.map(|(n, _)| n.addr())
}

/// 应用全部可配置项。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    // ---- 全局配置版本（必须位于 web/nodes 等表字段之前，保证 TOML 根级序列化） ----
    pub config_revision: u64,

    // ---- 入站 ----
    pub listen_host: String,
    pub listen_port: u16,
    pub allow_lan: bool,

    // ---- 上游 T5 ----
    pub resolve_domain: String,
    pub upstream: String,
    pub fake_host: String,
    pub t5_auth: String,
    pub max_conns: u32,

    // ---- Chain 一级代理 ----
    pub chain_enabled: bool,
    pub chain_addr: String,

    // ---- 转发行为 ----
    pub egress_interface: String,
    pub connect_timeout_ms: u64,
    pub tcp_nodelay: bool,
    pub tunnel_pool: bool,
    pub auto_reconnect: bool,
    pub auto_switch: bool,

    // ---- 测速 ----
    pub speed_urls: Vec<String>,
    pub speed_url: String,

    // ---- 日志 ----
    pub log_level: String,
    pub log_file: String,

    // ---- 应用行为（后端） ----
    /// 进程启动时是否自动启动代理引擎（迁移自 `autostart_connect`）。
    pub auto_start: bool,

    // ---- 废弃桌面字段：只读兼容，永不写回 ----
    #[serde(skip_serializing)]
    pub autostart: bool,
    #[serde(skip_serializing)]
    pub autostart_connect: bool,
    #[serde(skip_serializing)]
    pub start_minimized: bool,
    #[serde(skip_serializing)]
    pub close_to_tray: bool,
    #[serde(skip_serializing)]
    pub floating: bool,
    #[serde(skip_serializing)]
    pub theme: String,

    // ---- 数据 ----
    pub current_node: String,
    pub nodes: Vec<Node>,

    // ---- Web 控制台（保持最后一个字段，确保后续根级标量不会落入 [web]） ----
    pub web: WebConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            config_revision: 1,
            listen_host: "127.0.0.1".to_string(),
            listen_port: 10801,
            allow_lan: false,

            resolve_domain: "cloudnproxy.baidu.com".to_string(),
            upstream: "163.177.17.189:443".to_string(),
            fake_host: "cloudnproxy.baidu.com".to_string(),
            t5_auth: "1050504963".to_string(),
            max_conns: 512,

            chain_enabled: false,
            chain_addr: String::new(),

            egress_interface: String::new(),
            connect_timeout_ms: 10_000,
            tcp_nodelay: true,
            tunnel_pool: true,
            auto_reconnect: true,
            auto_switch: false,

            speed_urls: default_speed_urls(),
            speed_url: DEFAULT_SPEED_URL.to_string(),

            log_level: "info".to_string(),
            log_file: String::new(),

            auto_start: true,
            autostart: false,
            autostart_connect: true,
            start_minimized: true,
            close_to_tray: true,
            floating: false,
            theme: "system".to_string(),

            current_node: String::new(),
            nodes: Vec::new(),

            web: WebConfig::default(),
        }
    }
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 同目录临时文件 + fsync + 原子替换。失败时删除临时文件且不破坏原文件。
pub(crate) fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    std::fs::create_dir_all(&parent)?;
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config.toml".to_string());
    let pid = std::process::id();

    for _ in 0..16 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".{name}.{pid}.{seq}.tmp"));
        let file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };

        let result = (|| -> std::io::Result<()> {
            let mut w = file;
            w.write_all(bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                w.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
            w.sync_all()?;
            drop(w);
            std::fs::rename(&tmp, path)?;
            Ok(())
        })();

        match result {
            Ok(()) => {
                #[cfg(unix)]
                if let Ok(dir_file) = std::fs::File::open(&parent) {
                    let _ = dir_file.sync_all();
                }
                return Ok(());
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "无法分配唯一的临时配置文件名",
    ))
}

fn migration_backup_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config.toml".to_string());
    path.with_file_name(format!("{name}.v0.2.bak"))
}

impl Config {
    pub fn listen_addr(&self) -> String {
        let host = if self.allow_lan {
            "0.0.0.0"
        } else {
            self.listen_host.as_str()
        };
        format_host_port(host, self.listen_port)
    }

    pub fn effective_speed_url(&self) -> &str {
        let u = self.speed_url.trim();
        if u.is_empty() {
            DEFAULT_SPEED_URL
        } else {
            u
        }
    }

    pub fn upstream_addr(&self) -> String {
        if !self.current_node.trim().is_empty() {
            if let Some(c) = parse_canonical_node_addr(&self.current_node, default_port()) {
                return c;
            }
        }
        if let Some(c) = parse_canonical_node_addr(&self.upstream, default_port()) {
            return c;
        }
        let fallback = if !self.current_node.trim().is_empty() {
            self.current_node.trim()
        } else {
            self.upstream.trim()
        };
        fallback.to_string()
    }

    /// 规范化测速链接列表：去空去重、非空，且恒包含当前生效的 `speed_url`。
    pub fn normalize_speed_urls(&mut self) {
        let mut items: Vec<String> = Vec::with_capacity(self.speed_urls.len());
        for raw in &self.speed_urls {
            let u = raw.trim();
            if !u.is_empty() && !items.iter().any(|x| x == u) {
                items.push(u.to_string());
            }
        }
        let current = self.effective_speed_url().to_string();
        self.speed_url = current.clone();
        if !items.iter().any(|u| u == &current) {
            items.push(current);
        }
        self.speed_urls = items;
    }

    /// 更新节点列表：保留已有节点的探测结果，新增缺失的，删除已消失的。
    pub fn merge_node_ips(&mut self, ips: &[String]) {
        let mut kept: Vec<Node> = Vec::with_capacity(ips.len());
        for ip in ips {
            match self.nodes.iter().find(|n| &n.ip == ip) {
                Some(existing) => kept.push(existing.clone()),
                None => kept.push(Node::new(ip.clone())),
            }
        }
        self.nodes = kept;
    }

    fn migrate_speed_urls(&mut self) {
        const OLD: &str = "https://speed.cloudflare.com/__down?bytes=100000000";
        const NEW: &str = "https://speed.cloudflare.com/__down?bytes=99000000";
        for u in self.speed_urls.iter_mut() {
            if u == OLD {
                *u = NEW.to_string();
            }
        }
        if self.speed_url == OLD {
            self.speed_url = NEW.to_string();
        }
    }

    /// 校验业务字段合法性并规范化 `log_level`。
    pub fn validate_business(&mut self) -> Result<(), CoreError> {
        if self.listen_port == 0 {
            return Err(CoreError::validation("listen_port 必须在 1-65535 之间"));
        }
        let raw_host = self.listen_host.trim();
        let unwrapped = match raw_host.strip_prefix('[') {
            Some(rest) => rest
                .strip_suffix(']')
                .ok_or_else(|| CoreError::validation(format!("非法 listen_host：{raw_host}")))?,
            None => raw_host,
        };
        if unwrapped.is_empty()
            || unwrapped.contains('[')
            || unwrapped.contains(']')
            || unwrapped.chars().any(|c| c.is_whitespace() || c == '/' || c == '\\')
        {
            return Err(CoreError::validation(format!("非法 listen_host：{}", self.listen_host)));
        }
        if unwrapped.contains(':') {
            let v6: std::net::Ipv6Addr = unwrapped
                .parse()
                .map_err(|_| CoreError::validation(format!("非法 IPv6 listen_host：{raw_host}")))?;
            self.listen_host = v6.to_string();
        } else {
            self.listen_host = unwrapped.to_string();
        }
        let level = self.log_level.trim().to_ascii_lowercase();
        if !matches!(level.as_str(), "trace" | "debug" | "info" | "warn" | "error") {
            return Err(CoreError::validation(format!("非法 log_level：{}", self.log_level)));
        }
        self.log_level = level;

        if self.chain_enabled {
            let addr = self.chain_addr.trim();
            let valid = addr
                .rsplit_once(':')
                .and_then(|(h, p)| {
                    if h.trim().is_empty() {
                        None
                    } else {
                        p.parse::<u16>().ok().filter(|&port| port != 0)
                    }
                })
                .is_some();
            if !valid {
                return Err(CoreError::validation(
                    "chain_enabled 开启时 chain_addr 必须为有效的 host:port（端口 1-65535）",
                ));
            }
        }
        for (name, val) in [("fake_host", &self.fake_host), ("t5_auth", &self.t5_auth)] {
            if val.contains('\r') || val.contains('\n') {
                return Err(CoreError::validation(format!("{name} 不能包含换行符")));
            }
        }

        if !self.upstream.trim().is_empty() {
            self.upstream = parse_canonical_node_addr(&self.upstream, default_port()).ok_or_else(|| {
                CoreError::validation(format!("非法 upstream 节点地址：{}", self.upstream))
            })?;
        }
        if !self.current_node.trim().is_empty() {
            self.current_node =
                parse_canonical_node_addr(&self.current_node, default_port()).ok_or_else(|| {
                    CoreError::validation(format!("非法 current_node 节点地址：{}", self.current_node))
                })?;
        }
        Ok(())
    }

    /// 从文件文本解析并应用迁移语义（不写盘、不建备份）。
    pub fn from_toml_str(text: &str) -> Result<Self, CoreError> {
        let raw: toml::Value = toml::from_str(text)
            .map_err(|e| CoreError::invalid_config(format!("config 解析失败: {e}")))?;
        let mut cfg: Config = toml::from_str(text)
            .map_err(|e| CoreError::invalid_config(format!("config 解析失败: {e}")))?;
        let legacy = is_legacy_toml(&raw);
        let table = raw
            .as_table()
            .ok_or_else(|| CoreError::invalid_config("配置根节点必须是 TOML 表"))?;

        match table.get("web").and_then(|v| v.as_table()) {
            None => {
                cfg.web = WebConfig {
                    enabled: false,
                    ..WebConfig::default()
                };
            }
            Some(web_table) => {
                // 已存在 [web] 但未显式写 enabled 时，不静默开启管理面。
                if web_table.get("enabled").is_none() {
                    cfg.web.enabled = false;
                }
            }
        }

        cfg.auto_start = table
            .get("auto_start")
            .and_then(|v| v.as_bool())
            .or_else(|| table.get("autostart_connect").and_then(|v| v.as_bool()))
            .unwrap_or(true);

        cfg.config_revision = table
            .get("config_revision")
            .and_then(|v| v.as_integer())
            .filter(|&n| n >= 1)
            .map(|n| n as u64)
            .unwrap_or(1);

        if legacy {
            cfg.migrate_speed_urls();
        }
        cfg.normalize_speed_urls();
        Ok(cfg)
    }

    pub fn load(path: &Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let mut cfg = Self::from_toml_str(&text)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
        cfg.validate_business()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
        cfg.web
            .parse_listen_checked()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        Ok(cfg)
    }

    pub fn load_or_default(path: &Path) -> Self {
        if path.exists() {
            Self::load(path).unwrap_or_default()
        } else {
            Self::default()
        }
    }

    /// 供 daemon 在 `Authenticator` / 引擎 / 后台任务启动前调用的迁移入口。
    ///
    /// - 文件不存在：写入 `Config::default()`（web 启用 + 回环监听，auto_start=true）；
    /// - 文件已存在：按原始 `toml::Value` 迁移，首次写回前创建不覆盖的 `config.toml.v0.2.bak`；
    /// - 非法 TOML、非法端口、非法 listen 直接报错，不修改原文件。
    pub fn load_and_migrate(path: &Path) -> Result<Self, CoreError> {
        if !path.exists() {
            let mut cfg = Config::default();
            cfg.validate_business()?;
            cfg.web.parse_listen_checked().map_err(CoreError::invalid_config)?;
            cfg.save(path).map_err(|e| {
                CoreError::save_failed(format!("写入默认配置失败 {}: {e}", path.display()))
            })?;
            return Ok(cfg);
        }

        let text = std::fs::read_to_string(path)
            .map_err(|e| CoreError::internal(format!("读取配置失败 {}: {e}", path.display())))?;
        let mut cfg = Self::from_toml_str(&text)?;
        cfg.validate_business()
            .map_err(|e| CoreError::invalid_config(e.to_string()))?;
        cfg.web.parse_listen_checked().map_err(CoreError::invalid_config)?;

        // 写回与备份共用同一个旧格式判定：仅旧格式才写回与建原文备份；已是 v0.3 格式原样不动。
        let is_legacy = toml::from_str::<toml::Value>(&text)
            .ok()
            .map(|v| is_legacy_toml(&v))
            .unwrap_or(true);
        if is_legacy {
            let bak = migration_backup_path(path);
            if !bak.exists() {
                write_atomic_bytes(&bak, text.as_bytes()).map_err(|e| {
                    CoreError::save_failed(format!("创建迁移备份失败 {}: {e}", bak.display()))
                })?;
            }
            cfg.save(path).map_err(|e| {
                CoreError::save_failed(format!("保存迁移配置失败 {}: {e}", path.display()))
            })?;
        }
        Ok(cfg)
    }

    /// `load_and_migrate` 的别名，便于 daemon 语义化调用。
    pub fn migrate_file(path: &Path) -> Result<Self, CoreError> {
        Self::load_and_migrate(path)
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = toml::to_string_pretty(self).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("config 序列化失败: {e}"))
        })?;
        write_atomic_bytes(path, text.as_bytes())
    }
}

fn is_legacy_toml(raw: &toml::Value) -> bool {
    let Some(table) = raw.as_table() else {
        return true;
    };
    let has_desktop = [
        "autostart",
        "autostart_connect",
        "start_minimized",
        "close_to_tray",
        "floating",
        "theme",
    ]
    .iter()
    .any(|k| table.contains_key(*k));
    let bad_revision = table
        .get("config_revision")
        .and_then(|v| v.as_integer())
        .map(|n| n < 1)
        .unwrap_or(true);
    let web_missing_enabled = match table.get("web") {
        None => true,
        Some(w) => w.as_table().map(|t| t.get("enabled").is_none()).unwrap_or(false),
    };
    bad_revision || has_desktop || web_missing_enabled || !table.contains_key("auto_start")
}

impl WebConfig {
    fn parse_listen_checked(&self) -> Result<(), String> {
        self.listen_parts().map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "t5-core-cfg-test-{}-{seq}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn new_defaults_match_contract() {
        let cfg = Config::default();
        assert!(cfg.web.enabled);
        assert_eq!(cfg.web.listen, "127.0.0.1:10110");
        assert!(cfg.auto_start);
        assert_eq!(cfg.config_revision, 1);
        assert!(cfg.web.cors_origins.is_empty());
        assert!(cfg.web.serve_static);
        assert_eq!(cfg.web.static_dir, "");
        assert_eq!(
            cfg.web.trusted_proxies,
            vec!["127.0.0.1".to_string() + "/32", "::1/128".to_string()]
        );
        assert_eq!(cfg.web.listen_parts().unwrap(), ("127.0.0.1".into(), 10110));
    }

    #[test]
    fn new_file_migration_writes_enabled_web() {
        let dir = TempDir::new();
        let p = dir.path("config.toml");
        let cfg = Config::load_and_migrate(&p).unwrap();
        assert!(cfg.web.enabled);
        assert!(p.exists());
        assert!(!dir.path("config.toml.v0.2.bak").exists());
        let loaded = Config::load_and_migrate(&p).unwrap();
        assert!(loaded.web.enabled);
        assert!(
            !dir.path("config.toml.v0.2.bak").exists(),
            "新格式文件第二次启动不得产生伪 v0.2.bak"
        );
    }

    #[test]
    fn web_section_omitting_enabled_defaults_to_disabled() {
        let dir = TempDir::new();
        let p = dir.path("config.toml");
        let original = "config_revision = 3\nauto_start = true\n[web]\nusername = \"root-admin\"\n";
        std::fs::write(&p, original).unwrap();
        let cfg = Config::load_and_migrate(&p).unwrap();
        assert!(!cfg.web.enabled, "[web] 省略 enabled 时按安全旧默认 false 处理");
        assert_eq!(cfg.web.username, "root-admin");
        assert_eq!(cfg.web.listen, "127.0.0.1:10110");
        assert_eq!(cfg.config_revision, 3);

        let bak_path = dir.path("config.toml.v0.2.bak");
        assert_eq!(std::fs::read_to_string(&bak_path).unwrap(), original, "首次迁移必须备份原文");

        // 第二次启动文件已是完整 v0.3 格式：不再重写、不覆盖原备份
        let cfg2 = Config::load_and_migrate(&p).unwrap();
        assert_eq!(cfg2.config_revision, 3);
        assert_eq!(std::fs::read_to_string(&bak_path).unwrap(), original);
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            toml::to_string_pretty(&cfg).unwrap()
        );
    }

    #[test]
    fn upstream_canonical_ipv6_and_invalid_ports() {
        for (input, expected) in [
            ("::1", "[::1]:443"),
            ("2001:db8::443", "[2001:db8::443]:443"),
            ("[::1]", "[::1]:443"),
            ("[::1]:8443", "[::1]:8443"),
            ("163.177.17.189", "163.177.17.189:443"),
            ("163.177.17.189:1080", "163.177.17.189:1080"),
        ] {
            let mut cfg = Config {
                current_node: String::new(),
                upstream: input.to_string(),
                ..Config::default()
            };
            assert_eq!(cfg.upstream_addr(), expected, "upstream_addr 规范化 {input}");
            cfg.validate_business().unwrap();
            assert_eq!(cfg.upstream, expected);
            assert_eq!(cfg.upstream_addr(), expected);
        }

        // 畸形 IPv6 绝不拼成 [:]:1；非法端口/非括号冒号端口残留一律拒绝
        for bad in [
            "1.2.3.4:0",
            "1.2.3.4:70000",
            "1.2.3.4:abc",
            "[::1]:0",
            "[::1]:70000",
            "[::1]:abc",
            "[:]:1",
            "[not-ip]:443",
            "[::1",
        ] {
            let mut cfg = Config {
                current_node: bad.to_string(),
                ..Config::default()
            };
            assert!(cfg.validate_business().is_err(), "应拒绝非法 current_node: {bad}");
            let mut cfg2 = Config {
                upstream: bad.to_string(),
                ..Config::default()
            };
            assert!(cfg2.validate_business().is_err(), "应拒绝非法 upstream: {bad}");
        }

        // current_node 为空时走 upstream 回退
        let mut fallback = Config {
            current_node: String::new(),
            upstream: "::1".into(),
            ..Config::default()
        };
        fallback.validate_business().unwrap();
        assert_eq!(fallback.upstream_addr(), "[::1]:443");
    }

    #[test]
    fn ipv6_host_port_and_speed_urls_normalization() {
        assert_eq!(format_host_port("::1", 443), "[::1]:443");
        assert_eq!(format_host_port("[::1]", 443), "[::1]:443");
        assert_eq!(format_host_port("1.2.3.4", 8080), "1.2.3.4:8080");
        assert_eq!(Node::new("::1").addr(), "[::1]:443");
        assert_eq!(host_part("[2001:db8::1]:443"), "2001:db8::1");
        assert_eq!(host_part("163.177.17.189:443"), "163.177.17.189");
        assert_eq!(host_part("::1"), "::1");
        assert_eq!(host_part("[::1]"), "::1");

        let mut cfg = Config {
            listen_host: "[::1]".to_string(),
            speed_urls: Vec::new(),
            speed_url: "https://custom.example/dl".to_string(),
            current_node: "[2001:db8::1]:443".to_string(),
            ..Config::default()
        };
        cfg.validate_business().unwrap();
        assert_eq!(cfg.listen_addr(), format!("[::1]:{}", cfg.listen_port));
        assert_eq!(cfg.upstream_addr(), "[2001:db8::1]:443");

        cfg.normalize_speed_urls();
        assert_eq!(cfg.speed_urls, vec!["https://custom.example/dl".to_string()]);
        assert_eq!(cfg.effective_speed_url(), "https://custom.example/dl");

        let mut empty = Config {
            speed_urls: Vec::new(),
            speed_url: String::new(),
            ..Config::default()
        };
        empty.normalize_speed_urls();
        assert_eq!(empty.speed_urls, vec![DEFAULT_SPEED_URL.to_string()]);
        assert_eq!(empty.speed_url, DEFAULT_SPEED_URL);

        let mut bad_v6 = Config {
            listen_host: "::not-ipv6".to_string(),
            ..Config::default()
        };
        assert!(bad_v6.validate_business().is_err());
    }

    #[test]
    fn missing_web_and_autostart_priority_migration() {
        let dir = TempDir::new();
        let p = dir.path("config.toml");
        let original = r#"
listen_host = "127.0.0.1"
listen_port = 10808
autostart_connect = false
start_minimized = false
theme = "dark"
"#;
        std::fs::write(&p, original).unwrap();
        let cfg = Config::load_and_migrate(&p).unwrap();
        assert!(!cfg.web.enabled, "旧文件缺 [web] 不得自动开启 Web");
        assert_eq!(cfg.web.listen, "127.0.0.1:10110");
        assert!(!cfg.auto_start, "autostart_connect=false 必须保留");
        assert_eq!(cfg.config_revision, 1);
        assert_eq!(cfg.listen_port, 10808);

        let bak = std::fs::read_to_string(dir.path("config.toml.v0.2.bak")).unwrap();
        assert_eq!(bak, original, "首次迁移备份必须保留原始内容");

        let written = std::fs::read_to_string(&p).unwrap();
        for key in [
            "autostart_connect",
            "start_minimized",
            "close_to_tray",
            "autostart",
            "floating",
            "theme",
        ] {
            assert!(!written.contains(key), "写回文件不得包含桌面字段 {key}");
        }

        // 第二次启动不得覆盖备份，也不得回退 revision / auto_start
        let mut edited: Config = toml::from_str(&written).unwrap();
        edited.config_revision = 42;
        edited.save(&p).unwrap();
        let again = Config::load_and_migrate(&p).unwrap();
        assert_eq!(again.config_revision, 42);
        assert_eq!(std::fs::read_to_string(dir.path("config.toml.v0.2.bak")).unwrap(), original);
    }

    #[test]
    fn auto_start_beats_autostart_connect_and_explicit_web_kept() {
        let dir = TempDir::new();
        let p = dir.path("config.toml");
        std::fs::write(
            &p,
            r#"
auto_start = false
autostart_connect = true

[web]
enabled = false
listen = "0.0.0.0:10110"
token_ttl_hours = 48
"#,
        )
        .unwrap();
        let cfg = Config::load_and_migrate(&p).unwrap();
        assert!(!cfg.auto_start);
        assert!(!cfg.web.enabled);
        assert_eq!(cfg.web.listen, "0.0.0.0:10110");
        assert_eq!(cfg.web.token_ttl_hours, 48);

        std::fs::write(
            &p,
            "auto_start = true\nautostart_connect = false\n",
        )
        .unwrap();
        let cfg2 = Config::load_and_migrate(&p).unwrap();
        assert!(cfg2.auto_start);
    }

    #[test]
    fn strict_listen_and_bad_port_fail_without_touching_file() {
        let dir = TempDir::new();
        let p = dir.path("config.toml");
        for listen in ["bad", ":10110", "0.0.0.0:abc", "127.0.0.1:70000", "::1:10110"] {
            let text = format!("listen_host = \"127.0.0.1\"\n[web]\nenabled = true\nlisten = \"{listen}\"\n");
            std::fs::write(&p, &text).unwrap();
            assert!(Config::load_and_migrate(&p).is_err(), "应拒绝 {listen}");
            assert_eq!(std::fs::read_to_string(&p).unwrap(), text);
        }

        let bad_port = "listen_port = 70000\n[web]\nlisten = \"127.0.0.1:10110\"\n";
        std::fs::write(&p, bad_port).unwrap();
        assert!(Config::load_and_migrate(&p).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), bad_port);
    }

    #[test]
    fn atomic_save_replaces_and_cleans_up_on_failure() {
        let dir = TempDir::new();
        let p = dir.path("config.toml");
        let mut cfg = Config::default();
        cfg.listen_port = 12001;
        cfg.save(&p).unwrap();
        assert!(cfg.web.listen_parts().is_ok());

        cfg.listen_port = 12002;
        cfg.save(&p).unwrap();
        let loaded = Config::load(&p).unwrap();
        assert_eq!(loaded.listen_port, 12002);

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(std::fs::metadata(&p).unwrap().mode() & 0o777, 0o600);
        }

        // 目标路径是非空目录时 rename 失败：原目录内容不受影响且无临时文件残留
        let target_dir = dir.path("blocked.toml");
        std::fs::create_dir(&target_dir).unwrap();
        std::fs::write(target_dir.join("keep.txt"), b"keep").unwrap();
        assert!(cfg.save(&target_dir).is_err());
        assert!(target_dir.join("keep.txt").exists());

        let entries: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!entries.iter().any(|n| n.ends_with(".tmp")), "残留临时文件：{entries:?}");
    }

    #[cfg(unix)]
    #[test]
    fn failed_write_to_unwritable_parent_preserves_existing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let sub = dir.0.join("ro");
        std::fs::create_dir(&sub).unwrap();
        let p = sub.join("config.toml");
        std::fs::write(&p, "listen_port = 12345\n").unwrap();
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o555)).unwrap();
        let res = Config::default().save(&p);
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(res.is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "listen_port = 12345\n");
    }
}

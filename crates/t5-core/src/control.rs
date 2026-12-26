//! 控制层：配置、引擎、节点、测速任务、日志、统计与认证持久化的统一业务入口。
//!
//! 线程与持久化模型：
//! - 所有 `config.toml` 写入都经过同一个 `persist_lock`（`tokio::sync::Mutex<()>`）；
//! - 临界区内完成「读取当前值 → 校验 revision / 测速状态 / 代际 → 构造候选 → 原子写盘 → 提交内存」；
//! - 业务事件只在成功提交后发布；旧 [`Event`] 与 v1 [`V1Event`] 分别推送到各自总线；
//! - release 配置 `panic = "abort"`，因此不承诺 panic 后由 `Drop` 收尾；所有可恢复错误路径都显式释放测速互斥并进入终态。

use crate::bench::BenchResult;
use crate::config::{format_host_port, Config, Node};
use crate::engine::{EngineHandle, EngineStatus};
use crate::error::CoreError;
use crate::events::{BenchDone, BenchProgress, BenchStarted, Event, EventBus, StatsTick, V1Event, V1EventBus};
use crate::logbuf::{self, LogLine, LogSink};
use crate::netinfo::{EgressInfo, InterfaceInfo};
use crate::stats::{Stats, StatsSnapshot};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const EGRESS_CACHE_TTL: Duration = Duration::from_secs(3);

/// 需要重启引擎才生效的配置字段。
const RESTART_FIELDS: &[&str] = &[
    "listen_host",
    "listen_port",
    "allow_lan",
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
];

/// 旧 RPC `get_status` 的返回体（保持原有字段与序列化不变）。
#[derive(Debug, Clone, Serialize)]
pub struct StatusPayload {
    pub engine: EngineStatus,
    pub stats: StatsSnapshot,
    pub nodes: usize,
    pub resolve_domain: String,
    pub config_path: String,
    pub egress: EgressInfo,
    pub version: String,
}

/// v1 配置写输入中的凭证修改方式。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SecretPatch {
    #[default]
    Keep,
    Set(String),
    Clear,
}

/// v1 PUT/PATCH 配置字段变更（未出现的字段为 `None` 表示保持原值）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ConfigPatch {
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

/// `ConfigChanges` 别名，便于上层命名对齐。
pub type ConfigChanges = ConfigPatch;

impl ConfigPatch {
    /// 在内存构造候选（不修改 `base`、不递增 revision），返回候选与变更字段名列表。
    pub fn apply_to(&self, base: &Config) -> Result<(Config, Vec<String>), CoreError> {
        let mut c = base.clone();

        macro_rules! set_opt {
            ($field:ident) => {
                if let Some(v) = &self.$field {
                    c.$field = v.clone();
                }
            };
        }

        set_opt!(listen_host);
        set_opt!(listen_port);
        set_opt!(allow_lan);
        set_opt!(resolve_domain);
        set_opt!(auto_start);
        set_opt!(fake_host);
        match &self.t5_auth {
            SecretPatch::Keep => {}
            SecretPatch::Set(v) => {
                if v.trim().is_empty() {
                    return Err(CoreError::validation("t5_auth 不能为空字符串；清除请使用 null"));
                }
                c.t5_auth = v.clone();
            }
            SecretPatch::Clear => {
                c.t5_auth.clear();
            }
        }
        set_opt!(max_conns);
        set_opt!(chain_enabled);
        set_opt!(chain_addr);
        set_opt!(egress_interface);
        set_opt!(connect_timeout_ms);
        set_opt!(tcp_nodelay);
        set_opt!(tunnel_pool);
        set_opt!(auto_reconnect);
        set_opt!(auto_switch);
        set_opt!(log_level);
        set_opt!(log_file);

        // 先校验并规范化字段，再与基准做规范化后的差异比较（如 `[::1]` 规范化回 `::1` 不算变更）。
        c.validate_business()?;
        let changed = diff_business_fields(base, &c);
        Ok((c, changed))
    }
}

/// 手动选节点或自动选优提交结果。
#[derive(Debug, Clone, Serialize)]
pub struct NodeSelectionSnapshot {
    pub configured_node: String,
    pub effective_node: Option<String>,
    pub revision: u64,
}

/// 节点列表快照。
#[derive(Debug, Clone, Serialize)]
pub struct NodeListSnapshot {
    pub items: Vec<Node>,
    pub configured_node: String,
    pub effective_node: Option<String>,
    pub revision: u64,
}

/// 节点解析结果。
#[derive(Debug, Clone, Serialize)]
pub struct ResolveOutcome {
    pub domain: String,
    pub resolved_items: Vec<Node>,
    pub resolved_count: usize,
    pub nodes: NodeListSnapshot,
}

/// 测速链接快照。
#[derive(Debug, Clone, Serialize)]
pub struct SpeedSnapshot {
    pub current: String,
    pub items: Vec<String>,
    pub revision: u64,
}

/// v1 聚合状态快照。
#[derive(Debug, Clone, Serialize)]
pub struct StatusSnapshot {
    pub engine: EngineStatus,
    pub configured_node: String,
    pub effective_node: Option<String>,
    pub last_error: Option<String>,
    pub revision: u64,
    pub active_benchmark_id: Option<String>,
    pub stats: StatsSnapshot,
    pub egress: EgressInfo,
    pub resolve_domain: String,
    pub node_count: usize,
}

/// 日志查询条件（`limit` 默认 200、范围 1–2000；`level` 精确级别；`q` 消息子串）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogQuery {
    pub limit: Option<usize>,
    pub level: Option<String>,
    pub q: Option<String>,
}

/// 测速任务类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BenchmarkKind {
    Single,
    Batch,
}

impl BenchmarkKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Batch => "batch",
        }
    }
}

/// 测速任务自身状态（节点测不通只计入 `failed` 计数，不把任务置为 `Failed`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BenchmarkStatus {
    Running,
    Completed,
    Failed,
}

impl BenchmarkStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

/// 单节点与批量统一的测速任务快照（内存只保留当前/最近一次）。
/// 时间字段使用 Unix 毫秒，由 API 层转换为 RFC 3339。
#[derive(Debug, Clone, Serialize)]
pub struct BenchmarkRun {
    pub run_id: String,
    pub kind: BenchmarkKind,
    pub status: BenchmarkStatus,
    pub total: usize,
    pub completed: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub current_ip: Option<String>,
    pub current_port: Option<u16>,
    pub only_missing: Option<bool>,
    pub auto_pick: bool,
    pub result: Option<BenchResult>,
    pub started_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    pub error: Option<String>,
}

impl BenchmarkRun {
    pub fn started_at_secs(&self) -> u64 {
        self.started_at_ms / 1000
    }

    pub fn started_at_rfc3339(&self) -> String {
        logbuf::unix_millis_to_rfc3339(self.started_at_ms)
    }

    pub fn finished_at_rfc3339(&self) -> Option<String> {
        self.finished_at_ms.map(logbuf::unix_millis_to_rfc3339)
    }
}

type EgressCache = Option<(Instant, String, EgressInfo)>;

/// 应用控制层。内部共享 `Arc` 状态，可自由 clone 进后台任务。
#[derive(Clone)]
pub struct Controller {
    cfg: Arc<Mutex<Config>>,
    engine: Arc<Mutex<Option<EngineHandle>>>,
    pub bench_running: Arc<AtomicBool>,
    pub logs: LogSink,
    pub stats: Stats,
    pub events: EventBus,
    pub v1_events: V1EventBus,
    pub client: reqwest::Client,
    config_path: Arc<PathBuf>,
    /// 所有 `config.toml` 写入共用的异步持久化锁。
    persist_lock: Arc<Mutex<()>>,
    /// 串行化引擎启停操作（幂等保证）。
    engine_op: Arc<Mutex<()>>,
    /// 当前/最近一次测速任务快照。
    bench_state: Arc<StdMutex<Option<BenchmarkRun>>>,
    last_error: Arc<StdMutex<Option<String>>>,
    /// 内存数据代际（启动为 1，重置提交时递增，不持久化）。
    data_generation: Arc<AtomicU64>,
    /// 引擎代际，用于忽略旧引擎的回调任务。
    engine_gen: Arc<AtomicU64>,
    egress_cache: Arc<StdMutex<EgressCache>>,
    /// 测试故障注入：接下来 N 次写盘直接失败。
    fail_saves: Arc<AtomicUsize>,
    /// 测试故障注入：接下来 N 次引擎启动直接失败。
    fail_engine_starts: Arc<AtomicUsize>,
    /// 测试故障注入：下一次测速 worker 触发 panic（验证外层监督收尾）。
    fail_bench_panic: Arc<AtomicBool>,
    /// GitHub Release 查询短期缓存（仅缓存成功结果，锁内串行回源防惊群）。
    update_cache: Arc<Mutex<Option<(Instant, UpdateInfo)>>>,
}

impl Controller {
    pub fn new(
        mut cfg: Config,
        logs: LogSink,
        stats: Stats,
        events: EventBus,
        config_path: PathBuf,
    ) -> Self {
        if cfg.config_revision == 0 {
            cfg.config_revision = 1;
        }
        cfg.normalize_speed_urls();
        let v1_events = V1EventBus::new();
        {
            let events = events.clone();
            let v1_bus = v1_events.clone();
            logs.set_emitter(move |line: LogLine| {
                events.publish(Event::Log(line.clone()));
                v1_bus.publish(V1Event::Log(line));
            });
        }

        Self {
            cfg: Arc::new(Mutex::new(cfg)),
            engine: Arc::new(Mutex::new(None)),
            bench_running: Arc::new(AtomicBool::new(false)),
            logs,
            stats,
            events,
            v1_events,
            client: crate::resolver::http_client(),
            config_path: Arc::new(config_path),
            persist_lock: Arc::new(Mutex::new(())),
            engine_op: Arc::new(Mutex::new(())),
            bench_state: Arc::new(StdMutex::new(None)),
            last_error: Arc::new(StdMutex::new(None)),
            data_generation: Arc::new(AtomicU64::new(1)),
            engine_gen: Arc::new(AtomicU64::new(0)),
            egress_cache: Arc::new(StdMutex::new(None)),
            fail_saves: Arc::new(AtomicUsize::new(0)),
            fail_engine_starts: Arc::new(AtomicUsize::new(0)),
            fail_bench_panic: Arc::new(AtomicBool::new(false)),
            update_cache: Arc::new(Mutex::new(None)),
        }
    }

    // ---------------- 内部小工具 ----------------

    fn lock_std<T>(m: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_benchmark_running(&self) -> bool {
        self.bench_running.load(Ordering::SeqCst)
    }

    fn check_benchmark_idle(&self) -> Result<(), CoreError> {
        if self.is_benchmark_running() {
            Err(CoreError::BenchmarkRunning(
                "测速正在进行中，请稍后再试".to_string(),
            ))
        } else {
            Ok(())
        }
    }

    fn next_revision(current: u64) -> Result<u64, CoreError> {
        current
            .checked_add(1)
            .ok_or_else(|| CoreError::internal("config_revision 已达上限"))
    }

    fn write_config_disk(&self, cfg: &Config) -> Result<(), CoreError> {
        if self.fail_saves.load(Ordering::SeqCst) > 0 {
            self.fail_saves.fetch_sub(1, Ordering::SeqCst);
            return Err(CoreError::save_failed("配置写入失败（测试注入）"));
        }
        cfg.save(self.config_path.as_path())
            .map_err(|e| CoreError::save_failed(format!("保存配置失败: {e}")))
    }

    fn sanitize_text(&self, text: &str) -> String {
        let mut out = text.to_string();
        if let Ok(cfg) = self.cfg.try_lock() {
            for secret in [cfg.t5_auth.as_str(), cfg.web.jwt_secret.as_str(), cfg.web.password_hash.as_str()] {
                if !secret.is_empty() {
                    out = out.replace(secret, "***");
                }
            }
        }
        out
    }

    fn set_last_error(&self, msg: Option<String>) {
        let sanitized = msg.map(|m| self.sanitize_text(&m));
        *Self::lock_std(&self.last_error) = sanitized;
    }

    pub fn last_error(&self) -> Option<String> {
        Self::lock_std(&self.last_error).clone()
    }

    pub fn config_path_buf(&self) -> PathBuf {
        self.config_path.as_ref().clone()
    }

    pub fn data_generation(&self) -> u64 {
        self.data_generation.load(Ordering::SeqCst)
    }

    /// 测试辅助：注入接下来 `count` 次持久化写盘失败。
    #[doc(hidden)]
    pub fn inject_save_failure(&self, count: usize) {
        self.fail_saves.store(count, Ordering::SeqCst);
    }

    /// 测试辅助：注入接下来 `count` 次引擎启动失败。
    #[doc(hidden)]
    pub fn inject_engine_start_failure(&self, count: usize) {
        self.fail_engine_starts.store(count, Ordering::SeqCst);
    }

    /// 测试辅助：注入下一次测速 worker panic。
    #[doc(hidden)]
    pub fn inject_bench_worker_panic(&self) {
        self.fail_bench_panic.store(true, Ordering::SeqCst);
    }

    fn update_bench_for<F: FnOnce(&mut BenchmarkRun)>(&self, run_id: &str, f: F) {
        let mut guard = Self::lock_std(&self.bench_state);
        if let Some(run) = guard.as_mut().filter(|r| r.run_id == run_id) {
            f(run);
        }
    }

    /// 仅当 `run_id` 匹配（确由本任务拥有终态化与互斥权）时才处理收尾：
    /// 1) 在锁内写好终态并克隆 `done_run`；
    /// 2) 在 `bench_running` 仍为 `true` 时同步把 `benchmark-done` 发布进 broadcast（新任务此时仍无法注册）；
    /// 3) 最后才释放 `bench_running`。保证广播序列中旧任务 `done` 一定早于新任务 `started`。
    fn finalize_bench(
        &self,
        run_id: &str,
        status: BenchmarkStatus,
        error: Option<String>,
    ) -> bool {
        let done = {
            let mut guard = Self::lock_std(&self.bench_state);
            guard.as_mut().and_then(|r| {
                if r.run_id == run_id {
                    r.status = status;
                    r.finished_at_ms = Some(logbuf::now_ms());
                    r.error = error;
                    Some(r.clone())
                } else {
                    None
                }
            })
        };
        match done {
            Some(run) => {
                let total = run.total;
                self.v1_events.publish(V1Event::BenchmarkDone(run));
                self.events.publish(Event::BenchDone(BenchDone { total }));
                self.bench_running.store(false, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    fn current_bench_snapshot(&self) -> Option<BenchmarkRun> {
        Self::lock_std(&self.bench_state).clone()
    }

    async fn sync_engine_nodes(&self, nodes: &[Node]) {
        let guard = self.engine.lock().await;
        if let Some(h) = guard.as_ref() {
            h.update_nodes(nodes.to_vec());
        }
    }

    fn maybe_panic_bench_worker(&self) {
        if self.fail_bench_panic.swap(false, Ordering::SeqCst) {
            panic!("injected benchmark worker panic");
        }
    }

    fn apply_log_settings(&self, cfg: &Config) -> std::io::Result<()> {
        let trimmed = cfg.log_file.trim();
        let target = if trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(trimmed))
        };
        self.logs.set_file(target)?;
        self.logs.set_min_level(&cfg.log_level);
        Ok(())
    }

    fn all_config_fields() -> Vec<String> {
        let mut v: Vec<String> = [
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
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        v.push("configured_node".to_string());
        v.push("speed_url".to_string());
        v.push("speed_urls".to_string());
        v
    }

    // ---------------- 状态 ----------------

    pub async fn status(&self) -> StatusPayload {
        let cfg = self.cfg.lock().await.clone();
        let engine = self.legacy_engine_status(&cfg).await;
        StatusPayload {
            engine,
            stats: self.stats.snapshot(),
            nodes: cfg.nodes.len(),
            resolve_domain: cfg.resolve_domain.clone(),
            config_path: self.config_path.display().to_string(),
            egress: self.egress(&cfg).await,
            version: crate::VERSION.to_string(),
        }
    }

    pub fn stats_snapshot(&self) -> StatsSnapshot {
        self.stats.snapshot()
    }

    pub fn list_interfaces(&self) -> Vec<InterfaceInfo> {
        crate::netinfo::list_interfaces()
    }

    pub async fn status_snapshot(&self) -> StatusSnapshot {
        let cfg = self.cfg.lock().await.clone();
        let (es, effective) = self.live_engine_parts(&cfg).await;
        StatusSnapshot {
            engine: es,
            configured_node: cfg.upstream_addr(),
            effective_node: effective,
            last_error: self.last_error(),
            revision: cfg.config_revision,
            active_benchmark_id: self.active_benchmark_id().await,
            stats: self.stats.snapshot(),
            egress: self.egress(&cfg).await,
            resolve_domain: cfg.resolve_domain.clone(),
            node_count: cfg.nodes.len(),
        }
    }

    pub async fn engine_snapshot(&self) -> (EngineStatus, Option<String>) {
        let cfg = self.cfg.lock().await.clone();
        let (es, _) = self.live_engine_parts(&cfg).await;
        (es, self.last_error())
    }

    fn stopped_chain_text(cfg: &Config) -> String {
        if cfg.chain_enabled && !cfg.chain_addr.trim().is_empty() {
            cfg.chain_addr.clone()
        } else {
            "直连".to_string()
        }
    }

    fn stopped_engine_status(&self, cfg: &Config) -> EngineStatus {
        EngineStatus {
            running: false,
            addr: cfg.listen_addr(),
            upstream: cfg.upstream_addr(),
            chain: Self::stopped_chain_text(cfg),
            tunnel_pool: 0,
        }
    }

    /// 实际运行状态（`upstream` 取 `EngineHandle::upstream()` 实时值）。
    async fn live_engine_parts(&self, cfg: &Config) -> (EngineStatus, Option<String>) {
        let guard = self.engine.lock().await;
        match guard.as_ref() {
            Some(h) => {
                let running = h.is_running();
                let es = h.status();
                let effective = if running {
                    let u = h.upstream();
                    if u.trim().is_empty() {
                        None
                    } else {
                        Some(u)
                    }
                } else {
                    None
                };
                (es, effective)
            }
            None => (self.stopped_engine_status(cfg), None),
        }
    }

    async fn legacy_engine_status(&self, cfg: &Config) -> EngineStatus {
        self.live_engine_parts(cfg).await.0
    }

    async fn effective_node(&self) -> Option<String> {
        let guard = self.engine.lock().await;
        match guard.as_ref() {
            Some(h) if h.is_running() => {
                let u = h.upstream();
                if u.trim().is_empty() {
                    None
                } else {
                    Some(u)
                }
            }
            _ => None,
        }
    }

    async fn egress(&self, cfg: &Config) -> EgressInfo {
        if cfg.chain_enabled && !cfg.chain_addr.trim().is_empty() {
            return EgressInfo::default();
        }
        let target_ip = crate::config::host_part(&cfg.upstream_addr());
        if target_ip.is_empty() {
            return EgressInfo::default();
        }

        if let Ok(guard) = self.egress_cache.lock() {
            if let Some((at, ip, info)) = guard.as_ref() {
                if ip == &target_ip && at.elapsed() < EGRESS_CACHE_TTL {
                    return info.clone();
                }
            }
        }

        let probe_ip = target_ip.clone();
        let info = tokio::task::spawn_blocking(move || crate::netinfo::probe(&probe_ip))
            .await
            .unwrap_or_default();

        if let Ok(mut guard) = self.egress_cache.lock() {
            *guard = Some((Instant::now(), target_ip, info.clone()));
        }
        info
    }

    pub async fn egress_info(&self) -> EgressInfo {
        let cfg = self.cfg.lock().await.clone();
        self.egress(&cfg).await
    }

    async fn publish_engine_status(&self) -> EngineStatus {
        let cfg = self.cfg.lock().await.clone();
        let (es, _) = self.live_engine_parts(&cfg).await;
        self.events.publish(Event::StatusChanged(es.clone()));
        self.v1_events.publish(V1Event::StatusChanged(es.clone()));
        es
    }

    // ---------------- 配置读写 ----------------

    pub async fn config(&self) -> Config {
        self.cfg.lock().await.clone()
    }

    pub async fn revision(&self) -> u64 {
        self.cfg.lock().await.config_revision
    }

    pub async fn config_revision(&self) -> u64 {
        self.revision().await
    }

    /// 应用 v1 字段变更：校验 `base_revision`、测速互斥、字段生效规则与失败回滚。
    pub async fn apply_config_changes(
        &self,
        base_revision: u64,
        patch: ConfigPatch,
    ) -> Result<Config, CoreError> {
        let _pg = self.persist_lock.lock().await;
        self.check_benchmark_idle()?;
        let current = self.cfg.lock().await.clone();
        if current.config_revision != base_revision {
            return Err(CoreError::ConfigConflict(format!(
                "配置版本冲突：期望 base_revision={base_revision}，当前为 {}",
                current.config_revision
            )));
        }
        let (mut candidate, changed_fields) = patch.apply_to(&current)?;
        candidate.web = current.web.clone();
        candidate.config_revision = Self::next_revision(current.config_revision)?;
        self.apply_candidate_locked(current, candidate, changed_fields).await
    }

    /// 以完整候选配置应用（仍保留当前 `[web]` 并递增 revision，走同一回滚流程）。
    pub async fn apply_config_candidate(
        &self,
        base_revision: u64,
        mut candidate: Config,
    ) -> Result<Config, CoreError> {
        let _pg = self.persist_lock.lock().await;
        self.check_benchmark_idle()?;
        let current = self.cfg.lock().await.clone();
        if current.config_revision != base_revision {
            return Err(CoreError::ConfigConflict(format!(
                "配置版本冲突：期望 base_revision={base_revision}，当前为 {}",
                current.config_revision
            )));
        }
        candidate.web = current.web.clone();
        // 节点与测速链接只经专用接口修改；普通配置候选保留这些字段避免静默落盘副作用。
        candidate.nodes = current.nodes.clone();
        candidate.upstream = current.upstream.clone();
        candidate.current_node = current.current_node.clone();
        candidate.speed_url = current.speed_url.clone();
        candidate.speed_urls = current.speed_urls.clone();
        candidate.config_revision = Self::next_revision(current.config_revision)?;
        candidate.validate_business()?;
        let changed_fields = diff_business_fields(&current, &candidate);
        self.apply_candidate_locked(current, candidate, changed_fields).await
    }

    /// 旧 RPC 兼容入口：完整 `Config` 应用（保留当前 `[web]`，走持久化锁与回滚流程）。
    pub async fn apply_config(&self, cfg: Config) -> Result<Config, String> {
        let rev = self.cfg.lock().await.config_revision;
        self.apply_config_candidate(rev, cfg)
            .await
            .map_err(String::from)
    }

    async fn apply_candidate_locked(
        &self,
        old_cfg: Config,
        candidate: Config,
        changed_fields: Vec<String>,
    ) -> Result<Config, CoreError> {
        // 持 engine_op 防止应用过程中与用户 start/stop 交错；锁顺序固定 persist_lock -> engine_op。
        let _op = self.engine_op.lock().await;
        let needs_restart = changed_fields
            .iter()
            .any(|f| RESTART_FIELDS.contains(&f.as_str()));
        let was_running = self.is_running().await;
        let old_log_level = self.logs.min_level();

        // 字段要求重启且引擎原在运行：先停旧引擎。
        let mut stopped_engine = false;
        if needs_restart && was_running {
            self.stop_engine_unlocked().await;
            stopped_engine = true;
        }

        // 原子保存候选配置。
        if let Err(save_err) = self.write_config_disk(&candidate) {
            if stopped_engine {
                let restart = self.start_engine_with_cfg(&old_cfg).await;
                if let Err(rb_err) = restart {
                    let msg = format!(
                        "保存配置失败（{save_err}），回滚重启旧引擎也失败：{rb_err}"
                    );
                    self.set_last_error(Some(msg.clone()));
                    self.logs.error(msg.clone());
                    self.publish_engine_status().await;
                    return Err(CoreError::RollbackFailed(msg));
                }
                self.publish_engine_status().await;
            }
            self.set_last_error(Some(format!("保存配置失败：{save_err}")));
            return Err(save_err);
        }

        // 保存成功后应用日志变更并启动候选引擎；失败则回滚磁盘、日志与引擎。
        let step_res: Result<(), CoreError> = async {
            self.apply_log_settings(&candidate)
                .map_err(|e| CoreError::apply_failed(format!("应用日志设置失败: {e}")))?;
            if needs_restart && was_running {
                self.start_engine_with_cfg(&candidate)
                    .await
                    .map_err(|e| CoreError::apply_failed(format!("使用新配置启动引擎失败: {e}")))?;
            }
            Ok(())
        }
        .await;

        if let Err(orig_err) = step_res {
            let mut rb_errors: Vec<String> = Vec::new();
            // 1) 恢复磁盘旧配置与旧版本
            if let Err(e) = old_cfg.save(self.config_path.as_path()) {
                rb_errors.push(format!("恢复配置文件失败: {e}"));
            }
            // 2) 恢复旧日志级别与文件
            let old_log_cfg = {
                let mut c = old_cfg.clone();
                c.log_level = crate::logbuf::level_name(old_log_level).to_ascii_lowercase();
                c
            };
            if let Err(e) = self.apply_log_settings(&old_log_cfg) {
                rb_errors.push(format!("恢复日志设置失败: {e}"));
            }
            // 3) 恢复旧引擎：仅当本流程曾停止过引擎时重启（未涉及重启的日志修改失败不扰动运行中引擎）
            if stopped_engine {
                self.stop_engine_unlocked().await;
                if was_running {
                    if let Err(e) = self.start_engine_with_cfg(&old_cfg).await {
                        rb_errors.push(format!("恢复旧引擎失败: {e}"));
                    }
                }
            }

            if !rb_errors.is_empty() {
                let msg = format!(
                    "配置应用失败（{orig_err}），且回滚失败：{}",
                    rb_errors.join("；")
                );
                self.set_last_error(Some(msg.clone()));
                self.logs.error(msg.clone());
                self.publish_engine_status().await;
                return Err(CoreError::RollbackFailed(msg));
            }

            self.set_last_error(Some(format!("配置应用失败，已回滚到原配置：{orig_err}")));
            self.logs.warn(format!("配置应用失败已回滚：{orig_err}"));
            self.publish_engine_status().await;
            return Err(orig_err);
        }

        // 全部成功后才提交内存配置并发布事件。
        *self.cfg.lock().await = candidate.clone();
        self.set_last_error(None);
        self.logs.info("配置已应用");

        self.events.publish(Event::ConfigChanged);
        self.v1_events.publish(V1Event::ConfigChanged {
            revision: candidate.config_revision,
            changed_fields,
        });
        if needs_restart || stopped_engine {
            self.publish_engine_status().await;
        }
        Ok(candidate)
    }

    /// 认证写 `[web]`：共用同一持久化文件锁、不递增 revision、不发业务配置事件、允许测速期间执行。
    pub async fn persist_web_auth(
        &self,
        password_hash: &str,
        jwt_secret: &str,
        must_change_password: bool,
    ) -> Result<(), CoreError> {
        let _pg = self.persist_lock.lock().await;
        let mut candidate = self.cfg.lock().await.clone();
        candidate.web.password_hash = password_hash.to_string();
        candidate.web.jwt_secret = jwt_secret.to_string();
        candidate.web.must_change_password = must_change_password;
        self.write_config_disk(&candidate)?;
        *self.cfg.lock().await = candidate;
        Ok(())
    }

    /// 修改密码并轮换 JWT 密钥的便捷封装：未提供新密钥时自动生成，返回最终密钥。
    pub async fn update_web_password_and_secret(
        &self,
        password_hash: &str,
        new_jwt_secret: Option<String>,
        must_change_password: bool,
    ) -> Result<String, CoreError> {
        let secret = new_jwt_secret
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(generate_secret_hex);
        self.persist_web_auth(password_hash, &secret, must_change_password)
            .await?;
        Ok(secret)
    }

    // ---------------- 重置 ----------------

    /// v1 重置语义：构造完整终态候选（默认业务字段 + 原 `[web]` + 新 revision），
    /// 只原子写一次；写成功前完全不改运行状态。
    pub async fn reset_v1(&self) -> Result<Config, CoreError> {
        let _pg = self.persist_lock.lock().await;
        self.check_benchmark_idle()?;

        let current = self.cfg.lock().await.clone();
        let mut candidate = Config::default();
        candidate.web = current.web.clone();
        candidate.config_revision = Self::next_revision(current.config_revision)?;
        candidate.validate_business()?;

        // 唯一一次原子写盘：失败直接返回，引擎/内存/节点/日志完全不变。
        self.write_config_disk(&candidate)?;

        // 以下均为本地内存/引擎操作，提交同一个候选对象。
        *self.cfg.lock().await = candidate.clone();
        self.data_generation.fetch_add(1, Ordering::SeqCst);
        self.set_last_error(None);
        if let Ok(mut cache) = self.egress_cache.lock() {
            *cache = None;
        }
        {
            let _op = self.engine_op.lock().await;
            self.stop_engine_unlocked().await;
        }
        self.logs.clear();

        let cfg_now = self.cfg.lock().await.clone();
        let (es, _) = self.live_engine_parts(&cfg_now).await;
        let rev = candidate.config_revision;

        self.events.publish(Event::ConfigChanged);
        self.events.publish(Event::NodesChanged(candidate.nodes.clone()));
        self.events.publish(Event::StatusChanged(es.clone()));

        self.v1_events.publish(V1Event::ConfigChanged {
            revision: rev,
            changed_fields: Self::all_config_fields(),
        });
        self.v1_events.publish(V1Event::NodesChanged {
            items: candidate.nodes.clone(),
            revision: rev,
        });
        self.v1_events.publish(V1Event::StatusChanged(es));

        Ok(candidate)
    }

    /// 旧 RPC 入口：尽力重置，错误写日志（保持旧签名 `()`）。
    pub async fn reset_data(&self) {
        if let Err(e) = self.reset_v1().await {
            self.logs.error(format!("重置配置与测速结果失败：{e}"));
        }
    }

    // ---------------- 引擎 ----------------

    pub async fn is_running(&self) -> bool {
        let guard = self.engine.lock().await;
        guard.as_ref().map(|h| h.is_running()).unwrap_or(false)
    }

    pub async fn start_engine(&self) -> Result<(), String> {
        let _op = self.engine_op.lock().await;
        self.start_engine_locked().await
    }

    async fn start_engine_locked(&self) -> Result<(), String> {
        let stale = {
            let mut guard = self.engine.lock().await;
            if let Some(h) = guard.as_ref() {
                if h.is_running() {
                    return Ok(());
                }
            }
            guard.take()
        };
        // 先释放 engine 锁再等待旧句柄停止，避免 shutdown 期间阻塞所有状态查询。
        if let Some(stale) = stale {
            stale.shutdown().await;
        }
        let cfg = self.cfg.lock().await.clone();
        self.start_engine_with_cfg(&cfg)
            .await
            .map_err(|e| {
                self.set_last_error(Some(format!("引擎启动失败: {e}")));
                e
            })
    }

    async fn start_engine_with_cfg(&self, cfg: &Config) -> Result<(), String> {
        if self.fail_engine_starts.load(Ordering::SeqCst) > 0 {
            self.fail_engine_starts.fetch_sub(1, Ordering::SeqCst);
            return Err("引擎启动失败（测试注入）".to_string());
        }
        let handle = crate::engine::start(cfg.clone(), self.logs.clone(), self.stats.clone())
            .await
            .map_err(|e| e.to_string())?;

        let gen = self.engine_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let mut rx = handle.subscribe_upstream();
        let closed = handle.closed_signal();
        // 先把新 handle 放入槽位再启动 watcher，避免 watcher 读到空槽位或旧句柄而吞事件。
        *self.engine.lock().await = Some(handle);

        let engine_weak: Weak<Mutex<Option<EngineHandle>>> = Arc::downgrade(&self.engine);
        let engine_gen = Arc::clone(&self.engine_gen);
        let events = self.events.clone();
        let v1_events = self.v1_events.clone();

        // 引擎自动故障切换通知：同时 select 关闭信号与代际检查，句柄停止/替换时立即退出。
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = closed.notified() => break,
                    res = rx.recv() => match res {
                        Ok(_) => {
                            if engine_gen.load(Ordering::SeqCst) != gen {
                                break;
                            }
                            let Some(eng) = engine_weak.upgrade() else {
                                break;
                            };
                            let es = {
                                let guard = eng.lock().await;
                                guard.as_ref().map(|h| h.status())
                            };
                            drop(eng);
                            if let Some(es) = es {
                                events.publish(Event::StatusChanged(es.clone()));
                                v1_events.publish(V1Event::StatusChanged(es));
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            if engine_gen.load(Ordering::SeqCst) != gen {
                                break;
                            }
                            continue;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    },
                }
            }
        });

        self.set_last_error(None);
        Ok(())
    }

    pub async fn stop_engine(&self) {
        let _op = self.engine_op.lock().await;
        self.stop_engine_unlocked().await;
    }

    async fn stop_engine_unlocked(&self) {
        self.engine_gen.fetch_add(1, Ordering::SeqCst);
        let handle = { self.engine.lock().await.take() };
        if let Some(h) = handle {
            h.shutdown().await;
        }
    }

    pub async fn start(&self) -> Result<EngineStatus, CoreError> {
        self.start_engine()
            .await
            .map_err(CoreError::apply_failed)?;
        Ok(self.publish_engine_status().await)
    }

    pub async fn stop(&self) {
        self.stop_engine().await;
        self.publish_engine_status().await;
    }

    // ---------------- 日志 ----------------

    pub fn logs_snapshot(&self) -> Vec<LogLine> {
        self.logs.snapshot()
    }

    /// 带过滤的日志快照：按时间从旧到新返回最后 `limit` 条。
    pub fn logs_filtered(&self, query: &LogQuery) -> Vec<LogLine> {
        let limit = query.limit.unwrap_or(200).clamp(1, 2000);
        let level = query.level.as_deref().map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());
        let mut matched: Vec<LogLine> = self
            .logs
            .snapshot()
            .into_iter()
            .filter(|line| {
                let level_ok = level
                    .as_deref()
                    .map(|want| line.level.to_ascii_uppercase() == want)
                    .unwrap_or(true);
                let q_ok = query.q.as_deref().map(|needle| line.msg.contains(needle)).unwrap_or(true);
                level_ok && q_ok
            })
            .collect();
        if matched.len() > limit {
            matched.drain(..matched.len() - limit);
        }
        matched
    }

    pub fn clear_logs(&self) {
        self.logs.clear();
    }

    // ---------------- 节点与解析 ----------------

    pub async fn nodes_snapshot(&self) -> NodeListSnapshot {
        let cfg = self.cfg.lock().await.clone();
        let effective = self.effective_node().await;
        NodeListSnapshot {
            items: cfg.nodes.clone(),
            configured_node: cfg.upstream_addr(),
            effective_node: effective,
            revision: cfg.config_revision,
        }
    }

    /// v1 解析入口：网络解析在锁外执行，落盘前在持久化锁内复核代际和测速状态。
    pub async fn resolve_nodes_v1(
        &self,
        domain: Option<String>,
    ) -> Result<ResolveOutcome, CoreError> {
        let domain = {
            let cfg = self.cfg.lock().await;
            domain
                .unwrap_or_else(|| cfg.resolve_domain.clone())
                .trim()
                .to_string()
        };
        if domain.is_empty() {
            return Err(CoreError::validation("域名不能为空"));
        }
        self.check_benchmark_idle()?;
        let generation = self.data_generation.load(Ordering::SeqCst);

        self.logs
            .info(format!("解析 {domain} …（多源 DoH + 多地域 ECS）"));
        let report = crate::resolver::resolve_domain(&self.client, &domain).await;
        if report.ips.is_empty() && report.succeeded_sources == 0 {
            self.logs.warn(format!("解析 {domain} 失败：所有来源均不可用"));
            return Err(CoreError::upstream(format!(
                "解析 {domain} 失败，所有解析来源均不可用"
            )));
        }

        let outcome = self
            .apply_resolved_ips(&domain, &report.ips, generation)
            .await?;
        if report.ips.is_empty() {
            self.logs
                .warn(format!("解析 {domain} 未获得任何可用记录，保持原节点库不变"));
        } else if outcome.resolved_count > 0 {
            self.logs.info(format!(
                "解析 {domain} → 本次 {} 个记录，节点库 {} 个（来源 {}）",
                outcome.resolved_count,
                outcome.nodes.items.len(),
                report.summary()
            ));
        }
        Ok(outcome)
    }

    /// 解析结果的合并与落盘（与网络解析分离，便于确定性地保证零记录与代际规则）。
    pub async fn apply_resolved_ips(
        &self,
        domain: &str,
        ips: &[String],
        generation: u64,
    ) -> Result<ResolveOutcome, CoreError> {
        let _pg = self.persist_lock.lock().await;

        // 旧代际任务：直接丢弃，不回写磁盘、不清空新数据。
        if self.data_generation.load(Ordering::SeqCst) != generation {
            self.logs.warn(format!(
                "丢弃旧代际（{generation}）解析结果：{domain}，避免回写到已重置的配置"
            ));
            let cfg = self.cfg.lock().await.clone();
            let effective = self.effective_node().await;
            return Ok(ResolveOutcome {
                domain: domain.to_string(),
                resolved_items: Vec::new(),
                resolved_count: 0,
                nodes: NodeListSnapshot {
                    items: cfg.nodes.clone(),
                    configured_node: cfg.upstream_addr(),
                    effective_node: effective,
                    revision: cfg.config_revision,
                },
            });
        }

        self.check_benchmark_idle()?;

        let clean_ips: Vec<String> = {
            let mut seen = std::collections::HashSet::new();
            ips.iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && seen.insert(s.clone()))
                .collect()
        };

        let current = self.cfg.lock().await.clone();

        // 零记录：不合并、不保存、不清库、不递增 revision。
        if clean_ips.is_empty() {
            let effective = self.effective_node().await;
            return Ok(ResolveOutcome {
                domain: domain.to_string(),
                resolved_items: Vec::new(),
                resolved_count: 0,
                nodes: NodeListSnapshot {
                    items: current.nodes.clone(),
                    configured_node: current.upstream_addr(),
                    effective_node: effective,
                    revision: current.config_revision,
                },
            });
        }

        let resolved_items: Vec<Node> = clean_ips
            .iter()
            .map(|ip| {
                current
                    .nodes
                    .iter()
                    .find(|n| &n.ip == ip)
                    .cloned()
                    .unwrap_or_else(|| Node::new(ip.clone()))
            })
            .collect();

        let mut candidate = current.clone();
        candidate.resolve_domain = domain.trim().to_string();
        candidate.merge_node_ips(&clean_ips);

        // 解析结果没有实质变化时不写盘、不递增 revision、也不广播事件。
        let mut before_nodes = current.nodes.clone();
        before_nodes.sort_by(|a, b| (&a.ip, a.port).cmp(&(&b.ip, b.port)));
        let mut after_nodes = candidate.nodes.clone();
        after_nodes.sort_by(|a, b| (&a.ip, a.port).cmp(&(&b.ip, b.port)));
        if current.resolve_domain == candidate.resolve_domain && before_nodes == after_nodes {
            let effective = self.effective_node().await;
            let configured_node = candidate.upstream_addr();
            let revision = candidate.config_revision;
            let items = candidate.nodes.clone();
            return Ok(ResolveOutcome {
                domain: candidate.resolve_domain,
                resolved_count: 0,
                resolved_items,
                nodes: NodeListSnapshot {
                    items,
                    configured_node,
                    effective_node: effective,
                    revision,
                },
            });
        }

        candidate.config_revision = Self::next_revision(candidate.config_revision)?;

        self.write_config_disk(&candidate)?;
        *self.cfg.lock().await = candidate.clone();
        self.sync_engine_nodes(&candidate.nodes).await;

        self.events.publish(Event::NodesChanged(candidate.nodes.clone()));
        self.v1_events.publish(V1Event::NodesChanged {
            items: candidate.nodes.clone(),
            revision: candidate.config_revision,
        });

        let effective = self.effective_node().await;
        Ok(ResolveOutcome {
            domain: candidate.resolve_domain.clone(),
            resolved_count: resolved_items.len(),
            resolved_items,
            nodes: NodeListSnapshot {
                items: candidate.nodes.clone(),
                configured_node: candidate.upstream_addr(),
                effective_node: effective,
                revision: candidate.config_revision,
            },
        })
    }

    /// 旧 RPC 解析入口。
    pub async fn resolve_nodes(&self, domain: Option<String>) -> Result<Vec<Node>, String> {
        self.resolve_nodes_v1(domain)
            .await
            .map(|o| o.nodes.items)
            .map_err(String::from)
    }

    /// v1 手动选节点：要求节点存在于节点库、不在测速中；持久化后热切换运行中引擎。
    pub async fn select_node(
        &self,
        ip: &str,
        port: u16,
    ) -> Result<NodeSelectionSnapshot, CoreError> {
        let clean_ip = strip_host_brackets(ip);
        if clean_ip.is_empty() {
            return Err(CoreError::validation("ip 不能为空"));
        }
        if port == 0 {
            return Err(CoreError::validation("port 必须在 1-65535 之间"));
        }
        // 固定锁顺序 persist_lock -> engine_op（与 apply_candidate_locked 一致；公共 start/stop 只持
        // engine_op 且不反向获取 persist_lock）。内部 apply_node_selection_inner 不重入这两个锁。
        let _pg = self.persist_lock.lock().await;
        self.check_benchmark_idle()?;
        let _op = self.engine_op.lock().await;
        {
            let cfg = self.cfg.lock().await;
            if !cfg.nodes.iter().any(|n| n.ip.trim_matches(|c| c == '[' || c == ']') == clean_ip && n.port == port) {
                return Err(CoreError::NotFound(format!(
                    "节点 {} 不在节点库中",
                    format_host_port(&clean_ip, port)
                )));
            }
        }
        self.apply_node_selection_inner(&clean_ip, port).await
    }

    /// 共享节点持久化内部函数：**不检查测速状态、不获取持久化锁、不获取 engine_op、不获取测速锁**。
    /// 调用方必须已按 `persist_lock -> engine_op` 顺序持有这两个锁（手动入口先自检测速互斥）。
    async fn apply_node_selection_inner(
        &self,
        ip: &str,
        port: u16,
    ) -> Result<NodeSelectionSnapshot, CoreError> {
        let clean_ip = strip_host_brackets(ip);
        let addr = format_host_port(&clean_ip, port);
        let mut candidate = self.cfg.lock().await.clone();
        candidate.current_node = addr.clone();
        candidate.upstream = addr.clone();
        candidate.config_revision = Self::next_revision(candidate.config_revision)?;

        self.write_config_disk(&candidate)?;
        *self.cfg.lock().await = candidate.clone();

        let switched = {
            let guard = self.engine.lock().await;
            match guard.as_ref() {
                Some(h) if h.is_running() => {
                    h.set_upstream_silent(&addr);
                    true
                }
                _ => false,
            }
        };

        if switched {
            self.logs.info(format!("当前节点已热切换为 {addr}"));
        } else {
            self.logs.info(format!("当前节点已设置为 {addr}（未运行）"));
        }

        let cfg_now = self.cfg.lock().await.clone();
        let (es, effective) = self.live_engine_parts(&cfg_now).await;
        let revision = candidate.config_revision;

        self.events.publish(Event::ConfigChanged);
        self.events.publish(Event::StatusChanged(es.clone()));
        self.v1_events.publish(V1Event::ConfigChanged {
            revision,
            changed_fields: vec!["configured_node".to_string()],
        });
        self.v1_events.publish(V1Event::StatusChanged(es));

        Ok(NodeSelectionSnapshot {
            configured_node: candidate.upstream_addr(),
            effective_node: effective,
            revision,
        })
    }

    pub async fn set_current_node(&self, ip: &str, port: u16) -> Result<(), String> {
        self.select_node(ip, port).await.map(|_| ()).map_err(String::from)
    }

    // ---------------- 测速任务 ----------------

    pub async fn active_benchmark_id(&self) -> Option<String> {
        Self::lock_std(&self.bench_state)
            .as_ref()
            .filter(|r| r.status == BenchmarkStatus::Running)
            .map(|r| r.run_id.clone())
    }

    pub async fn latest_benchmark_run(&self) -> Option<BenchmarkRun> {
        self.current_bench_snapshot()
    }

    pub async fn benchmark_run(&self, run_id: &str) -> Option<BenchmarkRun> {
        Self::lock_std(&self.bench_state)
            .as_ref()
            .filter(|r| r.run_id == run_id)
            .cloned()
    }

    pub async fn get_benchmark_run(&self, run_id: &str) -> Option<BenchmarkRun> {
        self.benchmark_run(run_id).await
    }

    /// 创建并立即执行同步单节点测速：节点不可达返回 `Ok(BenchResult)`（`error`/`status` 字段表达失败），
    /// 请求校验、互斥冲突或持久化失败返回 `Err(CoreError)`。
    pub async fn benchmark_one_v1(
        &self,
        ip: &str,
        port: u16,
    ) -> Result<BenchResult, CoreError> {
        let ip = strip_host_brackets(ip);
        if ip.is_empty() {
            return Err(CoreError::validation("ip 不能为空"));
        }
        if port == 0 {
            return Err(CoreError::validation("port 必须在 1-65535 之间"));
        }

        let run_id = new_uuid_v4();
        let generation;
        let run;
        {
            let _pg = self.persist_lock.lock().await;
            self.check_benchmark_idle()?;
            let cfg = self.cfg.lock().await.clone();
            if !cfg.nodes.iter().any(|n| n.ip.trim_matches(|c| c == '[' || c == ']') == ip && n.port == port) {
                return Err(CoreError::NotFound(format!(
                    "节点 {} 不在节点库中",
                    format_host_port(&ip, port)
                )));
            }

            run = BenchmarkRun {
                run_id: run_id.clone(),
                kind: BenchmarkKind::Single,
                status: BenchmarkStatus::Running,
                total: 1,
                completed: 0,
                succeeded: 0,
                failed: 0,
                current_ip: Some(ip.clone()),
                current_port: Some(port),
                only_missing: None,
                auto_pick: false,
                result: None,
                started_at_ms: logbuf::now_ms(),
                finished_at_ms: None,
                error: None,
            };
            *Self::lock_std(&self.bench_state) = Some(run.clone());
            self.bench_running.store(true, Ordering::SeqCst);
            generation = self.data_generation.load(Ordering::SeqCst);
        }

        self.v1_events.publish(V1Event::BenchmarkStarted(run.clone()));
        self.events.publish(Event::BenchStarted(BenchStarted {
            index: 1,
            total: 1,
            ip: ip.clone(),
        }));

        // 外层监督任务独立于 HTTP future：客户端断连不会取消测速；内层 worker 无论正常、
        // Err 还是 panic（JoinError），都由监督器统一写终态、释放互斥并发布 benchmark-done。
        let (tx, rx) = tokio::sync::oneshot::channel();
        let this = self.clone();
        let rid = run_id.clone();
        tokio::spawn(async move {
            this.supervise_single(rid, ip, port, generation, tx).await;
        });

        match rx.await {
            Ok(res) => res,
            Err(_) => {
                // 监督任务自身异常退出兜底：仅当本 run 仍持有终态权时置 Failed、发 done 并释放互斥。
                let msg = "单节点测速监督任务异常终止".to_string();
                self.finalize_bench(&run_id, BenchmarkStatus::Failed, Some(msg.clone()));
                Err(CoreError::internal(msg))
            }
        }
    }

    async fn supervise_single(
        &self,
        run_id: String,
        ip: String,
        port: u16,
        generation: u64,
        tx: tokio::sync::oneshot::Sender<Result<BenchResult, CoreError>>,
    ) {
        let worker = {
            let this = self.clone();
            let wid = run_id.clone();
            tokio::spawn(async move {
                this.run_single_worker(&wid, &ip, port, generation).await
            })
        };

        match worker.await {
            Ok(Ok(res)) => {
                self.finalize_bench(&run_id, BenchmarkStatus::Completed, None);
                let _ = tx.send(Ok(res));
            }
            Ok(Err(err)) => {
                let msg = self.sanitize_text(err.message());
                self.logs.error(format!("单节点测速失败：{msg}"));
                self.finalize_bench(&run_id, BenchmarkStatus::Failed, Some(msg));
                let _ = tx.send(Err(err));
            }
            Err(join_err) => {
                let msg = self.sanitize_text(&format!("单节点测速任务内部异常终止：{join_err}"));
                self.logs.error(msg.clone());
                self.finalize_bench(&run_id, BenchmarkStatus::Failed, Some(msg.clone()));
                let _ = tx.send(Err(CoreError::internal(msg)));
            }
        }
    }

    /// 实际单节点测速 worker：只负责测速、按 run_id 更新计数与成功事件；
    /// 终态/互斥释放/benchmark-done 全部由外层监督器负责，绝不提前释放互斥。
    async fn run_single_worker(
        &self,
        run_id: &str,
        ip: &str,
        port: u16,
        generation: u64,
    ) -> Result<BenchResult, CoreError> {
        self.maybe_panic_bench_worker();
        self.v1_events.publish(V1Event::BenchmarkNodeStarted {
            run_id: run_id.to_string(),
            index: 1,
            total: 1,
            ip: ip.to_string(),
            port,
        });

        let addr = format_host_port(ip, port);
        let cfg_snap = self.cfg.lock().await.clone();
        let res = crate::bench::benchmark(&cfg_snap, &addr, &self.client).await;
        self.log_bench_result(&addr, &res);

        let (node, revision) = self
            .store_node_result_guarded(ip, port, &res, generation)
            .await?;

        self.update_bench_for(run_id, |r| {
            r.completed = 1;
            if res.is_success() {
                r.succeeded = 1;
                r.failed = 0;
            } else {
                r.succeeded = 0;
                r.failed = 1;
            }
            r.result = Some(res.clone());
        });

        self.v1_events.publish(V1Event::NodeUpdated { node, revision });
        self.v1_events.publish(V1Event::BenchmarkProgress {
            run_id: run_id.to_string(),
            index: 1,
            total: 1,
            ip: ip.to_string(),
            port,
            result: res.clone(),
            revision,
        });
        self.events.publish(Event::BenchProgress(BenchProgress {
            index: 1,
            total: 1,
            ip: ip.to_string(),
            result: res.clone(),
        }));
        self.events.publish(Event::NodeUpdated(res.clone()));
        Ok(res)
    }

    /// 旧 RPC 单节点测速包装。
    pub async fn benchmark_one(&self, ip: &str, port: u16) -> BenchResult {
        match self.benchmark_one_v1(ip, port).await {
            Ok(res) => res,
            Err(e) => BenchResult {
                url: self.effective_speed_url().await,
                error: Some(e.to_string()),
                ..Default::default()
            },
        }
    }

    async fn effective_speed_url(&self) -> String {
        self.cfg.lock().await.effective_speed_url().to_string()
    }

    /// 创建批量测速任务并立即返回任务快照（后台执行）。
    pub async fn start_batch_benchmark(
        &self,
        only_missing: bool,
        auto_pick: bool,
    ) -> Result<BenchmarkRun, CoreError> {
        let run;
        {
            let _pg = self.persist_lock.lock().await;
            self.check_benchmark_idle()?;
            let cfg = self.cfg.lock().await.clone();
            let pending_count = if only_missing {
                cfg.nodes.iter().filter(|n| n.speed_mbps.is_none()).count()
            } else {
                cfg.nodes.len()
            };
            if pending_count == 0 {
                return Err(CoreError::NoNodesToBenchmark(
                    "没有可测速的节点".to_string(),
                ));
            }

            run = BenchmarkRun {
                run_id: new_uuid_v4(),
                kind: BenchmarkKind::Batch,
                status: BenchmarkStatus::Running,
                total: pending_count,
                completed: 0,
                succeeded: 0,
                failed: 0,
                current_ip: None,
                current_port: None,
                only_missing: Some(only_missing),
                auto_pick,
                result: None,
                started_at_ms: logbuf::now_ms(),
                finished_at_ms: None,
                error: None,
            };
            *Self::lock_std(&self.bench_state) = Some(run.clone());
            self.bench_running.store(true, Ordering::SeqCst);
        }

        self.v1_events.publish(V1Event::BenchmarkStarted(run.clone()));

        let this = self.clone();
        let run_id = run.run_id.clone();
        tokio::spawn(async move {
            this.supervise_batch(run_id, only_missing, auto_pick).await;
        });

        Ok(run)
    }

    /// 旧 RPC 批量测速入口：立即返回待测节点总数。
    pub async fn benchmark_all(
        &self,
        only_missing: bool,
        auto_pick: bool,
    ) -> Result<usize, String> {
        self.start_batch_benchmark(only_missing, auto_pick)
            .await
            .map(|r| r.total)
            .map_err(String::from)
    }

    async fn supervise_batch(&self, run_id: String, only_missing: bool, auto_pick: bool) {
        let worker = {
            let this = self.clone();
            let wid = run_id.clone();
            tokio::spawn(async move { this.run_batch_worker(&wid, only_missing, auto_pick).await })
        };

        match worker.await {
            Ok(Ok(())) => {
                self.finalize_bench(&run_id, BenchmarkStatus::Completed, None);
                self.logs.info("全部测速完成");
            }
            Ok(Err(e)) => {
                let msg = self.sanitize_text(e.message());
                self.finalize_bench(&run_id, BenchmarkStatus::Failed, Some(msg.clone()));
                self.logs.warn(format!("批量测速任务终止：{msg}"));
            }
            Err(join_err) => {
                let msg = self.sanitize_text(&format!("批量测速任务内部异常终止：{join_err}"));
                self.finalize_bench(&run_id, BenchmarkStatus::Failed, Some(msg.clone()));
                self.logs.error(msg);
            }
        }
    }

    async fn run_batch_worker(
        &self,
        run_id: &str,
        only_missing: bool,
        auto_pick: bool,
    ) -> Result<(), CoreError> {
        self.maybe_panic_bench_worker();
        let generation = self.data_generation.load(Ordering::SeqCst);

        let all_nodes = self.cfg.lock().await.nodes.clone();
        let pending: Vec<Node> = if only_missing {
            all_nodes.into_iter().filter(|n| n.speed_mbps.is_none()).collect()
        } else {
            all_nodes
        };
        let total = pending.len();
        self.update_bench_for(run_id, |r| r.total = total);

        for (i, node) in pending.iter().enumerate() {
            self.update_bench_for(run_id, |r| {
                r.current_ip = Some(node.ip.clone());
                r.current_port = Some(node.port);
            });
            self.v1_events.publish(V1Event::BenchmarkNodeStarted {
                run_id: run_id.to_string(),
                index: i + 1,
                total,
                ip: node.ip.clone(),
                port: node.port,
            });
            self.events.publish(Event::BenchStarted(BenchStarted {
                index: i + 1,
                total,
                ip: node.ip.clone(),
            }));

            let cfg = self.cfg.lock().await.clone();
            let addr = node.addr();
            let res = crate::bench::benchmark(&cfg, &addr, &self.client).await;
            self.log_bench_result(&addr, &res);

            // 原子写盘成功后才更新内存节点、计数与发成功事件；失败立即停止后续节点。
            let (updated_node, revision) = self
                .store_node_result_guarded(&node.ip, node.port, &res, generation)
                .await?;

            self.update_bench_for(run_id, |r| {
                r.completed += 1;
                if res.is_success() {
                    r.succeeded += 1;
                } else {
                    r.failed += 1;
                }
            });

            self.v1_events.publish(V1Event::NodeUpdated {
                node: updated_node,
                revision,
            });
            self.v1_events.publish(V1Event::BenchmarkProgress {
                run_id: run_id.to_string(),
                index: i + 1,
                total,
                ip: node.ip.clone(),
                port: node.port,
                result: res.clone(),
                revision,
            });
            self.events.publish(Event::BenchProgress(BenchProgress {
                index: i + 1,
                total,
                ip: node.ip.clone(),
                result: res,
            }));
        }

        if auto_pick {
            let best = {
                let cfg = self.cfg.lock().await;
                crate::config::pick_best(&cfg.nodes, None)
            };
            match best {
                Some(addr) => {
                    let trimmed = addr.trim();
                    let (h, p) = trimmed.rsplit_once(':').ok_or_else(|| {
                        CoreError::internal(format!("最优节点地址非法：{addr}"))
                    })?;
                    let port: u16 = p
                        .parse()
                        .map_err(|_| CoreError::internal(format!("最优节点端口非法：{addr}")))?;
                    let ip = strip_host_brackets(h);
                    // 仍处于测速互斥中（bench_running=true）：按固定顺序 persist_lock -> engine_op
                    // 取锁并调用无 benchmark 自检、不重入测速锁/engine_op/persist_lock 的共享函数；
                    // 绝不持有 engine_op 反向获取 persist_lock。
                    let _pg = self.persist_lock.lock().await;
                    let _op = self.engine_op.lock().await;
                    self.apply_node_selection_inner(&ip, port).await?;
                }
                None => {
                    self.logs.warn("没有已测速的可用节点，跳过自动选优");
                }
            }
        }

        Ok(())
    }

    fn log_bench_result(&self, addr: &str, res: &BenchResult) {
        match (res.speed_mbps, res.latency_ms) {
            (Some(speed), Some(lat)) => self.logs.info(format!(
                "{addr} → {speed:.2} Mbps, {lat} ms（下载 {:.2} MB / {:.1} 秒）",
                res.bytes as f64 / 1_048_576.0,
                res.seconds.unwrap_or(0.0)
            )),
            _ => self.logs.warn(format!(
                "{addr} → 失败：{}",
                res.error.clone().unwrap_or_else(|| "无数据".into())
            )),
        }
    }

    /// 单节点结果写入运行时节点状态：持久化锁内按“非空合并”更新内存节点，不改主配置、
    /// 不递增 `config_revision`、不写盘；返回 `(更新后的 Node, 当前 revision)`。
    async fn store_node_result_guarded(
        &self,
        ip: &str,
        port: u16,
        res: &BenchResult,
        generation: u64,
    ) -> Result<(Node, u64), CoreError> {
        let _pg = self.persist_lock.lock().await;
        if self.data_generation.load(Ordering::SeqCst) != generation {
            return Err(CoreError::internal("配置代际已变更，丢弃旧代际测速结果"));
        }

        let mut candidate = self.cfg.lock().await.clone();
        let clean_ip = strip_host_brackets(ip);
        let mut updated = None;
        if let Some(n) = candidate.nodes.iter_mut().find(|n| n.ip.trim_matches(|c| c == '[' || c == ']') == clean_ip && n.port == port) {
            n.latency_ms = res.latency_ms;
            n.speed_mbps = res.speed_mbps;

            // 辅助地理字段按“非空合并”处理：本轮查询为空时保留上次的非空结果。
            if !res.region.trim().is_empty() {
                n.region = res.region.clone();
            }
            if !res.entry_isp.trim().is_empty() {
                n.entry_isp = res.entry_isp.clone();
            }

            if !res.exit_ip.trim().is_empty() {
                let exit_ip_changed = n.exit_ip != res.exit_ip;
                n.exit_ip = res.exit_ip.clone();
                if exit_ip_changed {
                    // 新出口 IP 未查到归属信息时清空同组旧值，避免新 IP + 旧归属地错配。
                    n.exit_region = res.exit_region.clone();
                    n.exit_isp = res.exit_isp.clone();
                    n.exit_asn = res.exit_asn.clone();
                } else {
                    if !res.exit_region.trim().is_empty() {
                        n.exit_region = res.exit_region.clone();
                    }
                    if !res.exit_isp.trim().is_empty() {
                        n.exit_isp = res.exit_isp.clone();
                    }
                    if !res.exit_asn.trim().is_empty() {
                        n.exit_asn = res.exit_asn.clone();
                    }
                }
            }
            n.measured_at = Some(logbuf::now_secs());
            updated = Some(n.clone());
        }
        let Some(node) = updated else {
            return Err(CoreError::NotFound(format!("节点 {ip}:{port} 已不在节点库中")));
        };

        *self.cfg.lock().await = candidate.clone();
        drop(_pg);
        self.sync_engine_nodes(&candidate.nodes).await;
        Ok((node, candidate.config_revision))
    }

    // ---------------- 测速链接 ----------------

    fn validate_speed_url_input(raw: &str) -> Result<String, CoreError> {
        crate::bench::validate_speed_url_format(raw).map_err(CoreError::InvalidSpeedUrl)?;
        Ok(raw.trim().to_string())
    }

    pub async fn speed_snapshot(&self) -> SpeedSnapshot {
        let cfg = self.cfg.lock().await;
        Self::speed_snapshot_from(&cfg)
    }

    fn speed_snapshot_from(cfg: &Config) -> SpeedSnapshot {
        let mut c = cfg.clone();
        c.normalize_speed_urls();
        SpeedSnapshot {
            current: c.speed_url,
            items: c.speed_urls,
            revision: c.config_revision,
        }
    }

    pub async fn set_speed_url_v1(&self, url: &str) -> Result<Config, CoreError> {
        let url = Self::validate_speed_url_input(url)?;
        let candidate;
        {
            let _pg = self.persist_lock.lock().await;
            self.check_benchmark_idle()?;
            let mut c = self.cfg.lock().await.clone();
            c.normalize_speed_urls();
            if !c.speed_urls.iter().any(|u| u == &url) {
                c.speed_urls.push(url.clone());
            }
            c.speed_url = url.clone();
            c.config_revision = Self::next_revision(c.config_revision)?;
            self.write_config_disk(&c)?;
            *self.cfg.lock().await = c.clone();
            candidate = c;
        }

        self.logs.info(format!("测速链接已设为 {url}"));
        self.events.publish(Event::ConfigChanged);
        self.v1_events.publish(V1Event::ConfigChanged {
            revision: candidate.config_revision,
            changed_fields: vec!["speed_url".to_string(), "speed_urls".to_string()],
        });
        Ok(candidate)
    }

    pub async fn remove_speed_url_v1(&self, url: &str) -> Result<Config, CoreError> {
        let url = url.trim();
        let candidate;
        {
            let _pg = self.persist_lock.lock().await;
            self.check_benchmark_idle()?;
            let mut c = self.cfg.lock().await.clone();
            c.normalize_speed_urls();
            let pos = c
                .speed_urls
                .iter()
                .position(|u| u == url)
                .ok_or_else(|| CoreError::NotFound(format!("测速链接不存在：{url}")))?;
            if c.speed_urls.len() <= 1 {
                return Err(CoreError::validation("至少保留一项测速链接，最后一项不可删除"));
            }

            c.speed_urls.remove(pos);
            if c.speed_url.trim().is_empty() || c.speed_url == url {
                c.speed_url = c.speed_urls[0].clone();
            }
            c.config_revision = Self::next_revision(c.config_revision)?;
            self.write_config_disk(&c)?;
            *self.cfg.lock().await = c.clone();
            candidate = c;
        }

        self.logs.info(format!("已删除测速链接 {url}"));
        self.events.publish(Event::ConfigChanged);
        self.v1_events.publish(V1Event::ConfigChanged {
            revision: candidate.config_revision,
            changed_fields: vec!["speed_url".to_string(), "speed_urls".to_string()],
        });
        Ok(candidate)
    }

    pub async fn set_speed_url(&self, url: &str) -> Result<Vec<String>, String> {
        self.set_speed_url_v1(url)
            .await
            .map(|c| c.speed_urls)
            .map_err(String::from)
    }

    pub async fn remove_speed_url(&self, url: &str) -> Result<Vec<String>, String> {
        self.remove_speed_url_v1(url)
            .await
            .map(|c| c.speed_urls)
            .map_err(String::from)
    }

    // ---------------- 出站网卡 ----------------

    pub async fn set_egress_interface(&self, iface: &str) -> Result<(), String> {
        let patch = ConfigPatch {
            egress_interface: Some(iface.to_string()),
            ..ConfigPatch::default()
        };
        let base_rev = self.cfg.lock().await.config_revision;
        self.apply_config_changes(base_rev, patch)
            .await
            .map(|_| ())
            .map_err(String::from)
    }

    // ---------------- 版本更新 ----------------

    /// 查询 GitHub 最新 Release，带 5 分钟成功结果缓存与锁内串行回源（防惊群、失败不缓存）。
    pub async fn check_update(&self) -> Result<UpdateInfo, CoreError> {
        const UPDATE_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
        let mut cache = self.update_cache.lock().await;
        if let Some((at, info)) = cache.as_ref() {
            if at.elapsed() < UPDATE_CACHE_TTL {
                return Ok(info.clone());
            }
        }

        let info = self.fetch_latest_release().await?;
        *cache = Some((Instant::now(), info.clone()));
        Ok(info)
    }

    async fn fetch_latest_release(&self) -> Result<UpdateInfo, CoreError> {
        self.fetch_latest_release_at(RELEASES_API).await
    }

    async fn fetch_latest_release_at(&self, api_url: &str) -> Result<UpdateInfo, CoreError> {
        let resp = self
            .client
            .get(api_url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    CoreError::timeout(format!("连接 GitHub 超时：{e}"))
                } else {
                    CoreError::upstream(format!("无法连接 GitHub：{e}"))
                }
            })?;

        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            let current = crate::VERSION.to_string();
            return Ok(UpdateInfo {
                has_update: false,
                current: current.clone(),
                latest: current,
                url: RELEASES_URL.to_string(),
                published_at: String::new(),
                notes: "当前仓库尚无已发布 Release".to_string(),
            });
        }
        if !status.is_success() {
            return Err(CoreError::upstream(format!("GitHub 返回 HTTP {status}")));
        }

        let release: Release = resp
            .json()
            .await
            .map_err(|e| CoreError::upstream(format!("响应解析失败：{e}")))?;

        let current = crate::VERSION.to_string();
        let latest_ver = release.tag_name.trim_start_matches('v').to_string();

        Ok(UpdateInfo {
            has_update: version_tuple(&latest_ver) > version_tuple(&current),
            current,
            latest: release.tag_name,
            url: release.html_url,
            published_at: release.published_at.unwrap_or_default(),
            notes: release.body.unwrap_or_default(),
        })
    }

    // ---------------- 推送 ----------------

    pub fn stats_ticker(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let stats = self.stats.clone();
        let events = self.events.clone();
        let v1_events = self.v1_events.clone();
        async move {
            let mut last = stats.snapshot();
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let now = stats.snapshot();
                let tick = StatsTick::delta(&now, &last);
                last = now;
                if events.receiver_count() > 0 {
                    events.publish(Event::Stats(tick.clone()));
                }
                if v1_events.receiver_count() > 0 {
                    v1_events.publish(V1Event::Stats(tick));
                }
            }
        }
    }
}

/// 本仓库的 Release 接口。
const RELEASES_API: &str = "https://api.github.com/repos/aisyde/cloudnproxy/releases/latest";
const RELEASES_URL: &str = "https://github.com/aisyde/cloudnproxy/releases";

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    body: Option<String>,
}

/// `check_update` 的返回体。
#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    pub has_update: bool,
    pub current: String,
    pub latest: String,
    pub url: String,
    pub published_at: String,
    pub notes: String,
}

fn strip_host_brackets(ip: &str) -> String {
    let t = ip.trim();
    t.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(t)
        .to_string()
}

fn diff_business_fields(old: &Config, new: &Config) -> Vec<String> {
    let mut out = Vec::new();
    macro_rules! cmp {
        ($($f:ident),* $(,)?) => {
            $(if old.$f != new.$f { out.push(stringify!($f).to_string()); })*
        };
    }
    cmp!(
        listen_host, listen_port, allow_lan, resolve_domain, auto_start, fake_host, t5_auth,
        max_conns, chain_enabled, chain_addr, egress_interface, connect_timeout_ms,
        tcp_nodelay, tunnel_pool, auto_reconnect, auto_switch, log_level, log_file,
    );
    out
}

fn version_tuple(v: &str) -> (u32, u32, u32) {
    let mut parts = v.trim().trim_start_matches('v').split('.');
    let mut next = || {
        parts
            .next()
            .map(|p| {
                p.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<u32>()
                    .unwrap_or(0)
            })
            .unwrap_or(0)
    };
    let major = next();
    let minor = next();
    let patch = next();
    (major, minor, patch)
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn random_seed() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let marker = 0u8;
    logbuf::now_ms()
        .wrapping_mul(1_000_003)
        ^ SEQ.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x9E37_79B9)
        ^ ((std::process::id() as u64) << 32)
        ^ (&marker as *const u8 as usize as u64)
}

/// 不依赖外部 crate 的 UUID v4 字符串。
pub fn new_uuid_v4() -> String {
    use std::fmt::Write;
    let mut seed = random_seed();
    let hi = splitmix64(&mut seed);
    let lo = splitmix64(&mut seed);
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&hi.to_be_bytes());
    bytes[8..].copy_from_slice(&lo.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    let mut s = String::with_capacity(36);
    for (i, b) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn generate_secret_hex() -> String {
    let mut seed = random_seed() ^ 0xA5A5_5A5A_DEAD_BEEF;
    let mut out = String::with_capacity(64);
    for _ in 0..2 {
        out.push_str(&format!("{:016x}", splitmix64(&mut seed)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WebConfig;
    use crate::error::CoreErrorKind;
    use crate::logbuf::{LEVEL_DEBUG, LEVEL_INFO};

    fn test_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "t5-core-ctrl-{tag}-{}-{}-{nanos}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup_dir(dir: &std::path::Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    fn free_port() -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    }

    fn base_test_config() -> Config {
        let mut cfg = Config::default();
        cfg.listen_host = "127.0.0.1".to_string();
        cfg.listen_port = free_port();
        cfg.allow_lan = false;
        cfg.tunnel_pool = false;
        cfg.egress_interface = "system".to_string();
        cfg
    }

    fn make_controller(cfg: Config, dir: &std::path::Path) -> Controller {
        let path = dir.join("config.toml");
        cfg.save(&path).unwrap();
        Controller::new(
            cfg,
            LogSink::new(500),
            Stats::new(),
            EventBus::new(),
            path,
        )
    }

    #[test]
    fn parses_versions() {
        assert_eq!(version_tuple("0.2.1"), (0, 2, 1));
        assert_eq!(version_tuple("v1.10.3"), (1, 10, 3));
        assert_eq!(version_tuple("2.0"), (2, 0, 0));
        assert_eq!(version_tuple("bad"), (0, 0, 0));
        assert_eq!(version_tuple("0.3.0-beta.1"), (0, 3, 0));
        assert!(version_tuple("0.10.0") > version_tuple("0.9.9"));
        assert!(version_tuple("0.2.1") > version_tuple("0.2.0"));
    }

    #[test]
    fn uuid_v4_shape_and_uniqueness() {
        let mut set = std::collections::HashSet::new();
        for _ in 0..256 {
            let id = new_uuid_v4();
            assert_eq!(id.len(), 36);
            assert_eq!(id.matches('-').count(), 4);
            assert_eq!(id.as_bytes()[14], b'4');
            assert!(matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
            assert!(set.insert(id));
        }
    }

    #[tokio::test]
    async fn apply_revision_conflict_and_log_immediate() {
        let dir = test_dir("apply-log");
        let cfg = base_test_config();
        let ctrl = make_controller(cfg, &dir);
        assert_eq!(logs_level(&ctrl), LEVEL_INFO);

        let err = ctrl
            .apply_config_changes(
                999,
                ConfigPatch {
                    log_level: Some("debug".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind(), CoreErrorKind::ConfigConflict);

        let updated = ctrl
            .apply_config_changes(
                1,
                ConfigPatch {
                    log_level: Some("DEBUG".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.config_revision, 2);
        assert_eq!(logs_level(&ctrl), LEVEL_DEBUG);
        assert!(!ctrl.is_running().await, "仅改日志不应启动或重启引擎");

        let err2 = ctrl
            .apply_config_changes(
                2,
                ConfigPatch {
                    log_level: Some("nope".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err2.kind(), CoreErrorKind::Validation);
        assert_eq!(ctrl.config().await.config_revision, 2);

        let disk = Config::load(&ctrl.config_path_buf()).unwrap();
        assert_eq!(disk.log_level, "debug");
        assert_eq!(disk.config_revision, 2);

        ctrl.stop_engine().await;
        cleanup_dir(&dir);
    }

    fn logs_level(ctrl: &Controller) -> u8 {
        ctrl.logs.min_level()
    }

    #[tokio::test]
    async fn concurrent_writes_share_lock_and_monotonic_revision() {
        let dir = test_dir("concurrent-rev");
        let ctrl = make_controller(base_test_config(), &dir);

        let mut handles = Vec::new();
        for i in 0..10 {
            let c = ctrl.clone();
            handles.push(tokio::spawn(async move {
                c.set_speed_url_v1(&format!("https://example.com/speed/{i}"))
                    .await
                    .unwrap();
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        assert_eq!(ctrl.config().await.config_revision, 11);
        let disk = Config::load(&ctrl.config_path_buf()).unwrap();
        assert_eq!(disk.config_revision, 11, "重启后 revision 不得回退");
        for i in 0..10 {
            assert!(disk.speed_urls.contains(&format!("https://example.com/speed/{i}")));
        }

        let rev = ctrl.revision().await;
        let p = |n: &str| ConfigPatch {
            resolve_domain: Some(n.to_string()),
            ..Default::default()
        };
        let (r1, r2) = tokio::join!(
            ctrl.apply_config_changes(rev, p("a.example.com")),
            ctrl.apply_config_changes(rev, p("b.example.com")),
        );
        let ok_count = [&r1, &r2].iter().filter(|r| r.is_ok()).count();
        assert_eq!(ok_count, 1, "同一 base_revision 并发写只能一个成功");
        assert_eq!(ctrl.revision().await, rev + 1);

        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn web_auth_write_shares_lock_and_keeps_revision() {
        let dir = test_dir("web-auth");
        let ctrl = make_controller(base_test_config(), &dir);
        let rev0 = ctrl.revision().await;

        ctrl.persist_web_auth("hash-new", "jwt-new", false).await.unwrap();
        assert_eq!(ctrl.revision().await, rev0, "纯认证写不得递增业务 revision");
        let disk = Config::load(&ctrl.config_path_buf()).unwrap();
        assert_eq!(disk.web.password_hash, "hash-new");
        assert_eq!(disk.web.jwt_secret, "jwt-new");
        assert!(!disk.web.must_change_password);
        assert_eq!(disk.config_revision, rev0);

        // 测速中业务写入被拒，但认证改密可以继续
        ctrl.bench_running.store(true, Ordering::SeqCst);
        ctrl.persist_web_auth("hash-again", "jwt-again", true).await.unwrap();
        assert_eq!(ctrl.config().await.web.password_hash, "hash-again");
        assert_eq!(ctrl.revision().await, rev0);
        let err = ctrl
            .apply_config_changes(1, ConfigPatch::default())
            .await
            .unwrap_err();
        assert_eq!(err.kind(), CoreErrorKind::BenchmarkRunning);
        ctrl.bench_running.store(false, Ordering::SeqCst);

        let generated = ctrl
            .update_web_password_and_secret("hash-3", None, false)
            .await
            .unwrap();
        assert!(!generated.is_empty());
        assert_eq!(ctrl.config().await.web.jwt_secret, generated);

        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn reset_preserves_full_web_and_failure_is_atomic() {
        let dir = test_dir("reset");
        let mut cfg = base_test_config();
        cfg.nodes = vec![Node::new("1.1.1.1"), Node::new("2.2.2.2")];
        cfg.upstream = "1.1.1.1:443".into();
        cfg.speed_url = "https://example.com/custom-speed".into();
        cfg.speed_urls = vec!["https://example.com/custom-speed".into()];
        cfg.auto_start = false;
        cfg.resolve_domain = "custom.example.com".into();
        cfg.web = WebConfig {
            enabled: true,
            listen: "127.0.0.1:10119".into(),
            username: "admin".into(),
            password_hash: "phc-hash".into(),
            must_change_password: false,
            jwt_secret: "jwt-key".into(),
            token_ttl_hours: 12,
            cors_origins: vec!["https://console.example.com".into()],
            serve_static: false,
            static_dir: "/srv/static".into(),
            trusted_proxies: vec!["10.0.0.0/8".into()],
        };
        let ctrl = make_controller(cfg.clone(), &dir);
        ctrl.logs.info("pre-reset log");
        assert!(!ctrl.logs_snapshot().is_empty());
        ctrl.bench_running.store(true, Ordering::SeqCst);
        assert_eq!(
            ctrl.reset_v1().await.unwrap_err().kind(),
            CoreErrorKind::BenchmarkRunning
        );
        ctrl.bench_running.store(false, Ordering::SeqCst);

        // 写失败：引擎/内存/节点/日志/文件完全不变
        let disk_before = std::fs::read(&ctrl.config_path_buf()).unwrap();
        ctrl.inject_save_failure(1);
        let err = ctrl.reset_v1().await.unwrap_err();
        assert_eq!(err.kind(), CoreErrorKind::SaveFailed);
        assert_eq!(ctrl.config().await.nodes.len(), 2);
        assert_eq!(ctrl.config().await.config_revision, 1);
        assert!(!ctrl.logs_snapshot().is_empty(), "失败时不得清空内存日志");
        assert_eq!(ctrl.data_generation(), 1);
        assert_eq!(std::fs::read(ctrl.config_path_buf()).unwrap(), disk_before);

        // 成功：单次原子写、完整保留 [web]、业务回默认、revision 单调、代际递增
        let out = ctrl.reset_v1().await.unwrap();
        assert_eq!(out.config_revision, 2);
        assert_eq!(out.web, cfg.web);
        assert!(out.nodes.is_empty());
        assert_eq!(out.speed_urls, Config::default().speed_urls);
        assert!(out.auto_start);
        assert_eq!(out.resolve_domain, Config::default().resolve_domain);
        assert_eq!(ctrl.data_generation(), 2);
        assert!(ctrl.logs_snapshot().is_empty(), "reset 成功后应清空内存日志");
        assert!(!ctrl.is_running().await);

        let disk_text = std::fs::read_to_string(ctrl.config_path_buf()).unwrap();
        assert!(!disk_text.contains("autostart_connect"));
        let disk = Config::load(&ctrl.config_path_buf()).unwrap();
        assert_eq!(disk.web, cfg.web);
        assert!(disk.nodes.is_empty());
        assert_eq!(disk.config_revision, 2);

        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn speed_url_boundaries() {
        let dir = test_dir("speed-urls");
        let ctrl = make_controller(base_test_config(), &dir);
        let initial = ctrl.config().await;

        let c1 = ctrl.set_speed_url_v1("https://example.com/a").await.unwrap();
        assert_eq!(c1.speed_url, "https://example.com/a");
        assert_eq!(c1.speed_urls.len(), initial.speed_urls.len() + 1);
        assert_eq!(c1.config_revision, 2);

        let c2 = ctrl.set_speed_url_v1("https://example.com/a").await.unwrap();
        assert_eq!(c2.speed_urls.len(), c1.speed_urls.len(), "已存在链接不重复添加");
        assert_eq!(c2.config_revision, 3);

        for bad in ["ftp://x", "", "https://a b", "javascript:1"] {
            assert!(matches!(
                ctrl.set_speed_url_v1(bad).await,
                Err(CoreError::InvalidSpeedUrl(_))
            ));
        }
        assert_eq!(ctrl.remove_speed_url_v1("https://missing").await.unwrap_err().kind(), CoreErrorKind::NotFound);

        // 删除非当前项 current 不变
        let non_current = c2.speed_urls.iter().find(|u| **u != c2.speed_url).unwrap().clone();
        let before_cur = c2.speed_url.clone();
        let c3 = ctrl.remove_speed_url_v1(&non_current).await.unwrap();
        assert_eq!(c3.speed_url, before_cur);

        // 删除当前项回退到删除后首项
        let cur = c3.speed_url.clone();
        let c4 = ctrl.remove_speed_url_v1(&cur).await.unwrap();
        assert_eq!(c4.speed_url, c4.speed_urls[0]);

        // 删到只剩最后一项时禁止再删
        while ctrl.config().await.speed_urls.len() > 1 {
            let first = ctrl.config().await.speed_urls[0].clone();
            ctrl.remove_speed_url_v1(&first).await.unwrap();
        }
        let last = ctrl.config().await.speed_urls[0].clone();
        assert_eq!(
            ctrl.remove_speed_url_v1(&last).await.unwrap_err().kind(),
            CoreErrorKind::Validation
        );
        assert_eq!(ctrl.config().await.speed_urls.len(), 1);

        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn resolve_zero_stale_and_non_empty_merge() {
        let dir = test_dir("resolve");
        let mut cfg = base_test_config();
        let mut n1 = Node::new("1.2.3.4");
        n1.latency_ms = Some(33);
        n1.speed_mbps = Some(88.5);
        cfg.nodes = vec![n1, Node::new("9.9.9.9")];
        let ctrl = make_controller(cfg, &dir);

        let gen = ctrl.data_generation();
        let before_bytes = std::fs::read(ctrl.config_path_buf()).unwrap();

        let zero = ctrl
            .apply_resolved_ips("zero.example.com", &[], gen)
            .await
            .unwrap();
        assert_eq!(zero.domain, "zero.example.com");
        assert_eq!(zero.resolved_count, 0);
        assert!(zero.resolved_items.is_empty());
        assert_eq!(zero.nodes.items.len(), 2);
        assert_eq!(zero.nodes.revision, 1);
        assert_eq!(std::fs::read(ctrl.config_path_buf()).unwrap(), before_bytes, "零解析不得写盘");

        let merged = ctrl
            .apply_resolved_ips(
                "example.com",
                &["1.2.3.4".to_string(), "5.6.7.8".to_string()],
                gen,
            )
            .await
            .unwrap();
        assert_eq!(merged.resolved_count, 2);
        assert_eq!(merged.resolved_items.len(), 2);
        assert_eq!(merged.nodes.items.len(), 2);
        let kept = merged.nodes.items.iter().find(|n| n.ip == "1.2.3.4").unwrap();
        assert_eq!(kept.latency_ms, Some(33), "合并应保留已有探测字段");
        assert_eq!(kept.speed_mbps, Some(88.5));
        assert_eq!(merged.nodes.revision, 2);
        assert_eq!(ctrl.config().await.resolve_domain, "example.com");

        // 重置后旧代际解析结果不得回写
        ctrl.reset_v1().await.unwrap();
        let after_reset_disk = std::fs::read(ctrl.config_path_buf()).unwrap();
        let stale = ctrl
            .apply_resolved_ips("example.com", &["7.7.7.7".to_string()], gen)
            .await
            .unwrap();
        assert!(stale.nodes.items.is_empty(), "旧代际结果应被丢弃，不能污染重置后的空库");
        assert_eq!(std::fs::read(ctrl.config_path_buf()).unwrap(), after_reset_disk);
        assert_eq!(ctrl.revision().await, 3);

        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn node_selection_and_auto_failover_status() {
        let dir = test_dir("node-select");
        let mut cfg = base_test_config();
        cfg.nodes = vec![Node::new("1.2.3.4"), Node::new("5.6.7.8")];
        let ctrl = make_controller(cfg, &dir);

        let stopped = ctrl.select_node("1.2.3.4", 443).await.unwrap();
        assert_eq!(stopped.configured_node, "1.2.3.4:443");
        assert_eq!(stopped.effective_node, None, "引擎停止时 effective_node 为 null");
        assert_eq!(stopped.revision, 2);

        assert!(matches!(
            ctrl.select_node("8.8.8.8", 443).await,
            Err(CoreError::NotFound(_))
        ));

        ctrl.start().await.unwrap();
        assert!(ctrl.is_running().await);

        let selected = ctrl.select_node("5.6.7.8", 443).await.unwrap();
        assert_eq!(selected.configured_node, "5.6.7.8:443");
        assert_eq!(selected.effective_node.as_deref(), Some("5.6.7.8:443"));

        // 模拟自动故障切换：只改 effective 不改 configured/revision，并发 status 事件
        let mut v1_rx = ctrl.v1_events.subscribe();
        {
            let guard = ctrl.engine.lock().await;
            guard
                .as_ref()
                .unwrap()
                .simulate_auto_switch_for_test("1.2.3.4:443");
        }

        let got_event = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(V1Event::StatusChanged(es)) = v1_rx.recv().await {
                    if es.running && es.upstream == "1.2.3.4:443" {
                        return true;
                    }
                } else {
                    return false;
                }
            }
        })
        .await
        .unwrap_or(false);
        assert!(got_event, "自动故障切换必须广播携带实际节点的 status 事件");

        assert_eq!(ctrl.config().await.upstream_addr(), "5.6.7.8:443");
        assert_eq!(ctrl.config().await.config_revision, selected.revision);
        let ns = ctrl.nodes_snapshot().await;
        assert_eq!(ns.configured_node, "5.6.7.8:443");
        assert_eq!(ns.effective_node.as_deref(), Some("1.2.3.4:443"));

        ctrl.stop().await;
        assert_eq!(ctrl.nodes_snapshot().await.effective_node, None);
        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn benchmark_mutex_blocks_business_but_allows_auth() {
        let dir = test_dir("bench-mutex");
        let mut cfg = base_test_config();
        cfg.nodes = vec![Node::new("10.255.255.1")];
        let ctrl = make_controller(cfg, &dir);

        assert!(matches!(
            ctrl.benchmark_one_v1("8.8.8.8", 443).await,
            Err(CoreError::NotFound(_))
        ));

        let run = ctrl.start_batch_benchmark(false, false).await.unwrap();
        assert_eq!(run.kind, BenchmarkKind::Batch);
        assert_eq!(run.status, BenchmarkStatus::Running);
        assert!(ctrl.active_benchmark_id().await.is_some());
        assert!(ctrl.benchmark_run(&run.run_id).await.is_some());
        assert!(ctrl.benchmark_run("nonexistent").await.is_none());

        assert_eq!(
            ctrl.benchmark_one_v1("10.255.255.1", 443).await.unwrap_err().kind(),
            CoreErrorKind::BenchmarkRunning
        );
        assert_eq!(
            ctrl.start_batch_benchmark(false, false).await.unwrap_err().kind(),
            CoreErrorKind::BenchmarkRunning
        );
        assert_eq!(
            ctrl.select_node("10.255.255.1", 443).await.unwrap_err().kind(),
            CoreErrorKind::BenchmarkRunning
        );
        assert_eq!(
            ctrl.apply_config_changes(1, ConfigPatch::default()).await.unwrap_err().kind(),
            CoreErrorKind::BenchmarkRunning
        );
        assert_eq!(
            ctrl.resolve_nodes_v1(Some("example.com".into())).await.unwrap_err().kind(),
            CoreErrorKind::BenchmarkRunning
        );
        assert_eq!(
            ctrl.set_speed_url_v1("https://example.com/b").await.unwrap_err().kind(),
            CoreErrorKind::BenchmarkRunning
        );
        assert_eq!(
            ctrl.remove_speed_url_v1(&ctrl.config().await.speed_url).await.unwrap_err().kind(),
            CoreErrorKind::BenchmarkRunning
        );
        assert_eq!(ctrl.reset_v1().await.unwrap_err().kind(), CoreErrorKind::BenchmarkRunning);

        ctrl.persist_web_auth("h", "s", false).await.unwrap();
        assert_eq!(ctrl.revision().await, 1, "测速中认证写不递增 revision");

        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn batch_empty_and_store_result_does_not_change_revision() {
        let dir = test_dir("batch-empty");
        let ctrl = make_controller(base_test_config(), &dir);
        assert!(matches!(
            ctrl.start_batch_benchmark(false, false).await,
            Err(CoreError::NoNodesToBenchmark(_))
        ));

        let mut cfg = base_test_config();
        let mut n = Node::new("1.2.3.4");
        n.speed_mbps = Some(10.0);
        cfg.nodes = vec![n];
        let ctrl2 = make_controller(cfg, &dir.join("sub"));
        assert!(matches!(
            ctrl2.start_batch_benchmark(true, false).await,
            Err(CoreError::NoNodesToBenchmark(_))
        ));

        let res = BenchResult {
            speed_mbps: Some(123.0),
            latency_ms: Some(12),
            ..Default::default()
        };
        let gen = ctrl2.data_generation();
        let (node, rev) = ctrl2
            .store_node_result_guarded("1.2.3.4", 443, &res, gen)
            .await
            .unwrap();
        assert_eq!(node.speed_mbps, Some(123.0));
        assert_eq!(rev, 1, "测速结果不得推进 config_revision");
        assert_eq!(ctrl2.config().await.config_revision, 1);
        assert_eq!(Config::load(&ctrl2.config_path_buf()).unwrap().config_revision, 1);
        assert_eq!(
            ctrl2.config().await.nodes[0].speed_mbps,
            Some(123.0),
            "测速结果应更新内存节点状态"
        );

        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn single_benchmark_unreachable_keeps_revision() {
        let dir = test_dir("single-bench");
        let closed_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);

        let mut cfg = base_test_config();
        let mut n = Node::new("127.0.0.1");
        n.port = closed_port;
        cfg.nodes = vec![n];
        let ctrl = make_controller(cfg, &dir);
        // 节点不可达 -> Ok(BenchResult with error)、任务 Completed（failed 计数 +1）、且不推进 revision。
        let res2 = tokio::time::timeout(
            Duration::from_secs(30),
            ctrl.benchmark_one_v1("127.0.0.1", closed_port),
        )
        .await
        .expect("第二次测速不应超时")
        .unwrap();
        assert!(res2.error.is_some(), "不可达节点应在 BenchResult.error 中表达");
        let run2 = ctrl.latest_benchmark_run().await.unwrap();
        assert_eq!(run2.status, BenchmarkStatus::Completed);
        assert_eq!(run2.completed, 1);
        assert_eq!(run2.failed, 1);
        assert_eq!(run2.succeeded, 0);
        assert!(run2.result.is_some());
        assert_eq!(run2.error, None);
        assert_eq!(run2.kind, BenchmarkKind::Single);
        assert_eq!(run2.only_missing, None);
        assert!(!run2.auto_pick);
        assert_eq!(ctrl.revision().await, 1);
        let loaded = Config::load(&ctrl.config_path_buf()).unwrap();
        assert_eq!(loaded.config_revision, 1);
        assert_eq!(loaded.nodes[0].latency_ms, None, "测速结果只写运行时状态，不写主配置");

        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn apply_engine_failure_rolls_back_and_rollback_failure_visible() {
        let dir = test_dir("apply-rollback");
        let mut cfg = base_test_config();
        cfg.t5_auth = "secret-t5-token".into();
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let busy_port = busy.local_addr().unwrap().port();
        cfg.listen_port = free_port();
        let ctrl = make_controller(cfg, &dir);

        ctrl.start().await.unwrap();
        let old_port = ctrl.config().await.listen_port;

        // 占用端口导致新引擎启动失败：恢复旧配置、旧版本、旧引擎
        let err = ctrl
            .apply_config_changes(
                1,
                ConfigPatch {
                    listen_port: Some(busy_port),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind(), CoreErrorKind::ApplyFailed);
        assert_eq!(ctrl.config().await.listen_port, old_port);
        assert_eq!(ctrl.revision().await, 1);
        assert!(ctrl.is_running().await, "回滚后旧引擎应重新运行");
        let disk = Config::load(&ctrl.config_path_buf()).unwrap();
        assert_eq!(disk.listen_port, old_port);
        assert_eq!(disk.config_revision, 1);

        // log_file 指向普通文件下的路径导致打开失败：仅日志字段变更也走回滚
        let file_blocker = dir.join("blocker-file");
        std::fs::write(&file_blocker, b"x").unwrap();
        let bad_log = file_blocker.join("sub").join("app.log");
        let err2 = ctrl
            .apply_config_changes(
                1,
                ConfigPatch {
                    log_file: Some(bad_log.to_string_lossy().into_owned()),
                    log_level: Some("debug".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err2.kind(), CoreErrorKind::ApplyFailed);
        assert_eq!(ctrl.config().await.log_level, "info");
        assert_eq!(logs_level(&ctrl), LEVEL_INFO);
        assert_eq!(ctrl.revision().await, 1);
        assert_eq!(Config::load(&ctrl.config_path_buf()).unwrap().log_file, "");

        // 回滚本身失败：返回 RollbackFailed 并暴露 last_error（不含凭证）
        ctrl.inject_engine_start_failure(2);
        let err3 = ctrl
            .apply_config_changes(
                1,
                ConfigPatch {
                    listen_port: Some(free_port()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err3.kind(), CoreErrorKind::RollbackFailed);
        let last = ctrl.last_error().unwrap_or_default();
        assert!(!last.is_empty());
        assert!(!last.contains("secret-t5-token"), "last_error 不得包含 t5_auth");
        assert_eq!(ctrl.revision().await, 1);

        ctrl.stop_engine().await;
        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn engine_shutdown_and_drop_do_not_hang_or_leak_port() {
        let cfg = base_test_config();
        let port = cfg.listen_port;
        let h = crate::engine::start(cfg.clone(), LogSink::new(16), Stats::new())
            .await
            .unwrap();
        // current_thread 下启动后立刻 shutdown：notify_one 必须不丢停止信号
        tokio::time::timeout(Duration::from_secs(3), h.shutdown())
            .await
            .expect("引擎 shutdown 不得挂死");

        // 直接 Drop（不显式 shutdown）也必须 abort 监听任务并释放端口
        let h2 = crate::engine::start(cfg.clone(), LogSink::new(16), Stats::new())
            .await
            .unwrap();
        drop(h2);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("Drop 后端口应被释放");
    }

    #[tokio::test]
    async fn benchmark_worker_panic_is_finalized_and_releases_mutex() {
        let dir = test_dir("bench-panic");
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let cport = closed.local_addr().unwrap().port();
        drop(closed);
        let mut cfg = base_test_config();
        let mut n = Node::new("127.0.0.1");
        n.port = cport;
        cfg.nodes = vec![n];
        let ctrl = make_controller(cfg, &dir);

        // 单节点 worker panic：返回 Err(Internal) 而非挂起，任务 Failed，互斥释放
        ctrl.inject_bench_worker_panic();
        let mut v1_rx = ctrl.v1_events.subscribe();
        let res = tokio::time::timeout(
            Duration::from_secs(5),
            ctrl.benchmark_one_v1("127.0.0.1", cport),
        )
        .await
        .expect("panic 收尾不应超时");
        assert_eq!(res.unwrap_err().kind(), CoreErrorKind::Internal);
        assert!(!ctrl.bench_running.load(Ordering::SeqCst));
        assert!(ctrl.active_benchmark_id().await.is_none());
        let run = ctrl.latest_benchmark_run().await.unwrap();
        assert_eq!(run.status, BenchmarkStatus::Failed);
        assert!(run.error.is_some());
        assert!(run.finished_at_ms.is_some());

        let mut saw_failed_done = false;
        while let Ok(ev) = v1_rx.try_recv() {
            if let V1Event::BenchmarkDone(r) = ev {
                assert_eq!(r.run_id, run.run_id, "done 必须属于本 run 而非后续新任务");
                assert_eq!(r.status, BenchmarkStatus::Failed);
                saw_failed_done = true;
            }
        }
        assert!(saw_failed_done);

        // 批量 worker panic：后台任务同样进入 Failed 终态并释放互斥
        ctrl.inject_bench_worker_panic();
        let batch = ctrl.start_batch_benchmark(false, false).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(r) = ctrl.benchmark_run(&batch.run_id).await {
                    if r.status != BenchmarkStatus::Running {
                        assert_eq!(r.status, BenchmarkStatus::Failed);
                        return;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("批量 panic 收尾不应超时");
        assert!(!ctrl.bench_running.load(Ordering::SeqCst));

        // 互斥未卡死：可以正常 reset
        ctrl.reset_v1().await.unwrap();
        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn apply_candidate_preserves_nodes_speed_and_reset_fields_cover_speed() {
        let dir = test_dir("candidate-preserve");
        let mut cfg = base_test_config();
        cfg.nodes = vec![Node::new("1.2.3.4")];
        let ctrl = make_controller(cfg, &dir);

        let mut mutated = ctrl.config().await;
        mutated.nodes.clear();
        mutated.upstream = "8.8.8.8:443".into();
        mutated.current_node = "8.8.8.8:443".into();
        mutated.speed_url = "https://evil.example/speed".into();
        mutated.speed_urls = vec!["https://evil.example/speed".into()];
        let out = ctrl.apply_config_candidate(1, mutated).await.unwrap();
        assert_eq!(out.nodes.len(), 1);
        assert_eq!(out.upstream_addr(), ctrl.config().await.upstream_addr());
        assert!(!out.speed_urls.iter().any(|u| u.contains("evil.example")));
        assert_eq!(out.speed_url, Config::default().speed_url);

        let mut v1_rx = ctrl.v1_events.subscribe();
        ctrl.reset_v1().await.unwrap();
        let mut found_fields = false;
        while let Ok(ev) = v1_rx.try_recv() {
            if let V1Event::ConfigChanged { changed_fields, .. } = ev {
                found_fields = true;
                assert!(changed_fields.contains(&"speed_url".to_string()));
                assert!(changed_fields.contains(&"speed_urls".to_string()));
            }
        }
        assert!(found_fields);
        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn speed_urls_empty_in_toml_normalizes_and_delete_last_is_validation() {
        let dir = test_dir("speed-norm");
        let p = dir.join("config.toml");
        std::fs::write(
            &p,
            "speed_urls = []\nspeed_url = \"https://only.example/speed\"\n",
        )
        .unwrap();
        let loaded = Config::load(&p).unwrap();
        assert_eq!(loaded.speed_urls, vec!["https://only.example/speed".to_string()]);
        loaded.save(&p).unwrap();

        let ctrl = Controller::new(
            loaded,
            LogSink::new(64),
            Stats::new(),
            EventBus::new(),
            p.clone(),
        );
        let snap = ctrl.speed_snapshot().await;
        assert_eq!(snap.items, vec!["https://only.example/speed".to_string()]);
        assert_eq!(snap.current, "https://only.example/speed");
        assert_eq!(snap.items, ctrl.config().await.speed_urls);

        // GET 看到的最后一项删除时返回 Validation 而非 404
        assert_eq!(
            ctrl.remove_speed_url_v1("https://only.example/speed")
                .await
                .unwrap_err()
                .kind(),
            CoreErrorKind::Validation
        );
        assert_eq!(ctrl.remove_speed_url_v1("https://absent").await.unwrap_err().kind(), CoreErrorKind::NotFound);

        // IPv6 节点选择规范化为单层方括号
        let mut cfg_v6 = ctrl.config().await;
        cfg_v6.nodes = vec![Node::new("::1")];
        cfg_v6.save(&p).unwrap();
        let ctrl_v6 = Controller::new(cfg_v6, LogSink::new(64), Stats::new(), EventBus::new(), p.clone());
        let sel = ctrl_v6.select_node("[::1]", 443).await.unwrap();
        assert_eq!(sel.configured_node, "[::1]:443");
        assert_eq!(ctrl_v6.config().await.current_node, "[::1]:443");
        assert_eq!(ctrl_v6.config().await.upstream, "[::1]:443");
        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn release_null_fields_and_update_cache_hit() {
        let rel: Release = serde_json::from_str(
            r#"{"tag_name":"v9.9.9","html_url":"https://example.com","published_at":null,"body":null}"#,
        )
        .unwrap();
        assert_eq!(rel.published_at, None);
        assert_eq!(rel.body, None);

        let dir = test_dir("update-cache");
        let ctrl = make_controller(base_test_config(), &dir);
        let sentinel = UpdateInfo {
            has_update: true,
            current: "0.2.3".into(),
            latest: "v0.99.0-cached".into(),
            url: "https://example.com/release".into(),
            published_at: String::new(),
            notes: String::new(),
        };
        *ctrl.update_cache.lock().await = Some((Instant::now(), sentinel.clone()));
        let got = ctrl.check_update().await.unwrap();
        assert_eq!(got.latest, "v0.99.0-cached", "缓存命中不得回源请求 GitHub");
        cleanup_dir(&dir);
    }

    async fn spawn_http_once(status_line: &'static str, body: &'static str) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
        });
        (format!("http://{address}/releases/latest"), task)
    }

    #[tokio::test]
    async fn release_latest_404_is_a_successful_no_update() {
        let dir = test_dir("update-404");
        let ctrl = make_controller(base_test_config(), &dir);
        let (url, task) = spawn_http_once("404 Not Found", r#"{"message":"Not Found"}"#).await;
        let got = ctrl.fetch_latest_release_at(&url).await.unwrap();
        assert!(!got.has_update);
        assert_eq!(got.current, crate::VERSION);
        assert_eq!(got.latest, crate::VERSION);
        assert_eq!(got.url, RELEASES_URL);
        assert_eq!(got.published_at, "");
        assert_eq!(got.notes, "当前仓库尚无已发布 Release");
        task.await.unwrap();
        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn release_latest_success_parses_newer_version() {
        let dir = test_dir("update-success");
        let ctrl = make_controller(base_test_config(), &dir);
        let (url, task) = spawn_http_once(
            "200 OK",
            r#"{"tag_name":"v99.0.0","html_url":"https://github.com/aisyde/cloudnproxy/releases/tag/v99.0.0","published_at":"2026-01-01T00:00:00Z","body":"notes"}"#,
        )
        .await;
        let got = ctrl.fetch_latest_release_at(&url).await.unwrap();
        assert!(got.has_update);
        assert_eq!(got.latest, "v99.0.0");
        assert_eq!(got.url, "https://github.com/aisyde/cloudnproxy/releases/tag/v99.0.0");
        assert_eq!(got.published_at, "2026-01-01T00:00:00Z");
        assert_eq!(got.notes, "notes");
        task.await.unwrap();
        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn done_event_precedes_next_task_started_in_broadcast() {
        let dir = test_dir("done-order");
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let cport = closed.local_addr().unwrap().port();
        drop(closed);
        let mut cfg = base_test_config();
        let mut n = Node::new("127.0.0.1");
        n.port = cport;
        cfg.nodes = vec![n];
        let ctrl = make_controller(cfg, &dir);
        let mut v1_rx = ctrl.v1_events.subscribe();

        // 第一个任务完成后立即启动批量任务：广播流中旧 done 必须先于新 started
        let _ = ctrl.benchmark_one_v1("127.0.0.1", cport).await.unwrap();
        let first_done_run_id = ctrl.latest_benchmark_run().await.unwrap().run_id;
        let second = ctrl.start_batch_benchmark(false, false).await.unwrap();
        assert_eq!(ctrl.active_benchmark_id().await.as_deref(), Some(second.run_id.as_str()));

        let mut done_idx = None;
        let mut started_idx = None;
        let mut pos = 0usize;
        while let Ok(ev) = v1_rx.try_recv() {
            match ev {
                V1Event::BenchmarkDone(r) if r.run_id == first_done_run_id => {
                    done_idx = Some(pos);
                }
                V1Event::BenchmarkStarted(r) if r.run_id == second.run_id => {
                    started_idx = Some(pos);
                }
                _ => {}
            }
            pos += 1;
        }
        let di = done_idx.expect("应收到第一个任务的 BenchmarkDone");
        let si = started_idx.expect("应收到第二个任务的 BenchmarkStarted");
        assert!(di < si, "旧任务 done 索引 {di} 必须先于新任务 started 索引 {si}");
        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn select_node_and_engine_ops_share_ordered_locks() {
        let dir = test_dir("lock-order");
        let mut cfg = base_test_config();
        cfg.nodes = vec![Node::new("1.2.3.4")];
        let ctrl = make_controller(cfg, &dir);

        tokio::time::timeout(Duration::from_secs(5), async {
            let mut hs = Vec::new();
            for _ in 0..3 {
                let c = ctrl.clone();
                hs.push(tokio::spawn(async move {
                    let _ = c.select_node("1.2.3.4", 443).await;
                }));
            }
            let c1 = ctrl.clone();
            hs.push(tokio::spawn(async move { let _ = c1.start().await; }));
            let c2 = ctrl.clone();
            hs.push(tokio::spawn(async move { c2.stop().await; }));
            let c3 = ctrl.clone();
            hs.push(tokio::spawn(async move {
                let _ = c3
                    .apply_config_changes(
                        1,
                        ConfigPatch {
                            log_level: Some("debug".into()),
                            ..Default::default()
                        },
                    )
                    .await;
            }));
            for h in hs {
                h.await.unwrap();
            }
        })
        .await
        .expect("并发选节点与引擎启停不应死锁");

        ctrl.stop_engine().await;
        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn explicit_100mb_speed_url_preserved_after_api_set_and_reload() {
        let dir = test_dir("keep-100mb");
        let ctrl = make_controller(base_test_config(), &dir);
        let old_100mb = "https://speed.cloudflare.com/__down?bytes=100000000";

        let saved = ctrl.set_speed_url_v1(old_100mb).await.unwrap();
        assert_eq!(saved.speed_url, old_100mb);
        assert_eq!(saved.config_revision, 2);

        let p = ctrl.config_path_buf();
        let loaded = Config::load(&p).unwrap();
        assert_eq!(loaded.speed_url, old_100mb, "新格式配置加载不得改写用户显式 100MB 链接");
        assert_eq!(loaded.config_revision, 2);

        let disk_before = std::fs::read(&p).unwrap();
        let migrated = Config::load_and_migrate(&p).unwrap();
        assert_eq!(migrated.speed_url, old_100mb);
        assert_eq!(migrated.config_revision, 2);
        assert_eq!(std::fs::read(&p).unwrap(), disk_before, "已是 v0.3 格式不得重写文件");
        assert!(!dir.join("config.toml.v0.2.bak").exists());

        // 真正的旧格式文件仍应迁移 100MB -> 99MB 并备份
        let legacy_p = dir.join("legacy.toml");
        let legacy_text = format!("speed_url = \"{old_100mb}\"\nautostart_connect = false\n");
        std::fs::write(&legacy_p, &legacy_text).unwrap();
        let migrated_legacy = Config::load_and_migrate(&legacy_p).unwrap();
        assert_eq!(
            migrated_legacy.speed_url,
            "https://speed.cloudflare.com/__down?bytes=99000000"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("legacy.toml.v0.2.bak")).unwrap(),
            legacy_text
        );
        cleanup_dir(&dir);
    }

    #[tokio::test]
    async fn config_patch_normalization_diff_and_char_length_limit() {
        let dir = test_dir("patch-norm");
        let mut base = base_test_config();
        base.listen_host = "::1".to_string();
        let ctrl = make_controller(base, &dir);

        // `[::1]` 规范化回 `::1`：changed_fields 不含 listen_host，不触发重启
        let patch = ConfigPatch {
            listen_host: Some("[::1]".to_string()),
            ..Default::default()
        };
        let (_, fields) = patch.apply_to(&ctrl.config().await).unwrap();
        assert!(fields.is_empty(), "规范化后与原值相同不应列入 changed_fields: {fields:?}");
        let mut v1_rx = ctrl.v1_events.subscribe();
        ctrl.apply_config_changes(1, patch).await.unwrap();
        let mut checked = false;
        while let Ok(ev) = v1_rx.try_recv() {
            if let V1Event::ConfigChanged { changed_fields, .. } = ev {
                assert!(!changed_fields.contains(&"listen_host".to_string()));
                checked = true;
            }
        }
        assert!(checked);

        // 字符数 <= 2048 但 UTF-8 字节数远超 2048 的合法 URL 应被接受
        let multi_byte_url = format!("https://a.co/{}", "测".repeat(2000));
        assert!(multi_byte_url.len() > 2048);
        assert!(multi_byte_url.chars().count() <= 2048);
        ctrl.set_speed_url_v1(&multi_byte_url).await.unwrap();

        let too_long = format!("https://a.co/{}", "测".repeat(2040));
        assert!(too_long.chars().count() > 2048);
        assert!(matches!(
            ctrl.set_speed_url_v1(&too_long).await,
            Err(CoreError::InvalidSpeedUrl(_))
        ));
        cleanup_dir(&dir);
    }
}

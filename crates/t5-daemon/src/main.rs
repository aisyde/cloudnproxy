//! CloudNProxy 后台守护进程（t5d）。
//!
//! 纯 Rust 实现，不链接 WebView 与图形库，因此可以直接跑在服务器、
//! 容器或最小化 Linux 发行版上。命令行参数只控制「怎么跑」，
//! 其余全部可调项都在 `config.toml` 里。
//!
//! ```text
//! t5d -f /etc/cloudnproxy/config.toml -log debug
//! ```
//!
//! - `-f/--file <path>`  指定配置文件；省略时按平台标准目录查找
//! - `-log/--log <level>` 标准输出日志级别，覆盖 config.toml 的 log_level
//! - 日志文件由 config.toml 的 `log_file` 控制（留空则不落盘；配置非空但无法打开时报错退出 1）
//! - Web 管理面由 config.toml 的 `[web]` 段控制：新生成配置默认启用 `127.0.0.1:10110`，
//!   旧配置迁移后若 `[web]` 缺失则为 `enabled = false`。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use t5_core::events::Event;
use t5_core::logbuf::{iso_time, level_name, LogLine, LogSink};
use t5_core::{config::Config, Controller, EventBus, Stats};
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::task::JoinHandle;

/// 默认配置目录名，保持与历史版本一致，避免升级后找不到原配置。
const APP_DIR: &str = "dev.cloudnproxy.app";

const HELP: &str = "\
CloudNProxy daemon (t5d) — 把 T5 云代理节点转换为本地 SOCKS5 代理（内置 Web 管理面，无 GUI）

用法:
  t5d [选项]

选项:
  -f, --file <路径>      配置文件路径（兼容 -c / --config；默认按平台标准目录查找）
  -log, --log <级别>     标准输出日志级别: trace|debug|info|warn|error（优先于 config.toml 的 log_level）
  -h, --help             显示本帮助
  -v, --version          显示版本

配置与迁移:
  配置文件位于 <配置目录>/dev.cloudnproxy.app/config.toml。首次启动（文件不存在）时生成默认配置：
  [web] 默认启用（enabled = true），监听 127.0.0.1:10110，auto_start = true（自动启动代理引擎）。
  已存在的旧配置会在启动时自动迁移（首次写回前生成 config.toml.v0.2.bak）：
  缺少 [web] 段的旧文件迁移为 enabled = false 和 listen = \"127.0.0.1:10110\"，不会擅自暴露管理端口；
  autostart_connect 会迁移为 auto_start。迁移读取、备份或原子写失败会直接报错并以退出码 1 终止。

Web 管理面与运行模式:
  [web]
  enabled = true
  listen = \"127.0.0.1:10110\"

  - 首次启动会生成随机初始密码并向标准错误流打印一次，首次登录后必须修改。
  - web.enabled = true, auto_start = false：仅启动 Web 管理面，代理引擎稍后由 Web / API 手动启动。
  - web.enabled = false, auto_start = true：headless 代理独立运行，不启用 HTTP 管理面。
  - web.enabled = false, auto_start = false：不启用 HTTP 管理面也不启动代理，仅驻留进程等待退出信号。
  - 本程序不提供 TLS。监听在非回环地址或跨源访问时，请通过防火墙限制来源，并优先使用 HTTPS 反向代理；
    跨源 Origin 需显式加入 cors_origins，反向代理网段需加入 trusted_proxies。

退出信号与有序清理:
  Unix 监听 SIGINT / SIGTERM；Windows 监听 CTRL_C_EVENT / CTRL_BREAK_EVENT（支持 Ctrl+Break 优雅退出）。
  收到退出信号后按顺序清理：先关闭 Web 管理面（超时上限 3s），再停止代理引擎（超时上限 3s），
  随后中止并短暂等待其余后台任务结束（上限 1.5s，不无限等待），最后排空标准输出剩余日志
  （上限 1.5s）并以退出码 0 退出。正常情况整个清理在亚秒内完成。

退出码:
  0  正常退出（-h / -v 或收到退出信号完成清理）
  1  配置读取/迁移/写盘失败、日志文件打开失败、引擎启动失败或 Web 管理面启动失败
  2  命令行参数错误
";

#[derive(Debug, Default, PartialEq, Eq)]
struct Args {
    file: Option<PathBuf>,
    log: Option<String>,
    help: bool,
    version: bool,
}

fn parse_args() -> Result<Args, String> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from<I, T>(iter: I) -> Result<Args, String>
where
    I: IntoIterator<Item = T>,
    T: Into<String>,
{
    let mut args = Args::default();
    let mut it = iter.into_iter().map(|s| -> String { s.into() });

    while let Some(a) = it.next() {
        match a.as_str() {
            "-f" | "--file" | "-c" | "--config" => {
                let v = it.next().ok_or("缺少配置文件路径")?;
                if v.trim().is_empty() {
                    return Err("配置文件路径不能为空".into());
                }
                args.file = Some(PathBuf::from(v));
            }
            "-log" | "--log" => {
                let v = it.next().ok_or("缺少日志级别")?;
                if v.trim().is_empty() {
                    return Err("日志级别不能为空".into());
                }
                args.log = Some(v);
            }
            "-h" | "--help" => args.help = true,
            "-v" | "--version" => args.version = true,
            other => {
                if let Some(v) = other
                    .strip_prefix("--file=")
                    .or_else(|| other.strip_prefix("--config="))
                {
                    if v.trim().is_empty() {
                        return Err("配置文件路径不能为空".into());
                    }
                    args.file = Some(PathBuf::from(v));
                } else if let Some(v) = other.strip_prefix("--log=") {
                    if v.trim().is_empty() {
                        return Err("日志级别不能为空".into());
                    }
                    args.log = Some(v.to_string());
                } else if other.starts_with("-f") && !other.starts_with("--") && other.len() > 2 {
                    let v = &other[2..];
                    if v.trim().is_empty() {
                        return Err("配置文件路径不能为空".into());
                    }
                    args.file = Some(PathBuf::from(v));
                } else {
                    return Err(format!("未知参数: {other}"));
                }
            }
        }
    }

    Ok(args)
}

fn default_config_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.is_empty() {
                return PathBuf::from(appdata).join(APP_DIR).join("config.toml");
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join(APP_DIR).join("config.toml");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home).join(".config").join(APP_DIR).join("config.toml");
            }
        }
    }

    PathBuf::from("config.toml")
}

/// 日志级别优先级：命令行非空 `-log` > `config.log_level` > `info`。
fn effective_log_level(cli: Option<&str>, cfg_level: &str) -> String {
    if let Some(s) = cli.map(str::trim).filter(|s| !s.is_empty()) {
        return s.to_string();
    }
    let s = cfg_level.trim();
    if s.is_empty() {
        "info".to_string()
    } else {
        s.to_string()
    }
}

/// 启动计划纯决策：是否自动启动代理引擎、是否启动 Web 管理面。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StartupPlan {
    start_engine: bool,
    start_web: bool,
}

fn startup_plan(cfg: &Config) -> StartupPlan {
    StartupPlan {
        start_engine: cfg.auto_start,
        start_web: cfg.web.enabled,
    }
}

/// 四种启动组合对应的最终状态说明，避免无 Web 时误称“控制面已就绪”。
fn status_summary(plan: StartupPlan) -> &'static str {
    match (plan.start_web, plan.start_engine) {
        (true, true) => {
            "Web 管理面与代理引擎均已就绪（SOCKS5 可用），按 Ctrl+C / SIGTERM（Windows 亦支持 Ctrl+Break）停止"
        }
        (true, false) => {
            "Web 管理面已就绪，按 auto_start=false 未自动启动代理，可在 Web 管理面或通过 API 手动启动代理；按退出信号停止"
        }
        (false, true) => {
            "headless 代理独立运行：SOCKS5 已就绪，未启用 HTTP 控制面（如需管理可设置 [web] enabled = true 后重启）；按退出信号停止"
        }
        (false, false) => {
            "未启用 HTTP 控制面，且按 auto_start=false 代理引擎未启动；本进程无 HTTP 控制面可用，仅驻留等待退出信号（Ctrl+C / SIGTERM，Windows 支持 Ctrl+Break）。如需管理请设置 [web] enabled = true 后重启"
        }
    }
}

/// 从 `host:port` 或 `[v6]:port` 提取纯 host（不含方括号与端口），用于 `netinfo::probe`。
fn host_port_host(addr: &str) -> String {
    let s = addr.trim();
    if let Some(rest) = s.strip_prefix('[') {
        if let Some((h, _)) = rest.split_once(']') {
            return h.trim().to_string();
        }
        return s.to_string();
    }
    if let Some((h, _)) = s.rsplit_once(':') {
        // 仅含一个冒号视为 host:port；含多个冒号且无方括号视为裸 IPv6 字面量。
        if !h.contains(':') {
            return h.trim().to_string();
        }
    }
    s.to_string()
}

fn human(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    let b = bytes as f64;
    if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// 把一条日志写到标准输出（同步写并立即 flush）。
fn print_line(line: &LogLine) {
    let mut out = std::io::stdout();
    let _ = writeln!(
        out,
        "{} {:<5} {}",
        iso_time(line.ts),
        line.level,
        line.msg
    );
    let _ = out.flush();
}

fn log_config_error(logs: &LogSink, cfg_path: &Path, err: &impl std::fmt::Display) {
    let msg = format!("加载或迁移配置失败 {}: {err}", cfg_path.display());
    logs.error(msg.clone());
    eprintln!("{msg}");
}

/// 在 Web / 引擎启动前同步创建并注册 OS 信号源，再交给后台任务监听，经 watch 通知主流程。
/// 持有 JoinHandle 以便任何启动失败路径都能 abort + await 回收信号任务。
fn spawn_signal_task(tx: tokio::sync::watch::Sender<bool>) -> JoinHandle<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let sigint = signal(SignalKind::interrupt());
        let sigterm = signal(SignalKind::terminate());
        tokio::spawn(async move {
            match (sigint, sigterm) {
                (Ok(mut i), Ok(mut t)) => {
                    tokio::select! {
                        _ = i.recv() => {},
                        _ = t.recv() => {},
                    }
                }
                (Ok(mut i), Err(_)) => {
                    let _ = i.recv().await;
                }
                (Err(_), Ok(mut t)) => {
                    let _ = t.recv().await;
                }
                (Err(_), Err(_)) => {
                    let _ = tokio::signal::ctrl_c().await;
                }
            }
            let _ = tx.send(true);
        })
    }
    #[cfg(windows)]
    {
        let ctrl_c = tokio::signal::windows::ctrl_c();
        let ctrl_break = tokio::signal::windows::ctrl_break();
        tokio::spawn(async move {
            match (ctrl_c, ctrl_break) {
                (Ok(mut c), Ok(mut b)) => {
                    tokio::select! {
                        _ = c.recv() => {},
                        _ = b.recv() => {},
                    }
                }
                (Ok(mut c), Err(_)) => {
                    let _ = c.recv().await;
                }
                (Err(_), Ok(mut b)) => {
                    let _ = b.recv().await;
                }
                (Err(_), Err(_)) => {}
            }
            let _ = tx.send(true);
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let ctrl_c = tokio::signal::ctrl_c();
        tokio::spawn(async move {
            let _ = ctrl_c.await;
            let _ = tx.send(true);
        })
    }
}

/// 独立管理的 stdout 日志桥：收到退出通知后排空 broadcast 中剩余日志再结束。
async fn drain_log_bridge(
    log_stop_tx: &tokio::sync::watch::Sender<bool>,
    log_task: &mut JoinHandle<()>,
    limit: Duration,
) {
    let _ = log_stop_tx.send(true);
    if tokio::time::timeout(limit, &mut *log_task).await.is_err() {
        log_task.abort();
    }
}

/// abort 全部后台任务并在有限窗口内 await 回收。
async fn abort_and_join(tasks: Vec<JoinHandle<()>>, limit: Duration) {
    for t in &tasks {
        t.abort();
    }
    let _ = tokio::time::timeout(limit, async move {
        for t in tasks {
            let _ = t.await;
        }
    })
    .await;
}

/// 若启动前 password_hash 为空、启动尝试后仍处 must_change_password=true（用户未改密且本次启动失败退出），
/// 恢复原空凭据，确保下次成功启动能再次生成并打印初始密码。
async fn restore_unconsumed_web_auth(ctrl: &Controller, original_cfg: &Config) {
    if !original_cfg.web.password_hash.trim().is_empty() {
        return;
    }
    let current = ctrl.config().await.web;
    if !current.must_change_password {
        return;
    }
    let restore = ctrl.persist_web_auth(
        &original_cfg.web.password_hash,
        &original_cfg.web.jwt_secret,
        original_cfg.web.must_change_password,
    );
    match tokio::time::timeout(Duration::from_secs(3), restore).await {
        Ok(Ok(())) => {
            ctrl.logs.info("已恢复原空认证凭据，下次启动将重新生成并打印初始密码");
        }
        Ok(Err(e)) => {
            let msg = format!("恢复初始密码空凭据状态失败: {e}（下次启动可能不再自动打印明文密码）");
            eprintln!("{msg}");
            ctrl.logs.error(msg);
        }
        Err(_) => {
            let msg = "恢复初始密码空凭据状态超时（3s）".to_string();
            eprintln!("{msg}");
            ctrl.logs.error(msg);
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("参数错误：{e}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };

    if args.help {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if args.version {
        println!("t5d {}", t5_core::VERSION);
        return ExitCode::SUCCESS;
    }

    let cfg_path = args.file.clone().unwrap_or_else(default_config_path);

    // ---------- 日志（先于配置加载初始化，保证迁移错误可见） ----------
    let logs = LogSink::new(2000);
    // 事件总线建立之前（读取配置阶段）的日志直接写标准输出
    logs.set_emitter(|line: LogLine| print_line(&line));
    logs.set_min_level(&effective_log_level(args.log.as_deref(), "info"));

    // ---------- 配置加载与迁移 ----------
    // 必须在 Authenticator 初始化（t5_api::start）、引擎启动/持久化和后台节点解析之前完成。
    // 任何读取、迁移、备份、默认配置原子写失败均直接退出 1，绝不回退默认配置继续运行。
    let existed_before = cfg_path.exists();
    let cfg = match Config::load_and_migrate(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            log_config_error(&logs, &cfg_path, &e);
            return ExitCode::from(1);
        }
    };
    if existed_before {
        logs.info(format!("已加载并迁移配置 {}", cfg_path.display()));
    } else {
        logs.info(format!("已生成默认配置文件 {}", cfg_path.display()));
    }

    // 日志级别：命令行优先，否则取配置中的 log_level
    logs.set_min_level(&effective_log_level(args.log.as_deref(), &cfg.log_level));
    let effective = level_name(logs.min_level());

    // 日志文件：cfg.log_file 非空时必须能打开，失败策略为明确退出 1。
    if !cfg.log_file.trim().is_empty() {
        let log_path = PathBuf::from(cfg.log_file.trim());
        match logs.set_file(Some(log_path.clone())) {
            Ok(_) => logs.info(format!("日志同时写入 {}", log_path.display())),
            Err(e) => {
                let msg = format!("无法打开日志文件 {}: {e}", log_path.display());
                logs.error(msg.clone());
                eprintln!("{msg}");
                return ExitCode::from(1);
            }
        }
    }

    // ---------- 控制层 ----------
    // 构造 Controller 时会接管日志的 emitter（改为发布到事件总线），
    // 因此下面必须订阅总线才能继续输出标准输出，不能重复设置 emitter。
    let stats = Stats::new();
    let events = EventBus::new();
    let ctrl = Controller::new(
        cfg.clone(),
        logs.clone(),
        stats.clone(),
        events.clone(),
        cfg_path.clone(),
    );

    // stdout 日志桥独立管理：直到“已停止”写完并收到通知后才排空退出。
    let (log_stop_tx, mut log_stop_rx) = tokio::sync::watch::channel(false);
    let mut log_task: JoinHandle<()> = {
        let mut rx = events.subscribe();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    res = rx.recv() => {
                        match res {
                            Ok(Event::Log(line)) => print_line(&line),
                            Ok(_) => {}
                            Err(RecvError::Lagged(_)) => continue,
                            Err(RecvError::Closed) => break,
                        }
                    }
                    _ = log_stop_rx.changed() => {
                        loop {
                            match rx.try_recv() {
                                Ok(Event::Log(line)) => print_line(&line),
                                Ok(_) => continue,
                                Err(TryRecvError::Lagged(_)) => continue,
                                Err(TryRecvError::Empty) | Err(TryRecvError::Closed) => break,
                            }
                        }
                        break;
                    }
                }
            }
        })
    };

    let mut bg_tasks: Vec<JoinHandle<()>> = Vec::new();

    // 信号源必须在 Web / 引擎启动前完成注册（同步创建 Signal/ctrl_c/ctrl_break 对象，不依赖任务首次 poll）。
    // 仅由信号任务持有 Sender：若信号任务意外退出或 abort，Sender 关闭会让主流程的 changed() 立即返回而绝不挂死。
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    bg_tasks.push(spawn_signal_task(shutdown_tx.clone()));
    drop(shutdown_tx);

    // 每秒一次的统计推送。Web 管理面的实时速率图依赖它，没有订阅者时静默。
    bg_tasks.push(tokio::spawn(ctrl.stats_ticker()));

    let plan = startup_plan(&cfg);

    logs.info(format!("CloudNProxy daemon {} 启动", t5_core::VERSION));
    logs.info(format!("配置文件: {}", cfg_path.display()));
    logs.info(format!("日志级别: {effective}"));

    // ---------- Web 管理面（先 bind，端口冲突时无需拉起代理即可快速失败退出） ----------
    // web_handle 必须一直保留在 main 作用域内直到退出清理（其 Drop 会触发停止信号）。
    // 认证初始化、CORS、trusted_proxies(CIDR) 或监听失败时非零退出，绝不遗留无控制面的代理进程。
    let mut web_handle: Option<t5_api::ServerHandle> = if plan.start_web {
        match t5_api::start(ctrl.clone()).await {
            Ok(handle) => {
                let message = format!("t5d Web 地址: {}", handle.local_addr());
                println!("{message}");
                logs.info(message);
                Some(handle)
            }
            Err(e) => {
                let msg = format!("Web 管理面启动失败（认证初始化/CORS/trusted_proxies/监听）: {e}");
                logs.error(msg.clone());
                eprintln!("{msg}");
                restore_unconsumed_web_auth(&ctrl, &cfg).await;
                abort_and_join(bg_tasks, Duration::from_millis(1500)).await;
                drain_log_bridge(&log_stop_tx, &mut log_task, Duration::from_millis(1500)).await;
                return ExitCode::from(1);
            }
        }
    } else {
        logs.info("未启用 HTTP 管理面（config.toml 中 [web] enabled = false）");
        None
    };

    // ---------- 代理引擎 ----------
    if plan.start_engine {
        // 先让监听端口就绪，再做网络相关的准备工作。
        match ctrl.start().await {
            Ok(status) => logs.info(format!("代理引擎已启动，监听 {}", status.addr)),
            Err(e) => {
                logs.error(format!("代理引擎启动失败（auto_start=true）: {e}"));
                if let Some(handle) = web_handle.take() {
                    let _ = tokio::time::timeout(Duration::from_secs(3), handle.shutdown()).await;
                }
                restore_unconsumed_web_auth(&ctrl, &cfg).await;
                abort_and_join(bg_tasks, Duration::from_millis(1500)).await;
                drain_log_bridge(&log_stop_tx, &mut log_task, Duration::from_millis(1500)).await;
                return ExitCode::from(1);
            }
        }
    } else {
        logs.info("按 auto_start=false 未自动启动代理引擎");
    }

    // ---------- 出站路径提示（后台有界探测，不 inline 阻塞主流程进入信号等待） ----------
    if plan.start_engine {
        let ctrl = ctrl.clone();
        let mut probe_shutdown_rx = shutdown_rx.clone();
        bg_tasks.push(tokio::spawn(async move {
            // 探测前读取最新配置与引擎实时上游，避免使用启动时的旧快照。
            let cur_cfg = ctrl.config().await;
            // chain 模式下流量走 本机 → chain 代理 → T5，直连探测的结果没有参考意义，
            // 还会在 chain 慢时白等 2 秒并打印“出站路径探测超时”，直接跳过。
            if cur_cfg.chain_enabled && !cur_cfg.chain_addr.trim().is_empty() {
                return;
            }
            let (es, _) = ctrl.engine_snapshot().await;
            let upstream = if es.running && !es.upstream.trim().is_empty() {
                es.upstream
            } else {
                cur_cfg.upstream_addr()
            };
            let target_host = host_port_host(&upstream);
            if target_host.is_empty() {
                return;
            }
            let blocking = tokio::task::spawn_blocking(move || t5_core::netinfo::probe(&target_host));
            tokio::select! {
                _ = probe_shutdown_rx.changed() => {}
                res = tokio::time::timeout(Duration::from_secs(2), blocking) => {
                    match res {
                        Ok(Ok(info)) => {
                            if info.via_tun {
                                ctrl.logs.warn(info.describe());
                                ctrl.logs.warn("提示：可在代理软件的路由规则中把本程序或节点 IP 设为 direct 以绕过 TUN");
                            } else {
                                ctrl.logs.info(info.describe());
                            }
                        }
                        _ => {
                            ctrl.logs.info("出站路径探测超时（2s）或未完成，跳过提示");
                        }
                    }
                }
            }
        }));
    }

    // ---------- 后台刷新节点列表 ----------
    // 后台任务内部在真正解析前重新检查当前配置的 nodes.is_empty() 与 resolve_domain，
    // 防止用户在服务启动期间已通过 API 解析/添加节点后又被旧条件触发额外改库。
    {
        let ctrl = ctrl.clone();
        bg_tasks.push(tokio::spawn(async move {
            let cur = ctrl.config().await;
            if !cur.nodes.is_empty() || cur.resolve_domain.trim().is_empty() {
                return;
            }
            if let Err(e) = ctrl.resolve_nodes_v1(None).await {
                ctrl.logs.warn(format!("后台解析未完成：{e}"));
            }
        }));
    }

    // 每分钟输出一次统计，便于观察
    {
        let stats = stats.clone();
        let logs = logs.clone();
        bg_tasks.push(tokio::spawn(async move {
            let mut last_up = 0u64;
            let mut last_down = 0u64;
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let s = stats.snapshot();
                let up = s.up_bytes.saturating_sub(last_up);
                let down = s.down_bytes.saturating_sub(last_down);
                last_up = s.up_bytes;
                last_down = s.down_bytes;
                logs.info(format!(
                    "统计: 活动连接 {} · 上行 {}/min · 下行 {}/min · 累计 {}",
                    s.conns,
                    human(up),
                    human(down),
                    human(s.up_bytes + s.down_bytes)
                ));
            }
        }));
    }

    let current_plan = startup_plan(&ctrl.config().await);
    logs.info(status_summary(current_plan));

    // ---------- 等待退出信号并有序清理 ----------
    // 收到信号（Ok）或信号任务提前结束导致 Sender 关闭（Err）都进入正常清理流程，绝不挂死。
    let _ = shutdown_rx.changed().await;
    logs.info("收到退出信号，正在停止 …");

    // 1. 先优雅关闭 Web 管理面（停止接收新连接、结束 SSE），上限 3 秒。
    if let Some(handle) = web_handle.take() {
        if tokio::time::timeout(Duration::from_secs(3), handle.shutdown())
            .await
            .is_err()
        {
            logs.warn("Web 管理面优雅停止超时（3s），继续停止引擎");
        }
    }

    // 2. 停止代理引擎，上限 3 秒。
    if tokio::time::timeout(Duration::from_secs(3), ctrl.stop())
        .await
        .is_err()
    {
        logs.warn("代理引擎停止超时（3s）");
    }

    // 3. 中止其余后台任务（含信号任务）并在短窗口内 await 回收，不无限等待其自行结束。
    abort_and_join(bg_tasks, Duration::from_millis(1500)).await;

    // 4. 写完“已停止”后通知日志桥排空 broadcast 中剩余日志，并短暂等待其完成（上限 1.5s）。
    logs.info("已停止");
    drain_log_bridge(&log_stop_tx, &mut log_task, Duration::from_millis(1500)).await;

    // print_line 使用同步 std::io::stdout 且已逐行 flush，全部日志在退出前已落到 OS fd。
    // 以 exit(0) 结束可避免 tokio Runtime 析构无限等待后台解析中不可取消的阻塞式 DNS 线程。
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_human_sizes() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(2048), "2.0 KB");
        assert_eq!(human(5 * 1024 * 1024), "5.00 MB");
    }

    #[test]
    fn level_names_round_trip() {
        for name in ["trace", "debug", "info", "warn", "error"] {
            let code = t5_core::logbuf::level_code(name);
            assert_eq!(level_name(code).to_lowercase(), name);
        }
    }

    #[test]
    fn parse_file_flags_and_aliases() {
        for flag in ["-f", "--file", "-c", "--config"] {
            let parsed = parse_args_from([flag, "/tmp/cfg.toml"]).expect("应解析成功");
            assert_eq!(parsed.file, Some(PathBuf::from("/tmp/cfg.toml")));
            assert_eq!(parsed.log, None);
        }

        for attached in ["--file=/tmp/a.toml", "--config=/tmp/a.toml", "-f/tmp/a.toml"] {
            let parsed = parse_args_from([attached]).expect("等号或紧凑形式应解析成功");
            assert_eq!(parsed.file, Some(PathBuf::from("/tmp/a.toml")));
        }
    }

    #[test]
    fn parse_log_help_and_version_flags() {
        for flag in ["-log", "--log"] {
            let parsed = parse_args_from([flag, "debug"]).expect("日志参数应解析成功");
            assert_eq!(parsed.log.as_deref(), Some("debug"));
        }
        let parsed = parse_args_from(["--log=warn", "-f", "x.toml"]).expect("混用参数应成功");
        assert_eq!(parsed.log.as_deref(), Some("warn"));
        assert_eq!(parsed.file, Some(PathBuf::from("x.toml")));

        assert!(parse_args_from(["-h"]).unwrap().help);
        assert!(parse_args_from(["--help"]).unwrap().help);
        assert!(parse_args_from(["-v"]).unwrap().version);
        assert!(parse_args_from(["--version"]).unwrap().version);

        let empty = parse_args_from(Vec::<String>::new()).unwrap();
        assert_eq!(empty, Args::default());
    }

    #[test]
    fn parse_rejects_errors() {
        let bad: Vec<Vec<&str>> = vec![
            vec!["--unknown"],
            vec!["positional.toml"],
            vec!["-f"],
            vec!["--file"],
            vec!["-c"],
            vec!["-log"],
            vec!["--log"],
            vec!["--file="],
            vec!["--log="],
            vec!["-f", "   "],
            vec!["-log", ""],
            vec!["-f", "ok.toml", "--bad"],
        ];
        for case in bad {
            assert!(parse_args_from(case.clone()).is_err(), "应拒绝: {case:?}");
        }
    }

    #[test]
    fn default_values_and_paths() {
        assert_eq!(APP_DIR, "dev.cloudnproxy.app");
        let p = default_config_path();
        assert_eq!(
            p.file_name().and_then(|s| s.to_str()),
            Some("config.toml"),
            "默认路径文件名必须为 config.toml: {p:?}"
        );

        let cfg = Config::default();
        assert!(cfg.web.enabled, "新配置默认启用 Web");
        assert_eq!(cfg.web.listen, "127.0.0.1:10110");
        assert!(cfg.auto_start, "新配置默认 auto_start=true");
    }

    #[test]
    fn help_text_is_pure_web() {
        assert!(HELP.contains("127.0.0.1:10110"));
        assert!(HELP.contains("enabled = true"));
        assert!(HELP.contains("enabled = false"));
        assert!(HELP.contains("headless"));
        assert!(HELP.contains("HTTPS"));
        assert!(HELP.contains("auto_start"));
        assert!(HELP.contains("--file"));
        assert!(HELP.contains("--log"));
        assert!(HELP.contains("Web 管理面"));
        assert!(HELP.contains("Ctrl+Break") || HELP.contains("CTRL_BREAK_EVENT"));
    }

    #[test]
    fn host_port_host_cases() {
        assert_eq!(host_port_host("1.2.3.4:443"), "1.2.3.4");
        assert_eq!(host_port_host("example.com:10110"), "example.com");
        assert_eq!(host_port_host("[2001:db8::1]:443"), "2001:db8::1");
        assert_eq!(host_port_host(" [::1]:10801 "), "::1");
        assert_eq!(host_port_host("[::1]"), "::1");
        assert_eq!(host_port_host("2001:db8::1"), "2001:db8::1");
        assert_eq!(host_port_host("no-port"), "no-port");
        assert_eq!(host_port_host("  "), "");
    }

    #[test]
    fn status_summary_matches_modes() {
        let s_web_headless_auto = status_summary(StartupPlan {
            start_web: false,
            start_engine: true,
        });
        assert!(s_web_headless_auto.contains("headless"));
        assert!(s_web_headless_auto.contains("SOCKS5"));

        let s_no_web_no_engine = status_summary(StartupPlan {
            start_web: false,
            start_engine: false,
        });
        assert!(s_no_web_no_engine.contains("未启用 HTTP 控制面"));
        assert!(s_no_web_no_engine.contains("驻留等待退出"));
        assert!(!s_no_web_no_engine.contains("Web 管理面已就绪"));
        assert!(!s_no_web_no_engine.contains("可在 Web 管理面"));

        let s_web_only = status_summary(StartupPlan {
            start_web: true,
            start_engine: false,
        });
        assert!(s_web_only.contains("auto_start=false"));
        assert!(s_web_only.contains("API"));

        let s_both = status_summary(StartupPlan {
            start_web: true,
            start_engine: true,
        });
        assert!(s_both.contains("SOCKS5"));
    }

    #[test]
    fn effective_log_level_precedence() {
        assert_eq!(effective_log_level(Some("debug"), "error"), "debug");
        assert_eq!(effective_log_level(None, "warn"), "warn");
        assert_eq!(effective_log_level(Some("  "), "trace"), "trace");
        assert_eq!(effective_log_level(None, "  "), "info");
        assert_eq!(effective_log_level(None, "info"), "info");
    }

    #[test]
    fn startup_plan_combinations() {
        let mut cfg = Config::default();

        cfg.auto_start = true;
        cfg.web.enabled = true;
        assert_eq!(
            startup_plan(&cfg),
            StartupPlan {
                start_engine: true,
                start_web: true
            }
        );

        cfg.auto_start = false;
        cfg.web.enabled = true;
        assert_eq!(
            startup_plan(&cfg),
            StartupPlan {
                start_engine: false,
                start_web: true
            }
        );

        cfg.auto_start = true;
        cfg.web.enabled = false;
        assert_eq!(
            startup_plan(&cfg),
            StartupPlan {
                start_engine: true,
                start_web: false
            }
        );

        cfg.auto_start = false;
        cfg.web.enabled = false;
        assert_eq!(
            startup_plan(&cfg),
            StartupPlan {
                start_engine: false,
                start_web: false
            }
        );
    }
}

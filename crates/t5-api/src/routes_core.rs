//! 与 t5-core 具体方法/事件签名绑定的桥接函数。

use crate::mapping::{bench_result_dto, benchmark_run_dto, engine_status_dto, node_dto};
use crate::sse::{
    benchmark_done_message, benchmark_node_started_message, benchmark_progress_message,
    benchmark_started_message, config_changed_message, engine_status_message,
    log_message, node_updated_message, nodes_changed_message, stats_message, SseMessage,
};
use t5_core::{Controller, CoreError, V1Event};

pub async fn start_engine(ctrl: &Controller) -> Result<(), CoreError> {
    ctrl.start().await.map(|_| ())
}

pub async fn stop_engine(ctrl: &Controller) {
    ctrl.stop().await;
}

pub async fn map_event(ctrl: &Controller, event: V1Event) -> Vec<SseMessage> {
    // 仅需要凭证脱敏或持久化节点名的分支才读取完整 Config，避免高频日志/统计克隆整份配置。
    match &event {
        V1Event::Stats(t) => vec![stats_message(
            t.up_bytes,
            t.down_bytes,
            t.up_rate,
            t.down_rate,
            t.conns,
            t.sessions,
        )],
        V1Event::Log(line) => vec![log_message(line)],
        V1Event::BenchmarkStarted(run) => {
            let cfg = ctrl.config().await;
            vec![benchmark_started_message(&benchmark_run_dto(run, non_empty(&cfg.t5_auth)))]
        }
        V1Event::BenchmarkNodeStarted {
            run_id,
            index,
            total,
            ip,
            port,
        } => vec![benchmark_node_started_message(run_id, *index, *total, ip, *port)],
        V1Event::BenchmarkProgress {
            run_id,
            index,
            total,
            ip,
            port,
            result,
            revision,
        } => {
            let cfg = ctrl.config().await;
            let dto = bench_result_dto(result, non_empty(&cfg.t5_auth));
            vec![benchmark_progress_message(
                run_id, *index, *total, ip, *port, &dto, *revision,
            )]
        }
        V1Event::BenchmarkDone(run) => {
            let cfg = ctrl.config().await;
            vec![benchmark_done_message(&benchmark_run_dto(run, non_empty(&cfg.t5_auth)))]
        }
        V1Event::NodesChanged { items, revision } => {
            let mapped = items.iter().map(node_dto).collect();
            vec![nodes_changed_message(mapped, *revision)]
        }
        V1Event::NodeUpdated { node, revision } => {
            vec![node_updated_message(node_dto(node), *revision)]
        }
        V1Event::StatusChanged(es) => {
            // 直接使用事件携带的引擎快照 + 当前持久化 configured_node，避免额外 egress 探测。
            let cfg = ctrl.config().await;
            let dto = engine_status_dto(es, &cfg.upstream_addr(), ctrl.last_error());
            vec![engine_status_message(&dto)]
        }
        V1Event::ConfigChanged {
            revision,
            changed_fields,
        } => vec![config_changed_message(*revision, changed_fields.clone())],
    }
}

fn non_empty(value: &str) -> Option<&str> {
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use t5_core::bench::BenchResult;
    use t5_core::config::Node;
    use t5_core::control::{BenchmarkKind, BenchmarkRun, BenchmarkStatus};
    use t5_core::events::StatsTick;
    use t5_core::{Config, EventBus, LogSink, Stats};

    fn run_fixture() -> BenchmarkRun {
        BenchmarkRun {
            run_id: "run-1".into(),
            kind: BenchmarkKind::Batch,
            status: BenchmarkStatus::Running,
            total: 3,
            completed: 1,
            succeeded: 1,
            failed: 0,
            current_ip: Some("1.1.1.1".into()),
            current_port: Some(443),
            only_missing: Some(false),
            auto_pick: false,
            result: None,
            started_at_ms: 1_790_910_245_000,
            finished_at_ms: None,
            error: None,
        }
    }

    #[tokio::test]
    async fn all_v1_events_map_to_contract_types_and_fields() {
        let dir = std::env::temp_dir().join(format!(
            "t5-api-map-event-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = Config::default();
        cfg.t5_auth = "t5-super-secret".into();
        let ctrl = Controller::new(cfg, LogSink::new(64), Stats::new(), EventBus::new(), dir.join("config.toml"));

        let msgs = map_event(&ctrl, V1Event::Stats(StatsTick {
            up_rate: 11,
            down_rate: 22,
            up_bytes: 100,
            down_bytes: 200,
            conns: 1,
            sessions: 2,
        })).await;
        assert_eq!(msgs[0].event_type, "stats");
        assert_eq!(msgs[0].payload["up_bytes_per_second"], 11);
        assert!(msgs[0].payload.get("up_rate").is_none());

        let msgs = map_event(&ctrl, V1Event::BenchmarkStarted(run_fixture())).await;
        assert_eq!(msgs[0].event_type, "benchmark-started");
        assert_eq!(msgs[0].payload["kind"], "batch");
        assert_eq!(msgs[0].payload["status"], "running");
        assert_eq!(msgs[0].payload["started_at"], "2026-10-02T03:04:05Z");
        assert_eq!(msgs[0].payload["only_missing"], false);
        assert_eq!(msgs[0].payload["finished_at"], serde_json::Value::Null);

        let msgs = map_event(&ctrl, V1Event::BenchmarkProgress {
            run_id: "run-1".into(),
            index: 1,
            total: 3,
            ip: "1.1.1.1".into(),
            port: 443,
            result: BenchResult {
                speed_mbps: Some(10.5),
                latency_ms: Some(20),
                ..Default::default()
            },
            revision: 8,
        }).await;
        assert_eq!(msgs[0].event_type, "benchmark-progress");
        assert_eq!(msgs[0].payload["revision"], 8);
        assert_eq!(msgs[0].payload["result"]["status"], "success");
        assert_eq!(msgs[0].payload["result"]["duration_ms"], serde_json::Value::Null);

        let mut node = Node::new("1.1.1.1");
        node.measured_at = Some(1_790_910_245);
        let msgs = map_event(&ctrl, V1Event::NodeUpdated { node, revision: 9 }).await;
        assert_eq!(msgs[0].event_type, "node-updated");
        assert_eq!(msgs[0].payload["node"]["ip"], "1.1.1.1");
        assert_eq!(msgs[0].payload["node"]["measured_at"], "2026-10-02T03:04:05Z");
        assert_eq!(msgs[0].payload["revision"], 9);

        let mut done = run_fixture();
        done.status = BenchmarkStatus::Completed;
        done.finished_at_ms = Some(1_790_910_300_000);
        let msgs = map_event(&ctrl, V1Event::BenchmarkDone(done)).await;
        assert_eq!(msgs[0].event_type, "benchmark-done");
        assert_eq!(msgs[0].payload["status"], "completed");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

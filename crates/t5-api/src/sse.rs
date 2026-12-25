//! SSE 事件帧编码、核心事件转换与有界通道转发。

use crate::dto::{BenchResultDto, EngineStatusDto, NodeDto};
use crate::mapping::{all_config_change_fields, bench_result_dto, engine_status_dto, log_line_dto, node_dto};
use axum::response::sse::{Event as SseEvent, KeepAlive, KeepAliveStream, Sse};
use serde::Serialize;
use serde_json::{json, Value};
use std::convert::Infallible;
use std::future::Future;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;
use t5_core::events::Event;

pub const KEEPALIVE_SECS: u64 = 15;
pub const SSE_CHANNEL_CAPACITY: usize = 64;

pub type SseStream = Sse<KeepAliveStream<ReceiverStream<Result<SseEvent, Infallible>>>>;

#[derive(Debug, Clone, PartialEq)]
pub struct SseMessage {
    pub event_type: String,
    pub payload: Value,
}

#[derive(Serialize)]
struct Frame<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    payload: &'a Value,
}

impl SseMessage {
    pub fn new(event_type: impl Into<String>, payload: impl Serialize) -> Self {
        Self {
            event_type: event_type.into(),
            payload: serde_json::to_value(payload).unwrap_or(Value::Null),
        }
    }

    pub fn resync_required() -> Self {
        Self::new("resync-required", json!({ "reason": "lagged" }))
    }

    pub fn to_data_string(&self) -> String {
        serde_json::to_string(&Frame {
            kind: &self.event_type,
            payload: &self.payload,
        })
        .unwrap_or_else(|_| "{\"type\":\"resync-required\",\"payload\":{\"reason\":\"lagged\"}}".into())
    }

    pub fn to_sse_event(&self) -> SseEvent {
        SseEvent::default().data(self.to_data_string())
    }
}

pub fn into_sse_response(rx: mpsc::Receiver<Result<SseEvent, Infallible>>) -> SseStream {
    Sse::new(ReceiverStream::new(rx)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(KEEPALIVE_SECS))
            .text("keepalive"),
    )
}

/// 使用有界 channel + 独立任务转发核心 broadcast 事件。
///
/// - 客户端断开（ReceiverStream 被 drop）时 `tx.closed()` / `tx.send` 立即结束任务；
/// - 服务端 shutdown watch 置位时结束任务；
/// - broadcast `Lagged` 时先发送 `resync-required` 再继续转发后续事件。
pub fn spawn_forwarder<T, F, Fut>(
    mut core_rx: broadcast::Receiver<T>,
    mut shutdown: watch::Receiver<bool>,
    tx: mpsc::Sender<Result<SseEvent, Infallible>>,
    map: F,
) -> tokio::task::JoinHandle<()>
where
    T: Clone + Send + 'static,
    F: Fn(T) -> Fut + Send + 'static,
    Fut: Future<Output = Vec<SseMessage>> + Send + 'static,
{
    tokio::spawn(async move {
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                _ = shutdown.changed() => {
                    break;
                }
                _ = tx.closed() => {
                    break;
                }
                recv = core_rx.recv() => {
                    match recv {
                        Ok(event) => {
                            for msg in map(event).await {
                                if tx.send(Ok(msg.to_sse_event())).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            if tx.send(Ok(SseMessage::resync_required().to_sse_event())).await.is_err() {
                                return;
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    })
}

pub fn stats_message(up_bytes: u64, down_bytes: u64, up_bps: u64, down_bps: u64, conns: i64, sessions: u64) -> SseMessage {
    SseMessage::new(
        "stats",
        json!({
            "up_bytes": up_bytes,
            "down_bytes": down_bytes,
            "up_bytes_per_second": up_bps,
            "down_bytes_per_second": down_bps,
            "conns": conns,
            "sessions": sessions,
        }),
    )
}

pub fn engine_status_message(status: &EngineStatusDto) -> SseMessage {
    SseMessage::new("status-changed", status)
}

pub fn config_changed_message(revision: u64, changed_fields: Vec<String>) -> SseMessage {
    let fields: Vec<String> = if changed_fields.is_empty() {
        all_config_change_fields()
    } else {
        changed_fields
    };
    SseMessage::new("config-changed", json!({ "revision": revision, "changed_fields": fields }))
}

pub fn nodes_changed_message(items: Vec<NodeDto>, revision: u64) -> SseMessage {
    SseMessage::new("nodes-changed", json!({ "items": items, "revision": revision }))
}

pub fn node_updated_message(node: NodeDto, revision: u64) -> SseMessage {
    SseMessage::new("node-updated", json!({ "node": node, "revision": revision }))
}

pub fn benchmark_started_message(run: &crate::dto::BenchmarkRunDto) -> SseMessage {
    SseMessage::new("benchmark-started", run)
}

pub fn benchmark_node_started_message(run_id: &str, index: usize, total: usize, ip: &str, port: u16) -> SseMessage {
    SseMessage::new(
        "benchmark-node-started",
        json!({ "run_id": run_id, "index": index, "total": total, "ip": ip, "port": port }),
    )
}

pub fn benchmark_progress_message(
    run_id: &str,
    index: usize,
    total: usize,
    ip: &str,
    port: u16,
    result: &BenchResultDto,
    revision: u64,
) -> SseMessage {
    SseMessage::new(
        "benchmark-progress",
        json!({
            "run_id": run_id,
            "index": index,
            "total": total,
            "ip": ip,
            "port": port,
            "result": result,
            "revision": revision,
        }),
    )
}

pub fn benchmark_done_message(run: &crate::dto::BenchmarkRunDto) -> SseMessage {
    SseMessage::new("benchmark-done", run)
}

pub fn log_message(line: &t5_core::logbuf::LogLine) -> SseMessage {
    SseMessage::new("log", log_line_dto(line))
}

/// 旧版 Event 的保守映射（供兼容兜底与测试复用）。
/// `context_nodes` 提供当前节点库（用于旧 BenchResult 无 IP 时的安全回退）。
pub fn legacy_event_messages(
    event: &Event,
    revision: u64,
    configured_node: &str,
    last_error: Option<String>,
    secret: Option<&str>,
    current_nodes: &[NodeDto],
    run_id_hint: Option<&str>,
) -> Vec<SseMessage> {
    match event {
        Event::Stats(t) => vec![stats_message(
            t.up_bytes,
            t.down_bytes,
            t.up_rate,
            t.down_rate,
            t.conns,
            t.sessions,
        )],
        Event::Log(line) => vec![log_message(line)],
        Event::BenchStarted(b) => {
            let port = current_nodes
                .iter()
                .find(|n| n.ip == b.ip)
                .map(|n| n.port)
                .unwrap_or(443);
            vec![benchmark_node_started_message(
                run_id_hint.unwrap_or(""),
                b.index,
                b.total,
                &b.ip,
                port,
            )]
        }
        Event::BenchProgress(b) => {
            let port = current_nodes
                .iter()
                .find(|n| n.ip == b.ip)
                .map(|n| n.port)
                .unwrap_or(443);
            let result = bench_result_dto(&b.result, secret);
            vec![benchmark_progress_message(
                run_id_hint.unwrap_or(""),
                b.index,
                b.total,
                &b.ip,
                port,
                &result,
                revision,
            )]
        }
        Event::BenchDone(_) => {
            // 旧事件不含 BenchmarkRun 详情；用 nodes-changed 提示客户端刷新节点快照
            vec![nodes_changed_message(current_nodes.to_vec(), revision)]
        }
        Event::NodesChanged(nodes) => {
            let items: Vec<NodeDto> = nodes.iter().map(node_dto).collect();
            vec![nodes_changed_message(items, revision)]
        }
        Event::NodeUpdated(res) => {
            // 旧 NodeUpdated 只携带 BenchResult、无 IP：保守发 nodes-changed
            let _ = bench_result_dto(res, secret);
            vec![nodes_changed_message(current_nodes.to_vec(), revision)]
        }
        Event::StatusChanged(es) => {
            let dto = engine_status_dto(es, configured_node, last_error);
            vec![engine_status_message(&dto)]
        }
        Event::ConfigChanged => vec![config_changed_message(revision, all_config_change_fields())],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frame_format_matches_contract() {
        let msg = SseMessage::new("status-changed", json!({"running": false}));
        assert_eq!(msg.to_data_string(), r#"{"type":"status-changed","payload":{"running":false}}"#);
        let keep = into_sse_response(mpsc::channel(1).1);
        let _ = keep;
    }

    #[test]
    fn stats_and_config_fallback_shapes() {
        let m = stats_message(100, 200, 10, 20, 3, 4);
        assert_eq!(m.event_type, "stats");
        assert_eq!(m.payload["up_bytes_per_second"], 10);
        assert_eq!(m.payload["down_bytes_per_second"], 20);

        let msgs = legacy_event_messages(&Event::ConfigChanged, 9, "1.1.1.1:443", None, None, &[], None);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].event_type, "config-changed");
        assert_eq!(msgs[0].payload["revision"], 9);
        assert!(msgs[0].payload["changed_fields"].as_array().unwrap().len() >= 17);
    }

    #[tokio::test]
    async fn lagged_emits_resync_and_disconnect_stops_task() {
        let (btx, brx) = broadcast::channel(2);
        let (_sd_tx, sd_rx) = watch::channel(false);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        for i in 0..10 {
            let _ = btx.send(Event::ConfigChanged);
            let _ = i;
        }
        let handle = spawn_forwarder(brx, sd_rx, out_tx, |_| async {
            vec![SseMessage::new("config-changed", json!({"revision": 1}))]
        });
        let first = tokio::time::timeout(std::time::Duration::from_millis(500), out_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let text = format!("{:?}", first);
        assert!(text.contains("resync-required"), "首帧应为 resync-required: {text}");

        drop(out_rx);
        tokio::time::timeout(std::time::Duration::from_secs(1), handle)
            .await
            .expect("客户端断开后转发任务必须退出")
            .unwrap();
    }
}

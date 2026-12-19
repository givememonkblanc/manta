use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::executor::NodeExecutor;
use rustcode_protocol::{DeviceCapabilities, HubToNode, NodeToHub};

fn percent_encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Appends `?token=...` (or `&token=...`) to a Hub WebSocket URL when auth is enabled.
pub fn append_ws_token(url: &str, token: Option<&str>) -> String {
    match token.map(str::trim).filter(|s| !s.is_empty()) {
        Some(tok) if url.contains('?') => {
            format!("{url}&token={}", percent_encode_query_value(tok))
        }
        Some(tok) => format!("{url}?token={}", percent_encode_query_value(tok)),
        None => url.to_string(),
    }
}

/// Connects to the Hub over Reverse WebSocket, registers device capabilities,
/// and serves incoming screen/input/shell commands with automatic reconnect.
pub async fn run_node_client(
    hub_ws_url: String,
    capabilities: DeviceCapabilities,
    executor: Arc<dyn NodeExecutor>,
) -> Result<()> {
    let mut backoff_secs = 1u64;

    loop {
        match connect_once(&hub_ws_url, &capabilities, &executor).await {
            Ok(()) => {
                backoff_secs = 1;
            }
            Err(err) => {
                eprintln!(
                    "[rustcode-node:{}] connection error: {err:#} (retrying in {backoff_secs}s)",
                    capabilities.name
                );
            }
        }
        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
        backoff_secs = (backoff_secs * 2).min(15);
    }
}

/// Runs a single connection lifecycle until the WebSocket closes.
pub async fn connect_once(
    hub_ws_url: &str,
    capabilities: &DeviceCapabilities,
    executor: &Arc<dyn NodeExecutor>,
) -> Result<()> {
    let (ws_stream, _) = connect_async(hub_ws_url).await?;
    let (mut ws_write, mut ws_read) = ws_stream.split();

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<NodeToHub>();
    let _ = out_tx.send(NodeToHub::Register {
        capabilities: capabilities.clone(),
    });

    let mut writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if let Ok(text) = serde_json::to_string(&msg)
                && ws_write.send(WsMessage::Text(text.into())).await.is_err()
            {
                break;
            }
        }
    });

    let hb_tx = out_tx.clone();
    let hb_id = capabilities.node_id.clone();
    let heartbeat = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        loop {
            interval.tick().await;
            if hb_tx
                .send(NodeToHub::Heartbeat {
                    node_id: hb_id.clone(),
                })
                .is_err()
            {
                break;
            }
        }
    });

    loop {
        let frame = tokio::select! {
            _ = &mut writer => break,
            next = ws_read.next() => {
                match next {
                    Some(Ok(m)) => m,
                    _ => break,
                }
            }
        };
        if matches!(frame, WsMessage::Close(_)) {
            break;
        }
        let WsMessage::Text(text) = frame else {
            continue;
        };
        let Ok(hub_msg) = serde_json::from_str::<HubToNode>(&text) else {
            continue;
        };

        if let HubToNode::CommandRequest {
            request_id,
            command,
        } = hub_msg
        {
            let exec = Arc::clone(executor);
            let tx = out_tx.clone();
            tokio::spawn(async move {
                let result = exec.execute(command).await;
                let _ = tx.send(NodeToHub::CommandResponse { request_id, result });
            });
        }
    }

    heartbeat.abort();
    writer.abort();
    Ok(())
}

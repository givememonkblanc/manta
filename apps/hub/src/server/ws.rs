use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{Message as WsMsg, WebSocket, WebSocketUpgrade};
use axum::response::IntoResponse;
use futures_util::{SinkExt, StreamExt};
use rustcode_protocol::{HubToNode, NodeToHub};
use tokio::sync::{broadcast, mpsc};

use super::HubState;

const NODE_IDLE_TIMEOUT: Duration = Duration::from_secs(45);

pub async fn ws_node_handler(
    ws: WebSocketUpgrade,
    State(state): State<HubState>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_node_socket(socket, state))
}

pub async fn ws_ui_handler(
    ws: WebSocketUpgrade,
    State(state): State<HubState>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ui_socket(socket, state))
}

async fn handle_ui_socket(socket: WebSocket, state: HubState) {
    let (mut ws_write, mut ws_read) = socket.split();
    let mut rx = state.pool.subscribe_events();

    let writer = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if let Ok(text) = serde_json::to_string(&ev)
                        && ws_write.send(WsMsg::Text(text.into())).await.is_err()
                    {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Slow browser tab dropped intermediate frames; keep streaming live updates.
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    // Keep reading until browser disconnects or closes.
    while let Some(Ok(frame)) = ws_read.next().await {
        if matches!(frame, WsMsg::Close(_)) {
            break;
        }
    }
    writer.abort();
}

async fn handle_node_socket(socket: WebSocket, state: HubState) {
    let (mut ws_write, mut ws_read) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<HubToNode>();

    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if let Ok(text) = serde_json::to_string(&msg)
                && ws_write.send(WsMsg::Text(text.into())).await.is_err()
            {
                break;
            }
        }
    });

    let mut registered: Option<(String, u64)> = None;

    loop {
        let next_frame = match tokio::time::timeout(NODE_IDLE_TIMEOUT, ws_read.next()).await {
            Ok(Some(Ok(frame))) => frame,
            _ => break,
        };

        if matches!(next_frame, WsMsg::Close(_)) {
            break;
        }
        let WsMsg::Text(text) = next_frame else {
            continue;
        };
        let Ok(node_msg) = serde_json::from_str::<NodeToHub>(&text) else {
            continue;
        };

        match node_msg {
            NodeToHub::Register { capabilities } => {
                if let Some((prev_id, prev_gen)) = registered.take()
                    && prev_id != capabilities.node_id
                    && state.pool.unregister_node(&prev_id, prev_gen).await
                {
                    state.chat.evict_device(&prev_id).await;
                }
                let (id, conn_gen) = state.pool.register_node(capabilities, tx.clone()).await;
                registered = Some((id.clone(), conn_gen));
                let _ = tx.send(HubToNode::Registered { node_id: id });
            }
            NodeToHub::Heartbeat { .. } => {}
            NodeToHub::CommandResponse { request_id, result } => {
                state.pool.resolve_response(&request_id, result).await;
            }
        }
    }

    if let Some((id, conn_gen)) = registered
        && state.pool.unregister_node(&id, conn_gen).await
    {
        state.chat.evict_device(&id).await;
    }
    writer.abort();
}

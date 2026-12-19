use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Result, bail};
use base64::Engine as _;
use rustcode_protocol::{
    DeviceCapabilities, DeviceView, HubToNode, HubUiEvent, NodeCommand, NodeCommandResult,
};
use rustcode_tools::shell::detect_catastrophic_command;
use tokio::sync::{Mutex, RwLock, broadcast, mpsc, oneshot};

struct ConnectedNode {
    conn_gen: u64,
    capabilities: DeviceCapabilities,
    tx: mpsc::UnboundedSender<HubToNode>,
    leased_by: Option<String>,
    needs_help: Option<String>,
    screen_version: u64,
    last_screenshot_bytes: Option<Vec<u8>>,
    last_screenshot_mime: Option<String>,
}

struct PendingCommand {
    node_id: String,
    tx: oneshot::Sender<NodeCommandResult>,
}

/// Central registry, exclusive-lease manager, and live UI event bus for all connected remote devices.
#[derive(Clone)]
pub struct DevicePool {
    nodes: Arc<RwLock<HashMap<String, ConnectedNode>>>,
    pending: Arc<Mutex<HashMap<String, PendingCommand>>>,
    events: broadcast::Sender<HubUiEvent>,
    next_gen: Arc<AtomicU64>,
}

impl Default for DevicePool {
    fn default() -> Self {
        Self::new()
    }
}

impl DevicePool {
    pub fn new() -> Self {
        let (events, _) = broadcast::channel(128);
        Self {
            nodes: Arc::new(RwLock::new(HashMap::new())),
            pending: Arc::new(Mutex::new(HashMap::new())),
            events,
            next_gen: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<HubUiEvent> {
        self.events.subscribe()
    }

    pub fn emit_event(&self, event: HubUiEvent) {
        let _ = self.events.send(event);
    }

    pub async fn register_node(
        &self,
        capabilities: DeviceCapabilities,
        tx: mpsc::UnboundedSender<HubToNode>,
    ) -> (String, u64) {
        let id = capabilities.node_id.clone();
        let conn_gen = self.next_gen.fetch_add(1, Ordering::SeqCst);
        let mut map = self.nodes.write().await;
        map.insert(
            id.clone(),
            ConnectedNode {
                conn_gen,
                capabilities,
                tx,
                leased_by: None,
                needs_help: None,
                screen_version: 0,
                last_screenshot_bytes: None,
                last_screenshot_mime: None,
            },
        );
        drop(map);
        self.emit_event(HubUiEvent::DevicesChanged);
        (id, conn_gen)
    }

    pub async fn unregister_node(&self, node_id: &str, conn_gen: u64) {
        let removed = {
            let mut map = self.nodes.write().await;
            if map.get(node_id).map(|n| n.conn_gen) == Some(conn_gen) {
                map.remove(node_id).is_some()
            } else {
                false
            }
        };
        if removed {
            // Immediately fail any in-flight commands waiting on this disconnected node.
            let mut pend = self.pending.lock().await;
            pend.retain(|_, entry| entry.node_id != node_id);
            drop(pend);
            self.emit_event(HubUiEvent::DevicesChanged);
        }
    }

    /// Returns lightweight device metadata without bulky base64 screen blobs.
    /// Screenshots are served in binary via `GET /api/devices/{id}/screen`.
    pub async fn list_devices(&self) -> Vec<DeviceView> {
        let map = self.nodes.read().await;
        let mut list: Vec<DeviceView> = map.values().map(node_to_view).collect();
        list.sort_by(|a, b| a.capabilities.name.cmp(&b.capabilities.name));
        list
    }

    /// Returns the latest raw screenshot bytes, MIME type, and monotonic screen version.
    pub async fn latest_screenshot(&self, query: &str) -> Option<(Vec<u8>, String, u64)> {
        let node_id = self.find_node_id(query).await?;
        let map = self.nodes.read().await;
        let node = map.get(&node_id)?;
        Some((
            node.last_screenshot_bytes.clone()?,
            node.last_screenshot_mime.clone()?,
            node.screen_version,
        ))
    }

    /// Resolves a device by exact `node_id`, exact `name`, or matching tag.
    pub async fn find_node_id(&self, query: &str) -> Option<String> {
        let map = self.nodes.read().await;
        if map.contains_key(query) {
            return Some(query.to_string());
        }
        let lower = query.to_ascii_lowercase();
        if let Some((id, _)) = map
            .iter()
            .find(|(_, n)| n.capabilities.name.eq_ignore_ascii_case(&lower))
        {
            return Some(id.clone());
        }
        // Prefer an unleased device matching the tag, then fall back to any matching device
        // so subsequent commands/release by tag still resolve.
        if let Some((id, _)) = map.iter().find(|(_, n)| {
            n.leased_by.is_none()
                && n.capabilities
                    .tags
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case(&lower))
        }) {
            return Some(id.clone());
        }
        map.iter()
            .find(|(_, n)| {
                n.capabilities
                    .tags
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case(&lower))
            })
            .map(|(id, _)| id.clone())
    }

    /// Exclusively leases a device to `owner` (preventing concurrent mouse/keyboard fights).
    pub async fn claim_device(&self, query: &str, owner: &str) -> Result<DeviceView> {
        let Some(node_id) = self.find_node_id(query).await else {
            bail!("No online device matching '{query}'");
        };

        let mut map = self.nodes.write().await;
        let Some(node) = map.get_mut(&node_id) else {
            bail!("Device '{node_id}' disconnected");
        };

        if let Some(current) = &node.leased_by
            && current != owner
        {
            bail!(
                "Device '{}' is currently leased by '{}'",
                node.capabilities.name,
                current
            );
        }

        node.leased_by = Some(owner.to_string());
        let view = node_to_view(node);
        drop(map);
        self.emit_event(HubUiEvent::DevicesChanged);
        Ok(view)
    }

    pub async fn release_device(&self, query: &str, owner: Option<&str>) -> Result<String> {
        let Some(node_id) = self.find_node_id(query).await else {
            bail!("No online device matching '{query}'");
        };
        let mut map = self.nodes.write().await;
        let Some(node) = map.get_mut(&node_id) else {
            bail!("Device '{node_id}' disconnected");
        };
        if let (Some(req_owner), Some(cur)) = (owner, &node.leased_by)
            && req_owner != cur
        {
            bail!(
                "Cannot release '{}': leased by '{}', not '{}'",
                node.capabilities.name,
                cur,
                req_owner
            );
        }
        node.leased_by = None;
        let name = node.capabilities.name.clone();
        drop(map);
        self.emit_event(HubUiEvent::DevicesChanged);
        Ok(name)
    }

    /// Flags a device as needing human intervention (e.g. login, 2FA, approval) in the Control Room.
    pub async fn request_human_help(&self, query: &str, reason: &str) -> Result<String> {
        let Some(node_id) = self.find_node_id(query).await else {
            bail!("No online device matching '{query}'");
        };
        let mut map = self.nodes.write().await;
        let Some(node) = map.get_mut(&node_id) else {
            bail!("Device '{node_id}' disconnected");
        };
        node.needs_help = Some(reason.to_string());
        let name = node.capabilities.name.clone();
        drop(map);
        self.emit_event(HubUiEvent::HumanHelpRequested {
            node_id,
            name: name.clone(),
            reason: reason.to_string(),
        });
        self.emit_event(HubUiEvent::DevicesChanged);
        Ok(name)
    }

    /// Clears a human-help alert once the operator has intervened on the device screen.
    pub async fn resolve_human_help(&self, query: &str) -> Result<String> {
        let Some(node_id) = self.find_node_id(query).await else {
            bail!("No online device matching '{query}'");
        };
        let mut map = self.nodes.write().await;
        let Some(node) = map.get_mut(&node_id) else {
            bail!("Device '{node_id}' disconnected");
        };
        node.needs_help = None;
        let name = node.capabilities.name.clone();
        drop(map);
        self.emit_event(HubUiEvent::HumanHelpResolved {
            node_id,
            name: name.clone(),
        });
        self.emit_event(HubUiEvent::DevicesChanged);
        Ok(name)
    }

    pub async fn resolve_response(&self, request_id: &str, result: NodeCommandResult) {
        if let Some(entry) = self.pending.lock().await.remove(request_id) {
            let _ = entry.tx.send(result);
        }
    }

    /// Sends a command to the target device node and awaits its result.
    pub async fn send_command(
        &self,
        query: &str,
        mut command: NodeCommand,
    ) -> Result<NodeCommandResult> {
        if let NodeCommand::Shell {
            command: cmd,
            timeout_secs,
        } = &mut command
        {
            if let Some(reason) = detect_catastrophic_command(cmd) {
                bail!("Blocked catastrophic remote shell command ({reason}): {cmd}");
            }
            *timeout_secs = (*timeout_secs).clamp(1, 180);
        }

        let Some(node_id) = self.find_node_id(query).await else {
            bail!("No online device matching '{query}'");
        };

        let tx = {
            let map = self.nodes.read().await;
            let Some(node) = map.get(&node_id) else {
                bail!("Device '{node_id}' disconnected");
            };
            node.tx.clone()
        };

        let wait_secs = match &command {
            NodeCommand::Shell { timeout_secs, .. } => (*timeout_secs).clamp(1, 180) + 5,
            _ => 30,
        };

        let request_id = format!("req_{}", uuid::Uuid::new_v4().simple());
        let (resp_tx, resp_rx) = oneshot::channel();
        self.pending.lock().await.insert(
            request_id.clone(),
            PendingCommand {
                node_id: node_id.clone(),
                tx: resp_tx,
            },
        );

        if tx
            .send(HubToNode::CommandRequest {
                request_id: request_id.clone(),
                command,
            })
            .is_err()
        {
            self.pending.lock().await.remove(&request_id);
            bail!("Device '{node_id}' channel closed");
        }

        let result = match tokio::time::timeout(Duration::from_secs(wait_secs), resp_rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => bail!("Device '{node_id}' disconnected before responding"),
            Err(_) => {
                self.pending.lock().await.remove(&request_id);
                bail!("Device '{node_id}' command timed out after {wait_secs}s");
            }
        };

        if let (Some(img_b64), Some(mime)) = (&result.image_base64, &result.image_mime)
            && let Ok(raw_bytes) = base64::engine::general_purpose::STANDARD.decode(img_b64)
        {
            let mut updated: Option<(String, u64)> = None;
            if let Some(node) = self.nodes.write().await.get_mut(&node_id) {
                node.screen_version = node.screen_version.saturating_add(1);
                node.last_screenshot_bytes = Some(raw_bytes);
                node.last_screenshot_mime = Some(mime.clone());
                updated = Some((node.capabilities.name.clone(), node.screen_version));
            }
            if let Some((name, version)) = updated {
                self.emit_event(HubUiEvent::ScreenUpdated {
                    node_id,
                    name,
                    version,
                });
            }
        }

        Ok(result)
    }
}

fn node_to_view(node: &ConnectedNode) -> DeviceView {
    DeviceView {
        capabilities: node.capabilities.clone(),
        online: true,
        leased_by: node.leased_by.clone(),
        screen_version: node.screen_version,
        needs_help: node.needs_help.clone(),
        last_screenshot_base64: None,
        last_screenshot_mime: node.last_screenshot_mime.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn send_command_blocks_catastrophic_shell_for_all_callers() {
        let pool = DevicePool::new();
        let err = pool
            .send_command(
                "any-pc",
                NodeCommand::Shell {
                    command: "rm -rf /".into(),
                    timeout_secs: 10,
                },
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Blocked catastrophic"));
    }
}

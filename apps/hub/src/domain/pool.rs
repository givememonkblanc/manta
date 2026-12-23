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
use tokio::sync::{Mutex, RwLock, broadcast, mpsc, oneshot, watch};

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
    conn_gen: u64,
    tx: oneshot::Sender<NodeCommandResult>,
}

/// Central registry, exclusive-lease manager, and live UI event bus for all connected remote devices.
#[derive(Clone)]
pub struct DevicePool {
    nodes: Arc<RwLock<HashMap<String, ConnectedNode>>>,
    pending: Arc<Mutex<HashMap<String, PendingCommand>>>,
    events: broadcast::Sender<HubUiEvent>,
    next_gen: Arc<AtomicU64>,
    registrations: watch::Sender<()>,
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
            registrations: watch::Sender::new(()),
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
        let previous = map.insert(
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
        if let Some(old) = previous {
            self.pending
                .lock()
                .await
                .retain(|_, p| p.conn_gen != old.conn_gen);
        }
        drop(map);
        self.emit_event(HubUiEvent::DevicesChanged);
        self.registrations.send_replace(());
        (id, conn_gen)
    }

    pub async fn unregister_node(&self, node_id: &str, conn_gen: u64) -> bool {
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
            pend.retain(|_, entry| entry.conn_gen != conn_gen);
            drop(pend);
            self.emit_event(HubUiEvent::DevicesChanged);
        }
        removed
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
        resolve_node_id(&map, query)
    }

    /// Exclusively leases a device to `owner` (preventing concurrent mouse/keyboard fights).
    pub async fn claim_device(&self, query: &str, owner: &str) -> Result<DeviceView> {
        anyhow::ensure!(!owner.starts_with("native-turn-"), "Reserved chat lease");
        self.claim(query, owner, true).await
    }

    pub(crate) async fn claim_chat_turn(&self, query: &str, owner: &str) -> Result<DeviceView> {
        self.claim(query, owner, false).await
    }

    async fn claim(&self, query: &str, owner: &str, allow_current: bool) -> Result<DeviceView> {
        anyhow::ensure!(!owner.trim().is_empty(), "Missing device lease owner");
        let mut map = self.nodes.write().await;
        let node_id = resolve_node_id(&map, query)
            .ok_or_else(|| anyhow::anyhow!("No online device matching '{query}'"))?;
        let node = map.get_mut(&node_id).expect("resolved under write lock");

        if let Some(current) = &node.leased_by
            && (!allow_current || current != owner)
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
        if let Some(cur) = &node.leased_by
            && owner != Some(cur.as_str())
        {
            bail!(
                "Cannot release '{}': leased by '{}', not '{}'",
                node.capabilities.name,
                cur,
                owner.unwrap_or("unspecified")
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
        command: NodeCommand,
    ) -> Result<NodeCommandResult> {
        self.send_as(query, command, None).await
    }

    pub(crate) async fn send_as(
        &self,
        query: &str,
        mut command: NodeCommand,
        owner: Option<&str>,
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

        let wait_secs = match &command {
            NodeCommand::Shell { timeout_secs, .. } => *timeout_secs + 5,
            _ => 30,
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(wait_secs);
        let mut registrations = self.registrations.subscribe();
        let mut previous = None;
        let (result, generation) = loop {
            let nodes = self.nodes.read().await;
            let node = nodes.get(&node_id);
            if previous.is_some() && node.is_none_or(|n| Some(n.conn_gen) == previous) {
                drop(nodes);
                if tokio::time::Instant::now() >= deadline {
                    bail!("Device '{node_id}' did not reconnect before the command deadline");
                }
                match tokio::time::timeout_at(deadline, registrations.changed()).await {
                    Ok(Ok(())) => continue,
                    _ => bail!("Device '{node_id}' did not reconnect before the command deadline"),
                }
            }
            let Some(node) = node else {
                bail!("Device '{node_id}' disconnected");
            };
            if owner.is_some_and(|id| id.starts_with("native-turn-")) {
                anyhow::ensure!(
                    node.leased_by.as_deref() == owner,
                    "Chat device changed or lease expired"
                );
            }
            if !matches!(command, NodeCommand::Screenshot)
                && let Some(lease) = &node.leased_by
                && Some(lease.as_str()) != owner
            {
                bail!("Device '{node_id}' is leased by '{lease}'");
            }
            let generation = node.conn_gen;
            let request_id = format!("req_{}", uuid::Uuid::new_v4().simple());
            let (tx, rx) = oneshot::channel();
            let mut pending = self.pending.lock().await;
            pending.insert(
                request_id.clone(),
                PendingCommand {
                    conn_gen: generation,
                    tx,
                },
            );
            if node
                .tx
                .send(HubToNode::CommandRequest {
                    request_id: request_id.clone(),
                    command: command.clone(),
                })
                .is_err()
            {
                pending.remove(&request_id);
            }
            drop(pending);
            drop(nodes);

            match tokio::time::timeout_at(deadline, rx).await {
                Ok(Ok(result)) => break (result, generation),
                // A screenshot can be reacquired. Input and shell may already have taken effect.
                Ok(Err(_)) if previous.is_none() && matches!(command, NodeCommand::Screenshot) => {
                    previous = Some(generation);
                }
                Ok(Err(_)) => {
                    bail!("Device '{node_id}' disconnected before responding; outcome unknown")
                }
                Err(_) => {
                    self.pending.lock().await.remove(&request_id);
                    bail!("Device '{node_id}' command timed out after {wait_secs}s");
                }
            }
        };

        if let (Some(img_b64), Some(mime)) = (&result.image_base64, &result.image_mime)
            && let Ok(raw_bytes) = base64::engine::general_purpose::STANDARD.decode(img_b64)
        {
            let mut updated: Option<(String, u64)> = None;
            if let Some(node) = self.nodes.write().await.get_mut(&node_id)
                && node.conn_gen == generation
            {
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

fn resolve_node_id(map: &HashMap<String, ConnectedNode>, query: &str) -> Option<String> {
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

    async fn connect(pool: &DevicePool, id: &str) -> (u64, mpsc::UnboundedReceiver<HubToNode>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let capabilities = DeviceCapabilities {
            node_id: id.into(),
            name: id.into(),
            kind: rustcode_protocol::DeviceKind::Virtual,
            os: "test".into(),
            arch: "test".into(),
            tags: vec!["worker".into()],
            screen_width: 1,
            screen_height: 1,
            has_screen: true,
            has_shell: true,
        };
        let (_, generation) = pool.register_node(capabilities, tx).await;
        (generation, rx)
    }

    #[tokio::test]
    async fn claim_and_dispatch_enforce_the_lease_under_the_same_node_lock() {
        let pool = DevicePool::new();
        let (_, mut inbox) = connect(&pool, "pc").await;
        pool.claim_chat_turn("pc", "agent").await.unwrap();
        assert!(pool.claim_chat_turn("pc", "agent").await.is_err());
        assert!(pool.claim_chat_turn("pc", "different").await.is_err());
        let command = NodeCommand::TypeText {
            text: "hello".into(),
        };
        assert!(
            pool.send_as("pc", command.clone(), Some("other"))
                .await
                .is_err()
        );
        assert!(pool.send_command("pc", command.clone()).await.is_err());
        assert!(inbox.try_recv().is_err());
        assert!(pool.release_device("pc", None).await.is_err());
        let respond = async {
            let HubToNode::CommandRequest { request_id, .. } = inbox.recv().await.unwrap() else {
                panic!("expected command");
            };
            pool.resolve_response(
                &request_id,
                NodeCommandResult {
                    ok: true,
                    output: String::new(),
                    image_base64: None,
                    image_mime: None,
                },
            )
            .await;
        };
        let (result, ()) = tokio::join!(pool.send_as("pc", command, Some("agent")), respond);
        assert!(result.unwrap().ok);
        pool.release_device("pc", Some("agent")).await.unwrap();
    }

    #[tokio::test]
    async fn chat_lease_cannot_follow_a_reconnect_or_switch_devices() {
        let pool = DevicePool::new();
        let (_, mut other) = connect(&pool, "other").await;
        let (_, _first) = connect(&pool, "pc").await;
        let owner = "native-turn-test";
        pool.claim_chat_turn("pc", owner).await.unwrap();
        let command = NodeCommand::TypeText {
            text: "stale".into(),
        };
        assert!(
            pool.send_as("other", command.clone(), Some(owner))
                .await
                .is_err()
        );
        let (_, mut new) = connect(&pool, "pc").await;
        assert!(pool.send_as("pc", command, Some(owner)).await.is_err());
        assert!(pool.claim_device("pc", owner).await.is_err());
        assert!(other.try_recv().is_err() && new.try_recv().is_err());
    }

    #[tokio::test]
    async fn concurrent_claims_use_all_four_matching_nodes() {
        let pool = DevicePool::new();
        for i in 0..4 {
            connect(&pool, &format!("pc-{i}")).await;
        }
        // Queue all claims before allowing a write. Selection and lease must be atomic.
        let lock = pool.nodes.read().await;
        let claims: Vec<_> = (0..4)
            .map(|i| {
                let pool = pool.clone();
                tokio::spawn(
                    async move { pool.claim_device("worker", &format!("agent-{i}")).await },
                )
            })
            .collect();
        tokio::task::yield_now().await;
        drop(lock);
        let mut ids = std::collections::HashSet::new();
        for claim in claims {
            assert!(ids.insert(claim.await.unwrap().unwrap().capabilities.node_id));
        }
    }

    #[tokio::test]
    async fn screenshots_recover_on_reconnect_without_replaying_input() {
        let pool = DevicePool::new();
        let (mut generation, mut rx) = connect(&pool, "pc").await;
        tokio::time::timeout(Duration::from_secs(5), async {
            for i in 0..100 {
                let screenshot = pool.send_command("pc", NodeCommand::Screenshot);
                let input = pool.send_command(
                    "pc",
                    NodeCommand::TypeText {
                        text: "once".into(),
                    },
                );
                let disconnect = async {
                    for _ in 0..2 {
                        assert!(matches!(
                            rx.recv().await,
                            Some(HubToNode::CommandRequest { .. })
                        ));
                    }
                    let old_generation = generation;
                    if i % 2 == 0 {
                        assert!(pool.unregister_node("pc", old_generation).await);
                        tokio::task::yield_now().await;
                    }
                    (generation, rx) = connect(&pool, "pc").await;
                    assert!(!pool.unregister_node("pc", old_generation).await);
                    let Some(HubToNode::CommandRequest {
                        request_id,
                        command: NodeCommand::Screenshot,
                    }) = rx.recv().await
                    else {
                        panic!("only the screenshot should be retried");
                    };
                    pool.resolve_response(
                        &request_id,
                        NodeCommandResult {
                            ok: true,
                            output: "new screen".into(),
                            image_base64: None,
                            image_mime: None,
                        },
                    )
                    .await;
                };
                let (shot, input, ()) = tokio::join!(screenshot, input, disconnect);
                assert_eq!(shot.unwrap().output, "new screen");
                assert!(input.unwrap_err().to_string().contains("outcome unknown"));
                assert!(matches!(
                    rx.try_recv(),
                    Err(mpsc::error::TryRecvError::Empty)
                ));
                assert!(pool.pending.lock().await.is_empty());
            }
        })
        .await
        .expect("recovery must not wait for command timeout");
    }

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

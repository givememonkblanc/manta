use std::path::PathBuf;

use anyhow::Result;

use crate::agent::Agent;
use crate::config::PermissionAction;
use crate::types::{ExpectedFile, Message, Role, ToolCall, ToolResult};

#[derive(Debug, Clone)]
pub(super) struct TurnSnapshot {
    pub turn_id: String,
    pub history_len_before: usize,
    pub replay_from: usize,
    pub completed_mutations: usize,
    pub recovered_call: Option<(ToolCall, ToolResult)>,
    pub user_prompt: String,
    pub has_file_checkpoint: bool,
}

#[derive(Debug, Clone)]
pub struct UndoOutcome {
    pub restored_files: Vec<PathBuf>,
    pub reverted_prompt: String,
    pub reverted_messages: usize,
}

impl Agent {
    pub(super) async fn claim_session(&mut self) -> Result<crate::storage::SessionLease> {
        let Some(store) = &self.session_store else {
            return Ok(Box::new(()));
        };
        let (lease, ledger) = store
            .claim(
                &self.session_id,
                &self.context.workspace_root.to_string_lossy(),
                &self.history,
            )
            .await?;
        if let Some(ledger) = ledger {
            self.ledger = ledger;
        }
        Ok(lease)
    }

    pub fn execution_ledger(&self) -> &crate::ExecutionLedger {
        &self.ledger
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn set_session_id(&mut self, id: impl Into<String>) {
        self.session_id = id.into();
    }

    pub fn history(&self) -> &[Message] {
        &self.history
    }

    pub fn set_history(&mut self, history: Vec<Message>) {
        self.ledger = Default::default();
        self.history = history;
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    pub fn clear_history(&mut self) {
        self.ledger = Default::default();
        self.history.clear();
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.session_id = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    }

    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    pub fn checkpoint_count(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_count(&self) -> usize {
        self.redo_stack.len()
    }

    /// Forks the current conversation into a brand-new session ID (`/fork`) and persists it.
    pub async fn fork_session(&mut self) -> String {
        let new_id = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        self.session_id = new_id.clone();
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.persist_session().await;
        new_id
    }

    /// Synchronously reverts both the last conversation turn and any file edits (`/undo`).
    pub async fn undo_last_turn(&mut self) -> Result<Option<UndoOutcome>> {
        let _lease = self.claim_session().await?;
        let Some(snap) = self.undo_stack.last().cloned() else {
            return Ok(None);
        };

        let mut restored_files = Vec::new();
        if snap.has_file_checkpoint
            && let Some(store) = &self.checkpoint_store
        {
            restored_files = store.restore_turn(&snap.turn_id).await?;
        }

        // Only mutate stacks and history once on-disk restore has succeeded.
        self.undo_stack.pop();
        let cut = snap.history_len_before.min(self.history.len());
        let removed: Vec<Message> = self.history.split_off(cut);
        let reverted_messages = removed.len();
        self.redo_stack.push((snap.clone(), removed));
        self.ledger.outcome = crate::RunOutcome::Incomplete;
        self.ledger = self.ledger.snapshot(&self.history);
        self.persist_session_including_empty().await?;

        Ok(Some(UndoOutcome {
            restored_files,
            reverted_prompt: snap.user_prompt,
            reverted_messages,
        }))
    }

    /// Re-applies the conversation messages from the last `/undo` (`/redo`).
    /// Note: on-disk file edits restored by `/undo` are not automatically re-applied.
    pub async fn redo_last_turn(&mut self) -> Option<usize> {
        let _lease = self.claim_session().await.ok()?;
        let (mut snap, messages) = self.redo_stack.pop()?;
        let count = messages.len();
        snap.has_file_checkpoint = false;
        self.history.extend(messages);
        self.undo_stack.push(snap);
        self.persist_session().await;
        Some(count)
    }

    pub(super) async fn persist_session(&self) {
        if self.history.is_empty() {
            return;
        }
        let _ = self.persist_session_including_empty().await;
    }

    pub(super) async fn persist_session_including_empty(&self) -> Result<()> {
        self.persist_history(&self.history).await
    }

    /// A restart sees a valid tool group, ending at the operation about to run.
    /// Later calls in the provider batch have not been dispatched yet.
    pub(super) async fn save_mutation_intent(
        &self,
        call: &ToolCall,
        expected_file: Option<ExpectedFile>,
    ) -> Result<()> {
        let mut snapshot = self.history.clone();
        let group = snapshot
            .iter()
            .rposition(|m| m.role == Role::Assistant)
            .ok_or_else(|| anyhow::anyhow!("Missing assistant tool group"))?;
        let completed = snapshot.len() - group - 1;
        anyhow::ensure!(
            snapshot[group].tool_calls.get(completed) == Some(call),
            "Tool result is out of sequence"
        );
        snapshot[group].tool_calls.truncate(completed + 1);
        let mut pending = Message::tool(ToolResult {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            output: UNCERTAIN_MUTATION.into(),
            is_error: true,
            exit_code: None,
            images: Vec::new(),
        });
        pending.uncertain_mutations.push(call.clone());
        pending.expected_file = expected_file;
        snapshot.push(pending);
        self.persist_history(&snapshot).await
    }

    pub(super) fn can_verify_file(&self, call: &ToolCall) -> bool {
        let allowed = |path: &str| {
            !matches!(
                self.config
                    .permission_policy
                    .evaluate("read_file", &serde_json::json!({"path": path})),
                Some(PermissionAction::Ask | PermissionAction::Deny)
            )
        };
        let Some(tool) = self.tools.get(&call.name) else {
            return false;
        };
        let targets = tool.target_paths(&call.arguments, &self.context);
        targets.len() == 1
            && allowed(&targets[0].to_string_lossy())
            && ["path", "commit_receipt"]
                .iter()
                .filter_map(|key| call.arguments.get(key)?.as_str())
                .all(allowed)
    }

    /// Reconcile the interrupted final call before the provider chooses its next action.
    pub(super) async fn reconcile_last_file(&mut self) -> Option<usize> {
        let message = self.history.last()?;
        let expected = message.expected_file.as_ref()?;
        let [call] = message.uncertain_mutations.as_slice() else {
            return None;
        };
        let result = message.tool_result.as_ref()?;
        if !result.is_error || result.tool_call_id != call.id || result.tool_name != call.name {
            return None;
        }
        let group = self
            .history
            .iter()
            .rposition(|m| m.role == Role::Assistant)?;
        if self.history[group].tool_calls.last()? != call || !self.can_verify_file(call) {
            return None;
        }
        let tool = self.tools.get(&call.name)?;
        if (tool.risk_level() == crate::tool::RiskLevel::Write
            && !self.post_edit_listeners.is_empty())
            || !self.config.mode.allows_risk(tool.risk_level())
            || matches!(
                self.config
                    .permission_policy
                    .evaluate(&call.name, &call.arguments),
                Some(PermissionAction::Deny | PermissionAction::Ask)
            )
        {
            return None;
        }
        let paths = tool.target_paths(&call.arguments, &self.context);
        let [path] = paths.as_slice() else {
            return None;
        };
        if path != &expected.path || !matches_expected_file(path, expected).await {
            return None;
        }
        let mut confirmed = result.clone();
        confirmed.is_error = false;
        confirmed.output = format!(
            "Verified the recorded postcondition for {} after interruption: {} ({} bytes).",
            call.name,
            path.display(),
            expected.length
        );
        *self.history.last_mut()? = Message::tool(confirmed);
        Some(group)
    }

    async fn persist_history(&self, history: &[Message]) -> Result<()> {
        let Some(store) = &self.session_store else {
            return Ok(());
        };
        let title = history
            .iter()
            .find(|m| m.role == Role::User)
            .map(|m| {
                let first_line = m.content.lines().next().unwrap_or("Untitled").trim();
                if first_line.len() > 60 {
                    format!("{}...", &first_line[..first_line.floor_char_boundary(60)])
                } else {
                    first_line.to_string()
                }
            })
            .unwrap_or_else(|| "Untitled".to_string());

        let ws = self.context.workspace_root.display().to_string();
        store
            .save_snapshot(
                &self.session_id,
                &ws,
                &title,
                history,
                &self.ledger.snapshot(history),
            )
            .await
    }
}

pub(super) const UNCERTAIN_MUTATION: &str = "The tool was interrupted before its outcome was recorded. Verify the external state before attempting the operation again.";

async fn matches_expected_file(path: &std::path::Path, expected: &ExpectedFile) -> bool {
    use tokio::io::AsyncReadExt;
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return false;
    };
    if !meta.is_file() || meta.len() != expected.length {
        return false;
    }
    let Ok(file) = tokio::fs::File::open(path).await else {
        return false;
    };
    let mut reader = file.take(expected.length.saturating_add(1));
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0u8; 8192];
    let mut total = 0u64;
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => return total == expected.length && hash.finish().as_ref() == expected.sha256,
            Ok(count) => {
                hash.update(&buf[..count]);
                total += count as u64;
            }
            Err(_) => return false,
        }
    }
}

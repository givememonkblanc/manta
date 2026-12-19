use std::path::PathBuf;

use anyhow::Result;

use crate::agent::Agent;
use crate::types::{Message, Role};

#[derive(Debug, Clone)]
pub(super) struct TurnSnapshot {
    pub turn_id: String,
    pub history_len_before: usize,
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
        self.history = history;
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    pub fn clear_history(&mut self) {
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
        self.persist_session_including_empty().await;

        Ok(Some(UndoOutcome {
            restored_files,
            reverted_prompt: snap.user_prompt,
            reverted_messages,
        }))
    }

    /// Re-applies the conversation messages from the last `/undo` (`/redo`).
    /// Note: on-disk file edits restored by `/undo` are not automatically re-applied.
    pub async fn redo_last_turn(&mut self) -> Option<usize> {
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
        self.persist_session_including_empty().await;
    }

    async fn persist_session_including_empty(&self) {
        let Some(store) = &self.session_store else {
            return;
        };
        let title = self
            .history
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
        let _ = store
            .save_session(&self.session_id, &ws, &title, &self.history)
            .await;
    }
}

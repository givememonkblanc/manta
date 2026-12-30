use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{ExecutionLedger, types::Message};

pub type SessionLease = Box<dyn Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub workspace: String,
    pub title: String,
    pub message_count: usize,
    pub updated_at_epoch_secs: u64,
}

/// Persistence trait implemented by `rustcode-storage` (SQLite / JSONL).
#[async_trait]
pub trait SessionStore: Send + Sync {
    async fn claim(
        &self,
        _id: &str,
        _workspace: &str,
        _history: &[Message],
    ) -> Result<(SessionLease, Option<ExecutionLedger>)> {
        Ok((Box::new(()), None))
    }

    async fn save_snapshot(
        &self,
        id: &str,
        workspace: &str,
        title: &str,
        messages: &[Message],
        _ledger: &ExecutionLedger,
    ) -> Result<()> {
        self.save_session(id, workspace, title, messages).await
    }

    async fn save_session(
        &self,
        session_id: &str,
        workspace: &str,
        title: &str,
        messages: &[Message],
    ) -> Result<()>;

    /// Keep messages that compaction is about to remove. Returns where they were saved.
    async fn archive_messages(
        &self,
        _session_id: &str,
        _messages: &[Message],
    ) -> Result<Option<std::path::PathBuf>> {
        Ok(None)
    }

    async fn load_session(&self, session_id: &str) -> Result<Option<Vec<Message>>>;

    async fn list_sessions(&self, workspace: Option<&str>) -> Result<Vec<SessionSummary>>;
}

/// File checkpoint trait for `/undo` snapshots before destructive edits.
#[async_trait]
pub trait CheckpointStore: Send + Sync {
    async fn capture_file(&self, turn_id: &str, path: &std::path::Path) -> Result<()>;
    async fn restore_turn(&self, turn_id: &str) -> Result<Vec<std::path::PathBuf>>;
}

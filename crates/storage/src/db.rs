use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use rustcode_core::{Message, SessionStore, SessionSummary};
use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSession {
    id: String,
    workspace: String,
    title: String,
    updated_at_epoch_secs: u64,
    messages: Vec<Message>,
}

fn validate_session_id(session_id: &str) -> Result<()> {
    if session_id.is_empty()
        || session_id == "index"
        || !session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        bail!("Invalid session_id '{session_id}'");
    }
    Ok(())
}

async fn atomic_write_file(path: &PathBuf, payload: &str) -> Result<()> {
    let parent = path
        .parent()
        .context("Target path has no parent directory")?;
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp_path = parent.join(format!(
        ".{file_name}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));

    let mut file = fs::File::create(&tmp_path)
        .await
        .with_context(|| format!("Failed to create temp file '{}'", tmp_path.display()))?;
    file.write_all(payload.as_bytes())
        .await
        .with_context(|| format!("Failed to write temp file '{}'", tmp_path.display()))?;
    file.sync_all()
        .await
        .with_context(|| format!("Failed to fsync temp file '{}'", tmp_path.display()))?;
    drop(file);

    fs::rename(&tmp_path, path)
        .await
        .with_context(|| format!("Failed to commit '{}'", path.display()))?;
    Ok(())
}

/// Persistent session store with atomic writes and an `O(1)` metadata index (`index.json`).
pub struct FileSessionStore {
    root_dir: PathBuf,
}

impl FileSessionStore {
    pub fn new(root_dir: PathBuf) -> Self {
        Self { root_dir }
    }

    fn session_path(&self, session_id: &str) -> Result<PathBuf> {
        validate_session_id(session_id)?;
        Ok(self.root_dir.join(format!("{session_id}.json")))
    }

    fn index_path(&self) -> PathBuf {
        self.root_dir.join("index.json")
    }

    async fn read_or_rebuild_index(&self) -> Result<HashMap<String, SessionSummary>> {
        let idx_path = self.index_path();
        if idx_path.exists()
            && let Ok(raw) = fs::read_to_string(&idx_path).await
            && let Ok(map) = serde_json::from_str::<HashMap<String, SessionSummary>>(&raw)
        {
            return Ok(map);
        }

        // One-time rebuild from existing session JSON files.
        let mut map = HashMap::new();
        if !self.root_dir.exists() {
            return Ok(map);
        }
        let mut entries = fs::read_dir(&self.root_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.file_name().and_then(|n| n.to_str()) == Some("index.json") {
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path).await else {
                continue;
            };
            let Ok(parsed) = serde_json::from_str::<StoredSession>(&raw) else {
                continue;
            };
            if validate_session_id(&parsed.id).is_err() {
                continue;
            }
            map.insert(
                parsed.id.clone(),
                SessionSummary {
                    id: parsed.id,
                    workspace: parsed.workspace,
                    title: parsed.title,
                    message_count: parsed.messages.len(),
                    updated_at_epoch_secs: parsed.updated_at_epoch_secs,
                },
            );
        }

        if !map.is_empty() {
            let _ = self.write_index(&map).await;
        }
        Ok(map)
    }

    async fn write_index(&self, map: &HashMap<String, SessionSummary>) -> Result<()> {
        fs::create_dir_all(&self.root_dir).await?;
        let idx_path = self.index_path();
        let payload = serde_json::to_string_pretty(map)?;
        atomic_write_file(&idx_path, &payload).await
    }
}

#[async_trait]
impl SessionStore for FileSessionStore {
    async fn save_session(
        &self,
        session_id: &str,
        workspace: &str,
        title: &str,
        messages: &[Message],
    ) -> Result<()> {
        let path = self.session_path(session_id)?;
        fs::create_dir_all(&self.root_dir).await?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let record = StoredSession {
            id: session_id.to_string(),
            workspace: workspace.to_string(),
            title: title.to_string(),
            updated_at_epoch_secs: now,
            messages: messages.to_vec(),
        };
        let payload = serde_json::to_string_pretty(&record)?;
        atomic_write_file(&path, &payload).await?;

        // Update O(1) metadata index atomically without clobbering on transient read failure.
        if let Ok(mut index) = self.read_or_rebuild_index().await {
            index.insert(
                session_id.to_string(),
                SessionSummary {
                    id: session_id.to_string(),
                    workspace: workspace.to_string(),
                    title: title.to_string(),
                    message_count: messages.len(),
                    updated_at_epoch_secs: now,
                },
            );
            let _ = self.write_index(&index).await;
        }
        Ok(())
    }

    async fn load_session(&self, session_id: &str) -> Result<Option<Vec<Message>>> {
        let path = self.session_path(session_id)?;
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path).await?;
        let parsed: StoredSession = serde_json::from_str(&raw)?;
        Ok(Some(parsed.messages))
    }

    async fn list_sessions(&self, workspace: Option<&str>) -> Result<Vec<SessionSummary>> {
        let mut index = self.read_or_rebuild_index().await?;
        let before = index.len();
        index.retain(|id, _| self.session_path(id).map(|p| p.is_file()).unwrap_or(false));
        if index.len() != before {
            let _ = self.write_index(&index).await;
        }

        let mut summaries: Vec<SessionSummary> = index
            .into_values()
            .filter(|s| workspace.map(|ws| s.workspace == ws).unwrap_or(true))
            .collect();

        summaries.sort_by_key(|a| std::cmp::Reverse(a.updated_at_epoch_secs));
        Ok(summaries)
    }
}

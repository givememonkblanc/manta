use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use rustcode_core::{
    ExecutionLedger, Message, SessionStore, SessionSummary, storage::SessionLease,
};
use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSession<M = Message> {
    id: String,
    workspace: String,
    title: String,
    updated_at_epoch_secs: u64,
    messages: Vec<M>,
    #[serde(default)]
    ledger: ExecutionLedger,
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

pub(crate) async fn atomic_write_file(path: &PathBuf, payload: &str) -> Result<()> {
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

/// Each atomic session file is the source of truth for both listing and resuming.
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
}

#[async_trait]
impl SessionStore for FileSessionStore {
    async fn claim(
        &self,
        id: &str,
        workspace: &str,
        history: &[Message],
    ) -> Result<(SessionLease, Option<ExecutionLedger>)> {
        let path = self.session_path(id)?;
        let locks = self.root_dir.join(".locks");
        fs::create_dir_all(&locks).await?;
        // Lock the stable sibling, since atomic replacement changes the session inode.
        let lock = std::fs::File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(locks.join(id))?;
        lock.try_lock().context("Session is already in use")?;
        let ledger = match fs::read(path).await {
            Ok(bytes) => {
                let disk: StoredSession = serde_json::from_slice(&bytes)?;
                anyhow::ensure!(
                    disk.id == id
                        && disk.workspace == workspace
                        && serde_json::to_vec(&disk.messages)? == serde_json::to_vec(history)?,
                    "Session changed since load; resume the latest snapshot"
                );
                Some(disk.ledger)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        Ok((Box::new(lock), ledger))
    }

    async fn save_session(
        &self,
        id: &str,
        workspace: &str,
        title: &str,
        messages: &[Message],
    ) -> Result<()> {
        self.save_snapshot(id, workspace, title, messages, &ExecutionLedger::default())
            .await
    }

    async fn save_snapshot(
        &self,
        session_id: &str,
        workspace: &str,
        title: &str,
        messages: &[Message],
        ledger: &ExecutionLedger,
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
            ledger: ledger.clone(),
        };
        let payload = serde_json::to_string_pretty(&record)?;
        atomic_write_file(&path, &payload).await
    }

    async fn archive_messages(
        &self,
        session_id: &str,
        messages: &[Message],
    ) -> Result<Option<PathBuf>> {
        validate_session_id(session_id)?;
        let dir = self.root_dir.join("archive");
        fs::create_dir_all(&dir).await?;
        let path = dir.join(format!("{session_id}.jsonl"));
        let mut payload = String::new();
        for message in messages {
            payload.push_str(&serde_json::to_string(message)?);
            payload.push('\n');
        }
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .await?;
        file.write_all(payload.as_bytes()).await?;
        file.sync_all().await?;
        Ok(Some(path))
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
        let mut entries = match fs::read_dir(&self.root_dir).await {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            other => other?,
        };
        let mut summaries = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json")
                || path.file_name().and_then(|name| name.to_str()) == Some("index.json")
            {
                continue;
            }
            let raw = match fs::read(&path).await {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                other => other?,
            };
            let Ok(session) = serde_json::from_slice::<StoredSession<serde::de::IgnoredAny>>(&raw)
            else {
                continue;
            };
            if workspace.is_none_or(|ws| ws == session.workspace)
                && path.file_stem().and_then(|s| s.to_str()) == Some(&session.id)
                && validate_session_id(&session.id).is_ok()
            {
                summaries.push(SessionSummary {
                    id: session.id,
                    workspace: session.workspace,
                    title: session.title,
                    updated_at_epoch_secs: session.updated_at_epoch_secs,
                    message_count: session.messages.len(),
                });
            }
        }
        summaries.sort_by(|a, b| {
            b.updated_at_epoch_secs
                .cmp(&a.updated_at_epoch_secs)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(summaries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn simultaneous_session_saves_are_all_listed_with_a_stale_index() {
        let root = std::env::temp_dir().join(format!("manta-list-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).await.unwrap();
        fs::write(root.join("index.json"), b"{}").await.unwrap();
        let mut writers = tokio::task::JoinSet::new();
        for i in 0..8 {
            let store = FileSessionStore::new(root.clone());
            writers.spawn(async move {
                store
                    .save_session(
                        &format!("session-{i}"),
                        "repo",
                        "test",
                        &[Message::user("hello")],
                    )
                    .await
                    .unwrap()
            });
        }
        while let Some(result) = writers.join_next().await {
            result.unwrap();
        }
        let store = FileSessionStore::new(root.clone());
        let listed = store.list_sessions(Some("repo")).await.unwrap();
        assert_eq!(listed.len(), 8);
        for entry in listed {
            assert_eq!(
                store.load_session(&entry.id).await.unwrap().unwrap().len(),
                1
            );
        }
        fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn one_owner_and_no_stale_resume_in_a_hundred_races() {
        let root = std::env::temp_dir().join(format!("manta-races-{}", uuid::Uuid::new_v4()));
        let store = FileSessionStore::new(root.clone());
        let other = FileSessionStore::new(root.clone());
        let mut history = vec![];
        for i in 0..100 {
            let (left, right) = tokio::join!(
                store.claim("cp", "repo", &history),
                other.claim("cp", "repo", &history)
            );
            assert_ne!(left.is_ok(), right.is_ok());
            let guard = left.or(right).unwrap();
            let next = vec![Message::user(i.to_string())];
            store
                .save_session("cp", "repo", "race", &next)
                .await
                .unwrap();
            drop(guard);
            assert!(other.claim("cp", "repo", &history).await.is_err());
            history = next;
        }
        fs::remove_dir_all(root).await.unwrap();
    }
}

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use rustcode_core::CheckpointStore;
use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CapturedEntry {
    original_path: PathBuf,
    existed: bool,
    backup_filename: Option<String>,
}

fn validate_turn_id(turn_id: &str) -> Result<()> {
    if turn_id.is_empty()
        || !turn_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        bail!("Invalid checkpoint turn_id '{turn_id}'");
    }
    Ok(())
}

fn normalize_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Captures per-turn file snapshots on disk to support `/undo`.
pub struct FileCheckpointStore {
    root_dir: PathBuf,
    manifest_lock: Mutex<()>,
}

impl FileCheckpointStore {
    pub fn new(root_dir: PathBuf) -> Self {
        Self {
            root_dir,
            manifest_lock: Mutex::new(()),
        }
    }

    fn turn_dir(&self, turn_id: &str) -> Result<PathBuf> {
        validate_turn_id(turn_id)?;
        Ok(self.root_dir.join(turn_id))
    }
}

#[async_trait]
impl CheckpointStore for FileCheckpointStore {
    async fn capture_file(&self, turn_id: &str, path: &Path) -> Result<()> {
        let dir = self.turn_dir(turn_id)?;
        let _guard = self.manifest_lock.lock().await;
        fs::create_dir_all(&dir).await?;

        let normalized_path = normalize_path(path);
        let manifest_path = dir.join("manifest.json");
        let mut entries: Vec<CapturedEntry> = if manifest_path.exists() {
            serde_json::from_str(&fs::read_to_string(&manifest_path).await?)?
        } else {
            Vec::new()
        };

        // Only capture the first pre-edit snapshot of each file within a turn.
        if entries.iter().any(|e| e.original_path == normalized_path) {
            return Ok(());
        }

        let entry = match fs::symlink_metadata(&normalized_path).await {
            Ok(meta) => {
                if !meta.file_type().is_file() {
                    bail!(
                        "Checkpoint only supports regular files (refusing '{}')",
                        normalized_path.display()
                    );
                }
                let backup_name = format!("{}.bak", uuid::Uuid::new_v4().simple());
                fs::copy(&normalized_path, dir.join(&backup_name)).await?;
                CapturedEntry {
                    original_path: normalized_path,
                    existed: true,
                    backup_filename: Some(backup_name),
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => CapturedEntry {
                original_path: normalized_path,
                existed: false,
                backup_filename: None,
            },
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("Failed to stat '{}'", normalized_path.display()));
            }
        };

        entries.push(entry);
        let tmp_manifest = dir.join(format!("manifest.{}.tmp", uuid::Uuid::new_v4().simple()));
        fs::write(&tmp_manifest, serde_json::to_string_pretty(&entries)?).await?;
        fs::rename(&tmp_manifest, &manifest_path).await?;
        Ok(())
    }

    async fn restore_turn(&self, turn_id: &str) -> Result<Vec<PathBuf>> {
        let dir = self.turn_dir(turn_id)?;
        let _guard = self.manifest_lock.lock().await;
        let manifest_path = dir.join("manifest.json");
        if !manifest_path.exists() {
            return Ok(Vec::new());
        }

        let entries: Vec<CapturedEntry> =
            serde_json::from_str(&fs::read_to_string(&manifest_path).await?)?;
        let mut restored = Vec::new();

        for entry in entries {
            if entry.existed {
                if let Some(backup) = entry.backup_filename {
                    let Some(parent) = entry.original_path.parent() else {
                        continue;
                    };
                    fs::create_dir_all(parent).await?;
                    let tmp_restore = parent.join(format!(
                        ".rustcode-restore-{}.tmp",
                        uuid::Uuid::new_v4().simple()
                    ));
                    fs::copy(dir.join(backup), &tmp_restore).await?;
                    fs::rename(&tmp_restore, &entry.original_path).await?;
                    restored.push(entry.original_path);
                }
            } else if let Ok(meta) = fs::symlink_metadata(&entry.original_path).await
                && meta.file_type().is_file()
            {
                fs::remove_file(&entry.original_path).await?;
                restored.push(entry.original_path);
            }
        }

        Ok(restored)
    }
}

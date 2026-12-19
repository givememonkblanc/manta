use std::path::{Component, Path, PathBuf};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use tokio::fs;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedFileEntry {
    pub name: String,
    pub size_bytes: u64,
}

/// Shared file store (lightweight DFS) accessible across all devices, agents, and the Control Room.
#[derive(Debug, Clone)]
pub struct SharedFileStore {
    root: PathBuf,
}

impl SharedFileStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn safe_path(&self, name: &str) -> Result<PathBuf> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed != name || name.contains('/') || name.contains('\\') {
            bail!("Invalid shared filename: '{name}'");
        }
        let p = Path::new(name);
        let mut comps = p.components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(_)), None) => Ok(self.root.join(p)),
            _ => bail!("Invalid shared filename: '{name}'"),
        }
    }

    pub async fn list(&self) -> Result<Vec<SharedFileEntry>> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut entries = fs::read_dir(&self.root).await?;
        let mut out = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            if let Ok(meta) = fs::symlink_metadata(entry.path()).await
                && meta.file_type().is_file()
            {
                out.push(SharedFileEntry {
                    name: entry.file_name().to_string_lossy().to_string(),
                    size_bytes: meta.len(),
                });
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub async fn write(&self, name: &str, bytes: &[u8]) -> Result<SharedFileEntry> {
        fs::create_dir_all(&self.root).await?;
        let path = self.safe_path(name)?;
        if let Ok(meta) = fs::symlink_metadata(&path).await
            && !meta.file_type().is_file()
        {
            bail!("Refusing to overwrite non-regular file '{name}'");
        }
        fs::write(&path, bytes).await?;
        Ok(SharedFileEntry {
            name: name.to_string(),
            size_bytes: bytes.len() as u64,
        })
    }

    pub async fn read(&self, name: &str) -> Result<Vec<u8>> {
        let path = self.safe_path(name)?;
        let meta = fs::symlink_metadata(&path).await?;
        if !meta.file_type().is_file() {
            bail!("Refusing to read non-regular file '{name}'");
        }
        Ok(fs::read(&path).await?)
    }
}

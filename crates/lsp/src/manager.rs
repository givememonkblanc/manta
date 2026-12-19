use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, bail};
use async_trait::async_trait;
use rustcode_core::{LspServerSpec, PostEditListener};
use tokio::sync::Mutex;

use crate::client::{DiagnosticSeverity, LspLocation, LspSymbol};
use crate::stdio::StdioLspClient;

/// Lazily manages configured LSP servers for post-edit diagnostics and code navigation tools.
pub struct LspManager {
    specs: Vec<LspServerSpec>,
    clients: Mutex<HashMap<String, Arc<StdioLspClient>>>,
}

impl LspManager {
    pub fn new(specs: Vec<LspServerSpec>) -> Self {
        Self {
            specs,
            clients: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }

    pub fn languages(&self) -> Vec<String> {
        self.specs.iter().map(|s| s.language.clone()).collect()
    }

    /// Auto-detects installed language servers matching project marker files in `workspace_root`,
    /// skipping any extensions already covered by explicit `configured` specs.
    pub fn with_auto_detected(workspace_root: &Path, mut configured: Vec<LspServerSpec>) -> Self {
        let has_ext = |specs: &[LspServerSpec], ext: &str| {
            specs
                .iter()
                .any(|s| s.extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)))
        };

        struct LspCandidate {
            markers: &'static [&'static str],
            lang: &'static str,
            bin: &'static str,
            args: &'static [&'static str],
            exts: &'static [&'static str],
        }

        let candidates = [
            LspCandidate {
                markers: &["Cargo.toml"],
                lang: "rust",
                bin: "rust-analyzer",
                args: &[],
                exts: &["rs"],
            },
            LspCandidate {
                markers: &["tsconfig.json", "package.json"],
                lang: "typescript",
                bin: "typescript-language-server",
                args: &["--stdio"],
                exts: &["ts", "tsx", "js", "jsx"],
            },
            LspCandidate {
                markers: &["pyproject.toml", "setup.py", "requirements.txt"],
                lang: "python",
                bin: "pyright-langserver",
                args: &["--stdio"],
                exts: &["py"],
            },
            LspCandidate {
                markers: &["go.mod"],
                lang: "go",
                bin: "gopls",
                args: &[],
                exts: &["go"],
            },
        ];

        for c in candidates {
            if c.markers.iter().any(|m| workspace_root.join(m).exists())
                && !c.exts.iter().any(|e| has_ext(&configured, e))
                && binary_on_path(c.bin)
            {
                configured.push(LspServerSpec {
                    language: c.lang.to_string(),
                    command: c.bin.to_string(),
                    args: c.args.iter().map(|a| (*a).to_string()).collect(),
                    extensions: c.exts.iter().map(|e| (*e).to_string()).collect(),
                });
            }
        }

        Self::new(configured)
    }

    fn spec_for_extension(&self, ext: &str) -> Option<&LspServerSpec> {
        let lower = ext.to_ascii_lowercase();
        self.specs
            .iter()
            .find(|s| s.extensions.iter().any(|e| e.eq_ignore_ascii_case(&lower)))
    }

    pub async fn client_for_file(
        &self,
        path: &Path,
        workspace_root: &Path,
    ) -> Result<Arc<StdioLspClient>> {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            bail!(
                "File '{}' has no extension for LSP matching",
                path.display()
            );
        };
        let Some(spec) = self.spec_for_extension(ext).cloned() else {
            bail!(
                "No LSP server configured for '.{ext}' files (add `[[lsp_servers]]` in config.toml)"
            );
        };

        let mut map = self.clients.lock().await;
        if let Some(existing) = map.get(&spec.language) {
            if existing.is_alive() {
                return Ok(Arc::clone(existing));
            }
            map.remove(&spec.language);
        }

        let connected =
            StdioLspClient::connect(&spec.language, &spec.command, &spec.args, workspace_root)
                .await?;
        let arc = Arc::new(connected);
        map.insert(spec.language, Arc::clone(&arc));
        Ok(arc)
    }

    pub async fn goto_definition(
        &self,
        path: &Path,
        workspace_root: &Path,
        line: u32,
        column: u32,
    ) -> Result<Vec<LspLocation>> {
        let client = self.client_for_file(path, workspace_root).await?;
        client.goto_definition(path, line, column).await
    }

    pub async fn find_references(
        &self,
        path: &Path,
        workspace_root: &Path,
        line: u32,
        column: u32,
    ) -> Result<Vec<LspLocation>> {
        let client = self.client_for_file(path, workspace_root).await?;
        client.find_references(path, line, column).await
    }

    pub async fn document_symbols(
        &self,
        path: &Path,
        workspace_root: &Path,
    ) -> Result<Vec<LspSymbol>> {
        let client = self.client_for_file(path, workspace_root).await?;
        client.document_symbols(path).await
    }
}

#[async_trait]
impl PostEditListener for LspManager {
    async fn on_file_edited(&self, path: &Path, workspace_root: &Path) -> Option<String> {
        let client = self.client_for_file(path, workspace_root).await.ok()?;
        let content = tokio::fs::read_to_string(path).await.ok()?;
        let diags = client.notify_file_updated(path, &content).await.ok()?;
        let important: Vec<_> = diags
            .into_iter()
            .filter(|d| {
                matches!(
                    d.severity,
                    DiagnosticSeverity::Error | DiagnosticSeverity::Warning
                )
            })
            .take(15)
            .collect();

        if important.is_empty() {
            return None;
        }

        let rel = path.strip_prefix(workspace_root).unwrap_or(path).display();
        let mut lines = vec![format!("[LSP diagnostics for {rel}]")];
        for d in important {
            let sev = match d.severity {
                DiagnosticSeverity::Error => "ERROR",
                DiagnosticSeverity::Warning => "WARN",
                DiagnosticSeverity::Info => "INFO",
                DiagnosticSeverity::Hint => "HINT",
            };
            lines.push(format!(
                "  {sev} {rel}:{}:{}: {}",
                d.line, d.column, d.message
            ));
        }
        Some(lines.join("\n"))
    }
}

fn binary_on_path(bin: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    let exts: &[&str] = if cfg!(target_os = "windows") {
        &["", ".exe", ".cmd", ".bat", ".com"]
    } else {
        &[""]
    };
    for dir in std::env::split_paths(&path_var) {
        for ext in exts {
            if dir.join(format!("{bin}{ext}")).is_file() {
                return true;
            }
        }
    }
    false
}

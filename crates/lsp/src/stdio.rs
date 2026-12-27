use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, oneshot};

use crate::client::{DiagnosticSeverity, LspClient, LspDiagnostic, LspLocation, LspSymbol};

const MAX_LSP_FRAME_BYTES: usize = 64 * 1024 * 1024;

pub fn encode_lsp_frame(msg: &Value) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(msg)?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut frame = Vec::with_capacity(header.len() + body.len());
    frame.extend_from_slice(header.as_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

pub async fn read_lsp_frame<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut saw_header = false;

    loop {
        let mut line = String::new();
        let bytes = reader.read_line(&mut line).await?;
        if bytes == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if saw_header {
                break;
            }
            continue;
        }
        saw_header = true;
        if let Some((k, v)) = trimmed.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            content_length = v.trim().parse::<usize>().ok();
        }
    }

    let Some(len) = content_length else {
        return Ok(None);
    };
    if len > MAX_LSP_FRAME_BYTES {
        bail!("LSP frame exceeds maximum allowed size ({len} > {MAX_LSP_FRAME_BYTES})");
    }

    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    let val: Value = serde_json::from_slice(&body)?;
    Ok(Some(val))
}

pub fn path_to_file_uri(path: &Path) -> String {
    let abs = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let raw = abs.to_string_lossy();
    let mut encoded = String::with_capacity(raw.len() + 7);
    encoded.push_str("file://");
    for &b in raw.as_bytes() {
        let keep =
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':');
        if keep {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    encoded
}

pub fn file_uri_to_path(uri: &str) -> PathBuf {
    let stripped = uri.strip_prefix("file://").unwrap_or(uri);
    let bytes = stripped.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    PathBuf::from(String::from_utf8_lossy(&out).into_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn parse_publish_diagnostics(params: &Value) -> Option<(PathBuf, Vec<LspDiagnostic>)> {
    let uri = params.get("uri")?.as_str()?;
    let path = file_uri_to_path(uri);
    let arr = params.get("diagnostics")?.as_array()?;

    let mut out = Vec::with_capacity(arr.len());
    for d in arr {
        let line = d
            .pointer("/range/start/line")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32
            + 1;
        let column = d
            .pointer("/range/start/character")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32
            + 1;
        let severity = match d.get("severity").and_then(|v| v.as_u64()).unwrap_or(1) {
            1 => DiagnosticSeverity::Error,
            2 => DiagnosticSeverity::Warning,
            3 => DiagnosticSeverity::Info,
            _ => DiagnosticSeverity::Hint,
        };
        let message = d
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        out.push(LspDiagnostic {
            path: path.clone(),
            line,
            column,
            severity,
            message,
        });
    }
    Some((path, out))
}

/// Language Server Protocol client communicating over `Content-Length` framed stdio.
pub struct StdioLspClient {
    language_id: String,
    _child: Mutex<Child>,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>,
    diagnostics: Arc<Mutex<HashMap<PathBuf, Vec<LspDiagnostic>>>>,
    opened_versions: Mutex<HashMap<PathBuf, i32>>,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
}

impl StdioLspClient {
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub async fn connect(
        language_id: &str,
        command: &str,
        args: &[String],
        workspace_root: &Path,
    ) -> Result<Self> {
        let mut cmd = Command::new(rustcode_core::resolve_program(command));
        cmd.args(args)
            .current_dir(workspace_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                anyhow::anyhow!("Failed to spawn LSP server: {}", rustcode_core::program_not_found_hint(command))
            } else {
                anyhow::Error::new(err).context(format!("Failed to spawn LSP server '{command}'"))
            }
        })?;

        let stdin = Arc::new(Mutex::new(
            child.stdin.take().context("LSP stdin unavailable")?,
        ));
        let stdout = child.stdout.take().context("LSP stdout unavailable")?;

        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let diagnostics: Arc<Mutex<HashMap<PathBuf, Vec<LspDiagnostic>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));

        let r_pending = Arc::clone(&pending);
        let r_diag = Arc::clone(&diagnostics);
        let r_stdin = Arc::clone(&stdin);
        let r_alive = Arc::clone(&alive);

        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(msg)) = read_lsp_frame(&mut reader).await {
                if let Some(method) = msg.get("method").and_then(|v| v.as_str()) {
                    if method == "textDocument/publishDiagnostics"
                        && let Some(params) = msg.get("params")
                        && let Some((path, diags)) = parse_publish_diagnostics(params)
                    {
                        let key = path.canonicalize().unwrap_or(path);
                        r_diag.lock().await.insert(key, diags);
                    } else if let Some(req_id) = msg.get("id") {
                        // Server-to-client JSON-RPC request (e.g. workspace/configuration,
                        // client/registerCapability, window/workDoneProgress/create).
                        // Respond immediately and NEVER route into client `pending` map.
                        let reply_result = if method == "workspace/configuration" {
                            let count = msg
                                .pointer("/params/items")
                                .and_then(|v| v.as_array())
                                .map(|a| a.len())
                                .unwrap_or(0);
                            Value::Array(vec![Value::Null; count])
                        } else {
                            Value::Null
                        };
                        let resp = json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": reply_result,
                        });
                        if let Ok(frame) = encode_lsp_frame(&resp) {
                            let mut w = r_stdin.lock().await;
                            let _ = w.write_all(&frame).await;
                            let _ = w.flush().await;
                        }
                    }
                    continue;
                }

                if let Some(id) = msg.get("id").and_then(|v| v.as_u64())
                    && let Some(tx) = r_pending.lock().await.remove(&id)
                {
                    if let Some(err) = msg.get("error") {
                        let _ = tx.send(Err(anyhow::anyhow!("LSP error: {err}")));
                    } else {
                        let res = msg.get("result").cloned().unwrap_or(Value::Null);
                        let _ = tx.send(Ok(res));
                    }
                }
            }
            r_alive.store(false, Ordering::SeqCst);
            r_pending.lock().await.clear();
        });

        let client = Self {
            language_id: language_id.to_string(),
            _child: Mutex::new(child),
            stdin,
            pending,
            diagnostics,
            opened_versions: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            alive,
        };

        client.initialize(workspace_root).await?;
        Ok(client)
    }

    async fn initialize(&self, workspace_root: &Path) -> Result<()> {
        let root_uri = path_to_file_uri(workspace_root);
        let _ = self
            .request(
                "initialize",
                json!({
                    "processId": std::process::id(),
                    "rootUri": root_uri,
                    "capabilities": {
                        "textDocument": {
                            "publishDiagnostics": {}
                        }
                    }
                }),
            )
            .await
            .context("LSP initialize handshake failed")?;

        self.notify("initialized", json!({})).await?;
        Ok(())
    }

    /// Notifies the language server of an updated file and briefly waits for fresh diagnostics.
    pub async fn notify_file_updated(&self, path: &Path, text: &str) -> Result<Vec<LspDiagnostic>> {
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let uri = path_to_file_uri(&key);

        let mut versions = self.opened_versions.lock().await;
        if let Some(ver) = versions.get_mut(&key) {
            *ver += 1;
            let version = *ver;
            drop(versions);
            self.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": uri, "version": version },
                    "contentChanges": [{ "text": text }]
                }),
            )
            .await?;
            self.notify(
                "textDocument/didSave",
                json!({
                    "textDocument": { "uri": uri },
                    "text": text
                }),
            )
            .await?;
        } else {
            versions.insert(key.clone(), 1);
            drop(versions);
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": self.language_id,
                        "version": 1,
                        "text": text,
                    }
                }),
            )
            .await?;
            self.notify(
                "textDocument/didSave",
                json!({
                    "textDocument": { "uri": uri },
                    "text": text
                }),
            )
            .await?;
        }

        // Wait briefly for asynchronous `publishDiagnostics` notification.
        tokio::time::sleep(Duration::from_millis(350)).await;
        self.diagnostics_for_file(&key).await
    }

    /// Opens the file in the language server if not already tracked.
    pub async fn ensure_file_opened(&self, path: &Path) -> Result<()> {
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if self.opened_versions.lock().await.contains_key(&key) {
            return Ok(());
        }
        let text = tokio::fs::read_to_string(&key)
            .await
            .with_context(|| format!("Failed to read '{}'", key.display()))?;
        let uri = path_to_file_uri(&key);
        self.opened_versions.lock().await.insert(key, 1);
        self.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": self.language_id,
                    "version": 1,
                    "text": text,
                }
            }),
        )
        .await
    }

    /// Queries `textDocument/definition` using 1-based line and column coordinates.
    pub async fn goto_definition(
        &self,
        path: &Path,
        line: u32,
        column: u32,
    ) -> Result<Vec<LspLocation>> {
        self.ensure_file_opened(path).await?;
        let uri = path_to_file_uri(path);
        let res = self
            .request(
                "textDocument/definition",
                json!({
                    "textDocument": { "uri": uri },
                    "position": {
                        "line": line.saturating_sub(1),
                        "character": column.saturating_sub(1)
                    }
                }),
            )
            .await?;
        Ok(parse_lsp_locations(&res))
    }

    /// Queries `textDocument/references` using 1-based line and column coordinates.
    pub async fn find_references(
        &self,
        path: &Path,
        line: u32,
        column: u32,
    ) -> Result<Vec<LspLocation>> {
        self.ensure_file_opened(path).await?;
        let uri = path_to_file_uri(path);
        let res = self
            .request(
                "textDocument/references",
                json!({
                    "textDocument": { "uri": uri },
                    "position": {
                        "line": line.saturating_sub(1),
                        "character": column.saturating_sub(1)
                    },
                    "context": { "includeDeclaration": true }
                }),
            )
            .await?;
        Ok(parse_lsp_locations(&res))
    }

    /// Queries `textDocument/documentSymbol` for a file's functions, structs, methods, etc.
    pub async fn document_symbols(&self, path: &Path) -> Result<Vec<LspSymbol>> {
        self.ensure_file_opened(path).await?;
        let uri = path_to_file_uri(path);
        let res = self
            .request(
                "textDocument/documentSymbol",
                json!({ "textDocument": { "uri": uri } }),
            )
            .await?;
        Ok(parse_lsp_symbols(&res))
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let frame = encode_lsp_frame(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;

        {
            let mut stdin = self.stdin.lock().await;
            if let Err(err) = stdin.write_all(&frame).await {
                self.pending.lock().await.remove(&id);
                return Err(err.into());
            }
            if let Err(err) = stdin.flush().await {
                self.pending.lock().await.remove(&id);
                return Err(err.into());
            }
        }

        match tokio::time::timeout(Duration::from_secs(15), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => bail!("LSP server closed connection before responding to '{method}'"),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                bail!("LSP request '{method}' timed out");
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let frame = encode_lsp_frame(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))?;
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(&frame).await?;
        stdin.flush().await?;
        Ok(())
    }
}

#[async_trait]
impl LspClient for StdioLspClient {
    async fn diagnostics_for_file(&self, path: &Path) -> Result<Vec<LspDiagnostic>> {
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let map = self.diagnostics.lock().await;
        Ok(map.get(&key).cloned().unwrap_or_default())
    }
}

pub fn parse_lsp_locations(val: &Value) -> Vec<LspLocation> {
    let items: Vec<&Value> = if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else if val.is_object() {
        vec![val]
    } else {
        Vec::new()
    };

    let mut out = Vec::new();
    for item in items {
        // Supports both `Location` (`uri` + `range`) and `LocationLink` (`targetUri` + `targetSelectionRange`).
        let uri = item
            .get("uri")
            .or_else(|| item.get("targetUri"))
            .and_then(|v| v.as_str());
        let start = item
            .pointer("/range/start")
            .or_else(|| item.pointer("/targetSelectionRange/start"))
            .or_else(|| item.pointer("/targetRange/start"));
        if let (Some(u), Some(s)) = (uri, start) {
            let line = s.get("line").and_then(|v| v.as_u64()).unwrap_or(0) as u32 + 1;
            let column = s.get("character").and_then(|v| v.as_u64()).unwrap_or(0) as u32 + 1;
            out.push(LspLocation {
                path: file_uri_to_path(u),
                line,
                column,
            });
        }
    }
    out
}

pub fn parse_lsp_symbols(val: &Value) -> Vec<LspSymbol> {
    let mut out = Vec::new();
    if let Some(arr) = val.as_array() {
        collect_symbols(arr, None, &mut out);
    }
    out
}

fn collect_symbols(items: &[Value], parent: Option<&str>, out: &mut Vec<LspSymbol>) {
    for item in items {
        let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let kind = symbol_kind_name(item.get("kind").and_then(|v| v.as_u64()).unwrap_or(0));
        let line = item
            .pointer("/selectionRange/start/line")
            .or_else(|| item.pointer("/range/start/line"))
            .or_else(|| item.pointer("/location/range/start/line"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32
            + 1;
        let container = parent.map(ToString::to_string).or_else(|| {
            item.get("containerName")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
        });
        out.push(LspSymbol {
            name: name.to_string(),
            kind: kind.to_string(),
            line,
            container,
        });
        if let Some(children) = item.get("children").and_then(|v| v.as_array()) {
            collect_symbols(children, Some(name), out);
        }
    }
}

fn symbol_kind_name(kind: u64) -> &'static str {
    match kind {
        2 => "module",
        5 => "class",
        6 => "method",
        10 => "enum",
        11 => "interface",
        12 => "function",
        13 => "variable",
        14 => "constant",
        23 => "struct",
        _ => "symbol",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lsp_frame_roundtrip_and_diagnostics_parse() {
        let notif = json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": "file:///tmp/demo.rs",
                "diagnostics": [{
                    "range": { "start": { "line": 4, "character": 7 } },
                    "severity": 1,
                    "message": "mismatched types"
                }]
            }
        });
        let encoded = encode_lsp_frame(&notif).unwrap();
        let mut cursor = tokio::io::BufReader::new(encoded.as_slice());
        let decoded = read_lsp_frame(&mut cursor).await.unwrap().unwrap();
        let (path, diags) = parse_publish_diagnostics(decoded.get("params").unwrap()).unwrap();
        assert_eq!(path, PathBuf::from("/tmp/demo.rs"));
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].line, 5);
        assert_eq!(diags[0].column, 8);
        assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
        assert_eq!(diags[0].message, "mismatched types");

        let locs = parse_lsp_locations(&json!([
            {
                "targetUri": "file:///tmp/lib.rs",
                "targetSelectionRange": { "start": { "line": 11, "character": 3 } }
            }
        ]));
        assert_eq!(locs.len(), 1);
        assert_eq!(locs[0].line, 12);
        assert_eq!(locs[0].column, 4);

        let syms = parse_lsp_symbols(&json!([
            {
                "name": "Agent",
                "kind": 23,
                "selectionRange": { "start": { "line": 9, "character": 0 } },
                "children": [
                    {
                        "name": "run_turn",
                        "kind": 6,
                        "selectionRange": { "start": { "line": 24, "character": 4 } }
                    }
                ]
            }
        ]));
        assert_eq!(syms.len(), 2);
        assert_eq!(syms[0].kind, "struct");
        assert_eq!(syms[1].name, "run_turn");
        assert_eq!(syms[1].container.as_deref(), Some("Agent"));
    }
}

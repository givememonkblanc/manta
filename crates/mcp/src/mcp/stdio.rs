use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use rustcode_core::ToolDefinition;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, oneshot};

use crate::client::{McpClient, parse_tool_call_output, parse_tools_list};

/// MCP JSON-RPC 2.0 client communicating with a local server over newline-delimited stdio.
pub struct StdioMcpClient {
    _child: Mutex<Child>,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>,
    recent_stderr: Arc<Mutex<VecDeque<String>>>,
    next_id: AtomicU64,
}

impl StdioMcpClient {
    pub async fn connect(
        command: &str,
        args: &[String],
        env: &HashMap<String, String>,
    ) -> Result<Self> {
        let mut cmd = Command::new(rustcode_core::resolve_program(command));
        cmd.args(args)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                anyhow::anyhow!("Failed to spawn MCP server: {}", rustcode_core::program_not_found_hint(command))
            } else {
                anyhow::Error::new(err).context(format!("Failed to spawn MCP server '{command}'"))
            }
        })?;

        let stdin = Arc::new(Mutex::new(
            child.stdin.take().context("MCP server stdin unavailable")?,
        ));
        let stdout = child
            .stdout
            .take()
            .context("MCP server stdout unavailable")?;
        let stderr = child.stderr.take();

        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let recent_stderr: Arc<Mutex<VecDeque<String>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(20)));

        if let Some(err_stream) = stderr {
            let err_buf = Arc::clone(&recent_stderr);
            tokio::spawn(async move {
                let mut lines = BufReader::new(err_stream).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let mut buf = err_buf.lock().await;
                    if buf.len() >= 20 {
                        buf.pop_front();
                    }
                    buf.push_back(trimmed.to_string());
                }
            });
        }

        let reader_pending = Arc::clone(&pending);
        let reader_stdin = Arc::clone(&stdin);

        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if let Some(method) = msg.get("method").and_then(|v| v.as_str()) {
                    // Server-to-client request: reply cleanly without touching `pending`.
                    if let Some(req_id) = msg.get("id") {
                        let resp = if method == "ping" {
                            json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": {},
                            })
                        } else {
                            json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "error": {
                                    "code": -32601,
                                    "message": format!("Method '{method}' not supported by client"),
                                },
                            })
                        };
                        if let Ok(mut serialized) = serde_json::to_string(&resp) {
                            serialized.push('\n');
                            let mut w = reader_stdin.lock().await;
                            let _ = w.write_all(serialized.as_bytes()).await;
                            let _ = w.flush().await;
                        }
                    }
                    continue;
                }
                if let Some(id) = msg.get("id").and_then(|v| v.as_u64()) {
                    let tx = reader_pending.lock().await.remove(&id);
                    if let Some(tx) = tx {
                        if let Some(err) = msg.get("error") {
                            let _ = tx.send(Err(anyhow::anyhow!("JSON-RPC error: {err}")));
                        } else {
                            let res = msg.get("result").cloned().unwrap_or(Value::Null);
                            let _ = tx.send(Ok(res));
                        }
                    }
                }
            }
            reader_pending.lock().await.clear();
        });

        let client = Self {
            _child: Mutex::new(child),
            stdin,
            pending,
            recent_stderr,
            next_id: AtomicU64::new(1),
        };

        client.initialize().await?;
        Ok(client)
    }

    async fn stderr_tail(&self) -> String {
        let buf = self.recent_stderr.lock().await;
        if buf.is_empty() {
            String::new()
        } else {
            format!(
                " | stderr: {}",
                buf.iter().cloned().collect::<Vec<_>>().join(" ; ")
            )
        }
    }

    async fn initialize(&self) -> Result<()> {
        let _ = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "rustcode", "version": env!("CARGO_PKG_VERSION") }
                }),
            )
            .await
            .context("MCP initialize handshake failed")?;

        self.notify("notifications/initialized", json!({})).await?;
        Ok(())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');

        {
            let mut stdin = self.stdin.lock().await;
            if let Err(err) = stdin.write_all(line.as_bytes()).await {
                self.pending.lock().await.remove(&id);
                return Err(err.into());
            }
            if let Err(err) = stdin.flush().await {
                self.pending.lock().await.remove(&id);
                return Err(err.into());
            }
        }

        match tokio::time::timeout(Duration::from_secs(30), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => {
                let tail = self.stderr_tail().await;
                bail!("MCP server closed connection before responding to '{method}'{tail}")
            }
            Err(_) => {
                self.pending.lock().await.remove(&id);
                let tail = self.stderr_tail().await;
                bail!("MCP request '{method}' timed out after 30s{tail}");
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }
}

#[async_trait]
impl McpClient for StdioMcpClient {
    async fn list_tools(&self) -> Result<Vec<ToolDefinition>> {
        let res = self.request("tools/list", json!({})).await?;
        Ok(parse_tools_list(&res))
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> Result<String> {
        let res = self
            .request(
                "tools/call",
                json!({
                    "name": name,
                    "arguments": arguments,
                }),
            )
            .await?;
        parse_tool_call_output(&res)
    }
}

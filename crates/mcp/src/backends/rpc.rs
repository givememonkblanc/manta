use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

/// Messages pushed from the child backend process to the client handler task.
pub enum IncomingRpc {
    Notification {
        method: String,
        params: Value,
    },
    ServerRequest {
        id: Value,
        method: String,
        params: Value,
    },
    Disconnected,
}

/// Shared line-delimited JSON-RPC 2.0 stdio transport used by external CLI backends
/// (`agy acp` and `codex app-server --stdio`).
pub struct StdioJsonRpc {
    label: String,
    _child: Mutex<Child>,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>,
    recent_stderr: Arc<Mutex<VecDeque<String>>>,
    next_id: AtomicU64,
}

impl StdioJsonRpc {
    pub fn spawn(
        command: &str,
        args: &[String],
        cwd: &Path,
        envs: &[(String, String)],
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<IncomingRpc>)> {
        let mut cmd = Command::new(rustcode_core::resolve_program(command));
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        for (k, v) in envs {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                anyhow::anyhow!("Failed to spawn external backend: {}", rustcode_core::program_not_found_hint(command))
            } else {
                anyhow::Error::new(err).context(format!("Failed to spawn external backend '{command}'"))
            }
        })?;

        let stdin =
            Arc::new(Mutex::new(child.stdin.take().with_context(|| {
                format!("Backend '{command}' stdin unavailable")
            })?));
        let stdout = child
            .stdout
            .take()
            .with_context(|| format!("Backend '{command}' stdout unavailable"))?;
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

        let (incoming_tx, incoming_rx) = mpsc::unbounded_channel();
        let r_pending = Arc::clone(&pending);
        let r_label = command.to_string();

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
                    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
                    let item = if let Some(id) = msg.get("id").cloned() {
                        IncomingRpc::ServerRequest {
                            id,
                            method: method.to_string(),
                            params,
                        }
                    } else {
                        IncomingRpc::Notification {
                            method: method.to_string(),
                            params,
                        }
                    };
                    let _ = incoming_tx.send(item);
                    continue;
                }

                if let Some(id) = msg.get("id").and_then(|v| v.as_u64())
                    && let Some(tx) = r_pending.lock().await.remove(&id)
                {
                    if let Some(err) = msg.get("error") {
                        let _ = tx.send(Err(anyhow::anyhow!("{r_label} RPC error: {err}")));
                    } else {
                        let res = msg.get("result").cloned().unwrap_or(Value::Null);
                        let _ = tx.send(Ok(res));
                    }
                }
            }

            r_pending.lock().await.clear();
            let _ = incoming_tx.send(IncomingRpc::Disconnected);
        });

        let rpc = Arc::new(Self {
            label: command.to_string(),
            _child: Mutex::new(child),
            stdin,
            pending,
            recent_stderr,
            next_id: AtomicU64::new(1),
        });

        Ok((rpc, incoming_rx))
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.write_line(&payload).await {
            self.pending.lock().await.remove(&id);
            return Err(err);
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => {
                let tail = self.stderr_tail().await;
                bail!(
                    "Backend '{}' closed connection before responding to '{method}'{tail}",
                    self.label
                )
            }
            Err(_) => {
                self.pending.lock().await.remove(&id);
                let tail = self.stderr_tail().await;
                bail!(
                    "Backend '{}' request '{method}' timed out after {}s{tail}",
                    self.label,
                    timeout.as_secs()
                );
            }
        }
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<()> {
        self.write_line(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
        .await
    }

    pub async fn respond(&self, payload: &Value) -> Result<()> {
        self.write_line(payload).await
    }

    async fn write_line(&self, payload: &Value) -> Result<()> {
        let mut line = serde_json::to_string(payload)?;
        line.push('\n');
        let mut w = self.stdin.lock().await;
        w.write_all(line.as_bytes()).await?;
        w.flush().await?;
        Ok(())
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stdio_json_rpc_request_and_notification_roundtrip() {
        let script = r#"
            read -r line
            echo '{"jsonrpc":"2.0","method":"test/ping","params":{"ok":true}}'
            echo '{"jsonrpc":"2.0","id":1,"result":{"pong":42}}'
        "#;
        let args = vec!["-c".to_string(), script.to_string()];
        let (rpc, mut incoming) =
            StdioJsonRpc::spawn("sh", &args, &std::env::temp_dir(), &[]).unwrap();

        let res = rpc
            .request("hello", json!({}), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(res["pong"], 42);

        match incoming.recv().await.unwrap() {
            IncomingRpc::Notification { method, params } => {
                assert_eq!(method, "test/ping");
                assert_eq!(params["ok"], true);
            }
            _ => panic!("expected Notification"),
        }
    }
}

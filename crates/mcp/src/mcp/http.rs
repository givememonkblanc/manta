use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use reqwest::Client;
use rustcode_core::ToolDefinition;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::client::{McpClient, parse_tool_call_output, parse_tools_list};

const MAX_HTTP_MCP_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// MCP JSON-RPC 2.0 client over Streamable HTTP POST.
pub struct HttpMcpClient {
    client: Client,
    url: String,
    headers: HashMap<String, String>,
    session_id: Mutex<Option<String>>,
    next_id: AtomicU64,
}

impl HttpMcpClient {
    pub async fn connect(url: &str, headers: &HashMap<String, String>) -> Result<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| Client::new());

        let inst = Self {
            client,
            url: url.to_string(),
            headers: headers.clone(),
            session_id: Mutex::new(None),
            next_id: AtomicU64::new(1),
        };

        let _ = inst
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "rustcode", "version": env!("CARGO_PKG_VERSION") }
                }),
            )
            .await
            .context("HTTP MCP initialize handshake failed")?;

        // Mandatory MCP lifecycle notification after initialize.
        inst.notify("notifications/initialized", json!({})).await?;

        Ok(inst)
    }

    async fn send_post(&self, body: &Value) -> Result<reqwest::Response> {
        let mut req = self
            .client
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .json(body);

        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        if let Some(sid) = self.session_id.lock().await.as_ref() {
            req = req.header("Mcp-Session-Id", sid);
        }

        let resp = req
            .send()
            .await
            .with_context(|| format!("Failed to reach HTTP MCP endpoint '{}'", self.url))?;

        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|h| h.to_str().ok())
        {
            *self.session_id.lock().await = Some(sid.to_string());
        }

        Ok(resp)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let body = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let resp = self.send_post(&body).await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = read_bounded_text(resp, 4096).await.unwrap_or_default();
            bail!("HTTP MCP notification '{method}' failed ({status}): {err_body}");
        }
        Ok(())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let resp = self.send_post(&body).await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = read_bounded_text(resp, 4096).await.unwrap_or_default();
            bail!("HTTP MCP error ({status}): {err_body}");
        }

        let raw = read_bounded_text(resp, MAX_HTTP_MCP_RESPONSE_BYTES).await?;
        let val = parse_json_or_sse(&raw, id)?;
        if let Some(err) = val.get("error") {
            bail!("HTTP MCP JSON-RPC error: {err}");
        }
        Ok(val.get("result").cloned().unwrap_or(Value::Null))
    }
}

async fn read_bounded_text(mut resp: reqwest::Response, max_bytes: usize) -> Result<String> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            bail!("HTTP MCP response exceeded {max_bytes} byte limit");
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub(crate) fn parse_json_or_sse(raw: &str, expected_id: u64) -> Result<Value> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        return Ok(serde_json::from_str(trimmed)?);
    }

    let normalized = trimmed.replace("\r\n", "\n");
    let mut fallback_response: Option<Value> = None;

    for block in normalized.split("\n\n") {
        let mut data_lines = Vec::new();
        for line in block.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                let d = data.strip_prefix(' ').unwrap_or(data);
                data_lines.push(d);
            }
        }
        if data_lines.is_empty() {
            continue;
        }
        let payload = data_lines.join("\n");
        let Ok(val) = serde_json::from_str::<Value>(payload.trim()) else {
            continue;
        };
        // Skip JSON-RPC notifications / server requests (those carry `method`).
        if val.get("method").is_some() {
            continue;
        }
        if val.get("id").and_then(|v| v.as_u64()) == Some(expected_id) {
            return Ok(val);
        }
        fallback_response = Some(val);
    }

    if let Some(val) = fallback_response {
        return Ok(val);
    }

    bail!("Unrecognized MCP HTTP response payload")
}

#[async_trait]
impl McpClient for HttpMcpClient {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_sse_skips_notifications_and_matches_expected_id() {
        let sse = concat!(
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{\"data\":\"hi\"}}\n\n",
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\n",
            "data: \"id\":2,\"result\":{\"tools\":[]}}\n\n",
        );
        let parsed = parse_json_or_sse(sse, 2).unwrap();
        assert_eq!(parsed["id"], 2);
        assert!(parsed["result"]["tools"].is_array());
    }
}

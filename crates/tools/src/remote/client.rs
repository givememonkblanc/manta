use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::{Client, RequestBuilder};
use rustcode_protocol::{DeviceView, NodeCommand, NodeCommandResult};
use serde_json::{Value, json};

const MAX_DFS_DOWNLOAD_BYTES: usize = 128 * 1024;

fn encode_path_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn validate_dfs_name(name: &str) -> Result<()> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        bail!("Invalid DFS filename '{name}': must be a single filename without path separators");
    }
    Ok(())
}

#[derive(Clone)]
pub(super) struct HubClient {
    http: Client,
    base_url: String,
    owner: String,
    auth_token: Option<String>,
}

impl HubClient {
    pub fn new(base_url: &str, owner: &str, auth_token: Option<&str>) -> Self {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(200))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            owner: owner.to_string(),
            auth_token: auth_token
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
        }
    }

    fn auth(&self, req: RequestBuilder) -> RequestBuilder {
        if let Some(tok) = &self.auth_token {
            req.bearer_auth(tok)
        } else {
            req
        }
    }

    pub async fn list_devices(&self) -> Result<Vec<DeviceView>> {
        let url = format!("{}/api/devices", self.base_url);
        let resp = self
            .auth(self.http.get(&url))
            .send()
            .await
            .with_context(|| format!("Failed to reach Hub at {url}"))?;
        if !resp.status().is_success() {
            bail!("Hub returned HTTP {} for {url}", resp.status());
        }
        Ok(resp.json().await?)
    }

    pub async fn claim(&self, device: &str) -> Result<Value> {
        let url = format!(
            "{}/api/devices/{}/claim",
            self.base_url,
            encode_path_segment(device)
        );
        let resp = self
            .auth(self.http.post(&url).json(&json!({ "owner": self.owner })))
            .send()
            .await?;
        parse_hub_json_response(resp, "claim").await
    }

    pub async fn release(&self, device: &str) -> Result<Value> {
        let url = format!(
            "{}/api/devices/{}/release",
            self.base_url,
            encode_path_segment(device)
        );
        let resp = self
            .auth(self.http.post(&url).json(&json!({ "owner": self.owner })))
            .send()
            .await?;
        parse_hub_json_response(resp, "release").await
    }

    pub async fn command(&self, device: &str, cmd: NodeCommand) -> Result<NodeCommandResult> {
        let url = format!(
            "{}/api/devices/{}/command",
            self.base_url,
            encode_path_segment(device)
        );
        let resp = self
            .auth(
                self.http
                    .post(&url)
                    .query(&[("owner", &self.owner)])
                    .json(&cmd),
            )
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            bail!("Hub command error (HTTP {status}): {body}");
        }
        Ok(resp.json().await?)
    }

    pub async fn request_human_help(&self, device: &str, reason: &str) -> Result<Value> {
        let url = format!(
            "{}/api/devices/{}/help",
            self.base_url,
            encode_path_segment(device)
        );
        let resp = self
            .auth(self.http.post(&url).json(&json!({ "reason": reason })))
            .send()
            .await?;
        parse_hub_json_response(resp, "request_human_help").await
    }

    pub async fn dfs_list(&self) -> Result<Value> {
        let url = format!("{}/api/files", self.base_url);
        let resp = self.auth(self.http.get(&url)).send().await?;
        if !resp.status().is_success() {
            bail!("Hub DFS list failed: HTTP {}", resp.status());
        }
        Ok(resp.json().await?)
    }

    pub async fn dfs_read(&self, name: &str) -> Result<String> {
        validate_dfs_name(name)?;
        let url = format!("{}/api/files/{}", self.base_url, encode_path_segment(name));
        let mut resp = self.auth(self.http.get(&url)).send().await?;
        if !resp.status().is_success() {
            bail!("Hub DFS read '{}' failed: HTTP {}", name, resp.status());
        }
        let mut buf = Vec::new();
        let mut truncated = false;
        while let Some(chunk) = resp.chunk().await? {
            let remaining = MAX_DFS_DOWNLOAD_BYTES.saturating_sub(buf.len());
            if chunk.len() > remaining {
                buf.extend_from_slice(&chunk[..remaining]);
                truncated = true;
                break;
            }
            buf.extend_from_slice(&chunk);
        }
        let mut text = String::from_utf8_lossy(&buf).into_owned();
        if truncated {
            text.push_str(&format!(
                "\n... (download capped at {MAX_DFS_DOWNLOAD_BYTES} bytes)"
            ));
        }
        Ok(text)
    }

    pub async fn dfs_write(&self, name: &str, content: String) -> Result<Value> {
        validate_dfs_name(name)?;
        let url = format!("{}/api/files/{}", self.base_url, encode_path_segment(name));
        let resp = self.auth(self.http.put(&url).body(content)).send().await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            bail!("Hub DFS write '{}' failed: HTTP {status} {body}", name);
        }
        Ok(resp.json().await?)
    }
}

async fn parse_hub_json_response(resp: reqwest::Response, op: &str) -> Result<Value> {
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if let Ok(val) = serde_json::from_str::<Value>(&body) {
        if !status.is_success() && val.get("ok").is_none() {
            return Ok(json!({ "ok": false, "status": status.as_u16(), "body": val }));
        }
        return Ok(val);
    }
    if !status.is_success() {
        bail!("Hub {op} failed (HTTP {status}): {body}");
    }
    bail!("Hub {op} returned invalid JSON: {body}")
}

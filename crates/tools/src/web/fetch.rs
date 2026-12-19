use std::net::IpAddr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use reqwest::{Client, Url, redirect};
use rustcode_core::{Tool, ToolContext, ToolOutput};
use serde_json::{Value, json};

use super::html::{html_to_clean_text, looks_like_html};

const MAX_BODY_BYTES: usize = 24_000;
const MAX_FETCH_DOWNLOAD_BYTES: usize = 2 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

pub struct WebFetchTool {
    client: Client,
}

impl Default for WebFetchTool {
    fn default() -> Self {
        Self::new()
    }
}

impl WebFetchTool {
    pub fn new() -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(redirect::Policy::none())
            .user_agent("Mozilla/5.0 (compatible; rustcode/0.1)")
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { client }
    }
}

fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0b1100_0000) == 0b0100_0000)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| is_disallowed_ip(IpAddr::V4(v4)))
        }
    }
}

async fn validate_fetch_url(raw_url: &str) -> Result<Url> {
    let parsed = Url::parse(raw_url).with_context(|| format!("Invalid URL '{raw_url}'"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("URL must use http:// or https://");
    }
    let allow_private = std::env::var("RUSTCODE_ALLOW_PRIVATE_FETCH")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
        .unwrap_or(false);
    if allow_private {
        return Ok(parsed);
    }

    let Some(host) = parsed.host_str() else {
        bail!("URL is missing host");
    };
    let lower_host = host.to_ascii_lowercase();
    if lower_host == "localhost" || lower_host.ends_with(".localhost") {
        bail!("Access denied: fetching loopback/local address '{host}' is blocked");
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if is_disallowed_ip(ip) {
            bail!("Access denied: fetching private/local IP '{ip}' is blocked");
        }
        return Ok(parsed);
    }
    let addrs = tokio::net::lookup_host((host, port))
        .await
        .with_context(|| format!("Failed to resolve host '{host}'"))?;
    for addr in addrs {
        if is_disallowed_ip(addr.ip()) {
            bail!(
                "Access denied: host '{host}' resolves to private/local IP '{}'",
                addr.ip()
            );
        }
    }
    Ok(parsed)
}

async fn read_bounded_response(mut resp: reqwest::Response, max_bytes: usize) -> Result<String> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        let remaining = max_bytes.saturating_sub(buf.len());
        if chunk.len() >= remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[async_trait]
impl Tool for WebFetchTool {
    fn name(&self) -> &str {
        "web_fetch"
    }

    fn description(&self) -> &str {
        "Fetch and clean readable text content from a specific HTTP(S) URL (strips HTML scripts/styles automatically). Use `web_search` for search queries."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "HTTP or HTTPS URL to fetch."
                },
                "raw": {
                    "type": "boolean",
                    "description": "Return raw response without HTML stripping (default false)."
                }
            },
            "required": ["url"]
        })
    }

    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(url) = input.get("url").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: url"));
        };
        let raw = input.get("raw").and_then(|v| v.as_bool()).unwrap_or(false);

        let mut current = match validate_fetch_url(url).await {
            Ok(u) => u,
            Err(e) => return Ok(ToolOutput::err(format!("{e}"))),
        };

        let mut resp = None;
        for _ in 0..=MAX_REDIRECTS {
            let r = self
                .client
                .get(current.clone())
                .send()
                .await
                .with_context(|| format!("Failed to fetch '{current}'"))?;
            if r.status().is_redirection()
                && let Some(loc) = r
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
            {
                let next_url = current
                    .join(loc)
                    .with_context(|| format!("Invalid redirect URL '{loc}'"))?;
                current = match validate_fetch_url(next_url.as_str()).await {
                    Ok(u) => u,
                    Err(e) => return Ok(ToolOutput::err(format!("{e}"))),
                };
                continue;
            }
            resp = Some(r);
            break;
        }
        let Some(resp) = resp else {
            return Ok(ToolOutput::err(format!(
                "Too many redirects fetching '{url}'"
            )));
        };

        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let text = read_bounded_response(resp, MAX_FETCH_DOWNLOAD_BYTES)
            .await
            .unwrap_or_default();

        if !status.is_success() {
            return Ok(ToolOutput::err(format!("HTTP {status} fetching {current}")));
        }

        let cleaned = if !raw && (content_type.contains("text/html") || looks_like_html(&text)) {
            html_to_clean_text(&text)
        } else {
            text
        };

        let body = if cleaned.len() > MAX_BODY_BYTES {
            format!(
                "{}\n... (truncated at {} bytes)",
                &cleaned[..cleaned.floor_char_boundary(MAX_BODY_BYTES)],
                MAX_BODY_BYTES
            )
        } else {
            cleaned
        };

        Ok(ToolOutput::ok(body))
    }
}

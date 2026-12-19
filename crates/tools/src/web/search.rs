use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use reqwest::Client;
use rustcode_core::{Tool, ToolContext, ToolOutput};
use serde_json::{Value, json};

use super::html::{decode_html_entities, html_to_clean_text};

pub struct WebSearchTool {
    client: Client,
}

impl Default for WebSearchTool {
    fn default() -> Self {
        Self::new()
    }
}

impl WebSearchTool {
    pub fn new() -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36")
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { client }
    }

    async fn search_custom_api(&self, api_base: &str, query: &str, limit: usize) -> Result<String> {
        let resp = self
            .client
            .get(api_base)
            .query(&[("q", query), ("format", "json")])
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("Custom search API returned HTTP {}", resp.status());
        }
        let val: Value = resp.json().await?;
        let mut lines = Vec::new();
        if let Some(arr) = val.get("results").and_then(|v| v.as_array()) {
            for (idx, item) in arr.iter().take(limit).enumerate() {
                let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
                let url = item.get("url").and_then(|v| v.as_str()).unwrap_or("");
                let snippet = item
                    .get("content")
                    .or_else(|| item.get("snippet"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                lines.push(format!(
                    "{}. {}\n   URL: {}\n   {}",
                    idx + 1,
                    title,
                    url,
                    snippet
                ));
            }
        }
        Ok(lines.join("\n\n"))
    }

    async fn search_brave_api(&self, api_key: &str, query: &str, limit: usize) -> Result<String> {
        let resp = self
            .client
            .get("https://api.search.brave.com/res/v1/web/search")
            .header("X-Subscription-Token", api_key)
            .header("Accept", "application/json")
            .query(&[("q", query), ("count", &limit.to_string())])
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("Brave Search returned HTTP {}", resp.status());
        }
        let val: Value = resp.json().await?;
        let mut lines = Vec::new();
        if let Some(arr) = val.pointer("/web/results").and_then(|v| v.as_array()) {
            for (idx, item) in arr.iter().take(limit).enumerate() {
                let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
                let url = item.get("url").and_then(|v| v.as_str()).unwrap_or("");
                let desc = item
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                lines.push(format!(
                    "{}. {}\n   URL: {}\n   {}",
                    idx + 1,
                    title,
                    url,
                    desc
                ));
            }
        }
        Ok(lines.join("\n\n"))
    }

    async fn search_tavily_api(&self, api_key: &str, query: &str, limit: usize) -> Result<String> {
        let resp = self
            .client
            .post("https://api.tavily.com/search")
            .json(&json!({
                "api_key": api_key,
                "query": query,
                "max_results": limit,
                "include_answer": true
            }))
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("Tavily returned HTTP {}", resp.status());
        }
        let val: Value = resp.json().await?;
        let mut lines = Vec::new();
        if let Some(ans) = val.get("answer").and_then(|v| v.as_str())
            && !ans.trim().is_empty()
        {
            lines.push(format!("Summary: {}", ans.trim()));
        }
        if let Some(arr) = val.get("results").and_then(|v| v.as_array()) {
            for (idx, item) in arr.iter().take(limit).enumerate() {
                let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
                let url = item.get("url").and_then(|v| v.as_str()).unwrap_or("");
                let content = item.get("content").and_then(|v| v.as_str()).unwrap_or("");
                lines.push(format!(
                    "{}. {}\n   URL: {}\n   {}",
                    idx + 1,
                    title,
                    url,
                    content
                ));
            }
        }
        Ok(lines.join("\n\n"))
    }

    async fn search_wikipedia_fallback(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(String, String, String)>> {
        let lang = if query
            .chars()
            .any(|c| ('\u{AC00}'..='\u{D7A3}').contains(&c))
        {
            "ko"
        } else {
            "en"
        };
        let url = format!("https://{lang}.wikipedia.org/w/api.php");
        let resp = self
            .client
            .get(&url)
            .query(&[
                ("action", "query"),
                ("list", "search"),
                ("srsearch", query),
                ("srlimit", &limit.to_string()),
                ("format", "json"),
            ])
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("Wikipedia API returned HTTP {}", resp.status());
        }
        let val: Value = resp.json().await?;
        let mut out = Vec::new();
        if let Some(arr) = val.pointer("/query/search").and_then(|v| v.as_array()) {
            for item in arr.iter().take(limit) {
                let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
                let snippet =
                    html_to_clean_text(item.get("snippet").and_then(|v| v.as_str()).unwrap_or(""));
                let page_url = format!(
                    "https://{lang}.wikipedia.org/wiki/{}",
                    percent_encode_wiki_title(&title.replace(' ', "_"))
                );
                if !title.is_empty() {
                    out.push((title.to_string(), page_url, snippet));
                }
            }
        }
        Ok(out)
    }

    async fn search_ddg_lite(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(String, String, String)>> {
        let resp = self
            .client
            .get("https://lite.duckduckgo.com/lite/")
            .query(&[("q", query)])
            .send()
            .await
            .context("Failed to reach DuckDuckGo Lite")?;
        if !resp.status().is_success() {
            bail!("Search endpoint returned HTTP {}", resp.status());
        }
        let html = resp.text().await.unwrap_or_default();
        Ok(parse_ddg_lite_results(&html, limit))
    }

    async fn search_ddg_html(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(String, String, String)>> {
        let resp = self
            .client
            .get("https://html.duckduckgo.com/html/")
            .query(&[("q", query)])
            .send()
            .await
            .context("Failed to reach DuckDuckGo HTML")?;
        if !resp.status().is_success() {
            bail!("Search endpoint returned HTTP {}", resp.status());
        }
        let html = resp.text().await.unwrap_or_default();
        Ok(parse_ddg_html_results(&html, limit))
    }
}

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &str {
        "web_search"
    }

    fn description(&self) -> &str {
        "Search the live web for current information, news, docs, or answers. Returns concise titles, URLs, and snippets."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Search query string."
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of results to return (1..10, default 6)."
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(query) = input.get("query").and_then(|v| v.as_str()).map(str::trim) else {
            return Ok(ToolOutput::err("Missing required parameter: query"));
        };
        if query.is_empty() {
            return Ok(ToolOutput::err("query cannot be empty"));
        }
        let limit = input
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(6)
            .clamp(1, 10) as usize;

        let mut errors: Vec<String> = Vec::new();
        let mut any_succeeded = false;

        if let Ok(custom_url) = std::env::var("RUSTCODE_SEARCH_API_URL")
            && !custom_url.trim().is_empty()
        {
            match self.search_custom_api(&custom_url, query, limit).await {
                Ok(text) if !text.is_empty() => return Ok(ToolOutput::ok(text)),
                Ok(_) => any_succeeded = true,
                Err(e) => errors.push(format!("custom_api: {e:#}")),
            }
        }

        if let Ok(brave_key) = std::env::var("BRAVE_SEARCH_API_KEY")
            && !brave_key.trim().is_empty()
        {
            match self.search_brave_api(brave_key.trim(), query, limit).await {
                Ok(text) if !text.is_empty() => return Ok(ToolOutput::ok(text)),
                Ok(_) => any_succeeded = true,
                Err(e) => errors.push(format!("brave: {e:#}")),
            }
        }

        if let Ok(tavily_key) = std::env::var("TAVILY_API_KEY")
            && !tavily_key.trim().is_empty()
        {
            match self
                .search_tavily_api(tavily_key.trim(), query, limit)
                .await
            {
                Ok(text) if !text.is_empty() => return Ok(ToolOutput::ok(text)),
                Ok(_) => any_succeeded = true,
                Err(e) => errors.push(format!("tavily: {e:#}")),
            }
        }

        let mut results = match self.search_ddg_lite(query, limit).await {
            Ok(r) => {
                any_succeeded = true;
                r
            }
            Err(e) => {
                errors.push(format!("ddg_lite: {e:#}"));
                Vec::new()
            }
        };
        if results.is_empty() {
            match self.search_ddg_html(query, limit).await {
                Ok(r) => {
                    any_succeeded = true;
                    results = r;
                }
                Err(e) => errors.push(format!("ddg_html: {e:#}")),
            }
        }
        if results.is_empty() {
            match self.search_wikipedia_fallback(query, limit).await {
                Ok(r) => {
                    any_succeeded = true;
                    results = r;
                }
                Err(e) => errors.push(format!("wikipedia: {e:#}")),
            }
        }

        if results.is_empty() {
            if !any_succeeded && !errors.is_empty() {
                return Ok(ToolOutput::err(format!(
                    "All web search backends failed for '{query}': {}",
                    errors.join(" | ")
                )));
            }
            return Ok(ToolOutput::ok(format!(
                "No web search results extracted for '{query}'. Try a simpler query or fetch a specific known URL with `web_fetch`."
            )));
        }

        let formatted: Vec<String> = results
            .into_iter()
            .enumerate()
            .map(|(i, (title, url, snippet))| {
                if snippet.is_empty() {
                    format!("{}. {}\n   URL: {}", i + 1, title, url)
                } else {
                    format!("{}. {}\n   URL: {}\n   {}", i + 1, title, url, snippet)
                }
            })
            .collect();
        Ok(ToolOutput::ok(formatted.join("\n\n")))
    }
}

pub fn parse_ddg_lite_results(html: &str, limit: usize) -> Vec<(String, String, String)> {
    parse_ddg_entries(html, limit, "result-link", "result-snippet", &["</td>"])
}

pub fn parse_ddg_html_results(html: &str, limit: usize) -> Vec<(String, String, String)> {
    parse_ddg_entries(
        html,
        limit,
        "result__a",
        "result__snippet",
        &["</a>", "</div>"],
    )
}

fn parse_ddg_entries(
    html: &str,
    limit: usize,
    link_marker: &str,
    snippet_marker: &str,
    snippet_closers: &[&str],
) -> Vec<(String, String, String)> {
    let mut results = Vec::new();
    let mut cursor = 0;

    while results.len() < limit {
        let Some(pos) = html[cursor..].find(link_marker) else {
            break;
        };
        let abs = cursor + pos;
        let tag_start = html[..abs].rfind('<').unwrap_or(abs);
        let Some(tag_end_rel) = html[tag_start..].find('>') else {
            break;
        };
        let tag_end = tag_start + tag_end_rel;
        let open_tag = &html[tag_start..=tag_end];
        let href = extract_attr(open_tag, "href")
            .map(|u| unwrap_ddg_redirect(&decode_html_entities(&u)))
            .unwrap_or_default();

        let Some(close_rel) = html[tag_end + 1..].find("</a>") else {
            break;
        };
        let title = html_to_clean_text(&html[tag_end + 1..tag_end + 1 + close_rel]);
        cursor = tag_end + 1 + close_rel + 4;

        let next_link = html[cursor..]
            .find(link_marker)
            .unwrap_or(html.len() - cursor);
        let window = &html[cursor..cursor + next_link];
        let snippet = window
            .find(snippet_marker)
            .and_then(|s_pos| {
                let gt = window[s_pos..].find('>')?;
                let body_start = s_pos + gt + 1;
                let end = snippet_closers
                    .iter()
                    .find_map(|closer| window[body_start..].find(closer))
                    .unwrap_or(window.len() - body_start);
                Some(html_to_clean_text(&window[body_start..body_start + end]))
            })
            .unwrap_or_default();

        if !title.is_empty() && !href.is_empty() {
            results.push((title, href, snippet));
        }
    }
    results
}

fn percent_encode_wiki_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~' | b':' | b'(' | b')');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn extract_attr(tag: &str, attr: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let pat = format!("{attr}={quote}");
        if let Some(idx) = tag.find(&pat) {
            let start = idx + pat.len();
            if let Some(end) = tag[start..].find(quote) {
                return Some(tag[start..start + end].to_string());
            }
        }
    }
    None
}

fn unwrap_ddg_redirect(url: &str) -> String {
    let normalized = if url.starts_with("//") {
        format!("https:{url}")
    } else {
        url.to_string()
    };
    if let Ok(parsed) = reqwest::Url::parse(&normalized)
        && let Some((_, target)) = parsed.query_pairs().find(|(k, _)| k == "uddg")
    {
        return target.into_owned();
    }
    normalized
}

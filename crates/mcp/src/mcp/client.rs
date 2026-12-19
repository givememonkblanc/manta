use anyhow::{Result, bail};
use async_trait::async_trait;
use rustcode_core::ToolDefinition;
use serde_json::{Value, json};

/// Client interface for external Model Context Protocol (MCP) servers.
#[async_trait]
pub trait McpClient: Send + Sync {
    async fn list_tools(&self) -> Result<Vec<ToolDefinition>>;
    async fn call_tool(&self, name: &str, arguments: Value) -> Result<String>;
}

pub fn parse_tools_list(result: &Value) -> Vec<ToolDefinition> {
    let Some(arr) = result.get("tools").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?.to_string();
            let description = item
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let parameters = item
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            Some(ToolDefinition {
                name,
                description,
                parameters,
            })
        })
        .collect()
}

pub fn parse_tool_call_output(result: &Value) -> Result<String> {
    let is_error = result
        .get("isError")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let text = if let Some(arr) = result.get("content").and_then(|v| v.as_array()) {
        let parts: Vec<String> = arr
            .iter()
            .map(|block| {
                if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                    t.to_string()
                } else {
                    block.to_string()
                }
            })
            .collect();
        parts.join("\n")
    } else {
        result.to_string()
    };

    if is_error {
        bail!("MCP tool error: {text}");
    }
    Ok(text)
}

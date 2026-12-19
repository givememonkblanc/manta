use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use rustcode_core::{
    McpServerSpec, McpTransportSpec, RiskLevel, Tool, ToolContext, ToolDefinition, ToolOutput,
    ToolRegistry,
};
use serde_json::Value;

use crate::client::McpClient;
use crate::http::HttpMcpClient;
use crate::stdio::StdioMcpClient;

/// Wraps a single remote/external MCP tool as a native `rustcode_core::Tool`.
pub struct McpToolAdapter {
    qualified_name: String,
    remote_name: String,
    description: String,
    parameters: Value,
    client: Arc<dyn McpClient>,
}

fn sanitize_tool_ident(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "tool".to_string()
    } else {
        cleaned
    }
}

fn qualify_mcp_tool_name(server_name: &str, tool_name: &str) -> String {
    let safe_server = sanitize_tool_ident(server_name);
    let safe_tool = sanitize_tool_ident(tool_name);
    let full = format!("mcp__{safe_server}__{safe_tool}");
    if full.len() <= 64 {
        return full;
    }
    // Deterministically fold a short hash suffix so truncated names fit OpenAI/Anthropic 64-char limit.
    let mut hash: u64 = 14695981039346656037;
    for b in format!("{server_name}\0{tool_name}").as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(1099511628211);
    }
    let suffix = format!("_{:08x}", (hash & 0xffff_ffff) as u32);
    let prefix_len = 64 - suffix.len();
    format!("{}{}", &full[..prefix_len], suffix)
}

impl McpToolAdapter {
    pub fn new(server_name: &str, def: ToolDefinition, client: Arc<dyn McpClient>) -> Self {
        Self::with_qualified_name(
            qualify_mcp_tool_name(server_name, &def.name),
            server_name,
            def,
            client,
        )
    }

    fn with_qualified_name(
        qualified_name: String,
        server_name: &str,
        def: ToolDefinition,
        client: Arc<dyn McpClient>,
    ) -> Self {
        Self {
            qualified_name,
            remote_name: def.name,
            description: format!("[MCP:{server_name}] {}", def.description),
            parameters: def.parameters,
            client,
        }
    }
}

#[async_trait]
impl Tool for McpToolAdapter {
    fn name(&self) -> &str {
        &self.qualified_name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters_schema(&self) -> Value {
        self.parameters.clone()
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Execute
    }

    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        match self.client.call_tool(&self.remote_name, input).await {
            Ok(text) => Ok(ToolOutput::ok(text)),
            Err(err) => Ok(ToolOutput::err(format!("{err:#}"))),
        }
    }
}

/// Connects all configured MCP servers, discovers their tools, and registers them in `registry`.
/// Returns human-readable status notices (failures are non-fatal so startup stays resilient).
pub async fn connect_and_register_mcp_servers(
    specs: &[McpServerSpec],
    registry: &mut ToolRegistry,
) -> Vec<String> {
    let mut notices = Vec::new();

    for spec in specs {
        let client_res: Result<Arc<dyn McpClient>> = match &spec.transport {
            McpTransportSpec::Stdio { command, args, env } => {
                StdioMcpClient::connect(command, args, env)
                    .await
                    .map(|c| Arc::new(c) as Arc<dyn McpClient>)
            }
            McpTransportSpec::Http { url, headers } => HttpMcpClient::connect(url, headers)
                .await
                .map(|c| Arc::new(c) as Arc<dyn McpClient>),
        };

        let client = match client_res {
            Ok(c) => c,
            Err(err) => {
                notices.push(format!(
                    "MCP server '{}' failed to connect: {err:#}",
                    spec.name
                ));
                continue;
            }
        };

        match client.list_tools().await {
            Ok(tools) => {
                let count = tools.len();
                for def in tools {
                    let base = qualify_mcp_tool_name(&spec.name, &def.name);
                    let mut candidate = base.clone();
                    let mut suffix = 2usize;
                    while registry.get(&candidate).is_some() {
                        let tag = format!("_{suffix}");
                        let cut = 64usize.saturating_sub(tag.len()).min(base.len());
                        candidate = format!("{}{}", &base[..cut], tag);
                        suffix += 1;
                    }
                    registry.register(McpToolAdapter::with_qualified_name(
                        candidate,
                        &spec.name,
                        def,
                        Arc::clone(&client),
                    ));
                }
                notices.push(format!(
                    "MCP server '{}' connected ({count} tool(s) loaded).",
                    spec.name
                ));
            }
            Err(err) => {
                notices.push(format!(
                    "MCP server '{}' connected but tools/list failed: {err:#}",
                    spec.name
                ));
            }
        }
    }

    notices
}

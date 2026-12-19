use anyhow::Result;
use async_trait::async_trait;
use rustcode_core::{RiskLevel, Tool, ToolContext, ToolOutput};
use serde_json::{Value, json};

use super::client::HubClient;

const MAX_DFS_READ_BYTES: usize = 32_000;

pub(super) struct RequestHumanHelpTool(pub HubClient);

#[async_trait]
impl Tool for RequestHumanHelpTool {
    fn name(&self) -> &str {
        "request_human_help"
    }

    fn description(&self) -> &str {
        "Highlight a device in the rustcode-hub Control Room and notify the human operator when login, 2FA, CAPTCHA, or manual confirmation is required."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::ReadOnly
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "device": { "type": "string", "description": "Device name or node_id needing human action." },
                "reason": { "type": "string", "description": "Clear explanation of what the human needs to click/enter." }
            },
            "required": ["device", "reason"]
        })
    }

    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(device) = input.get("device").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: device"));
        };
        let Some(reason) = input.get("reason").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: reason"));
        };
        let res = self.0.request_human_help(device, reason).await?;
        let ok = res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        if ok {
            Ok(ToolOutput::ok(format!(
                "Flagged '{}' in Control Room for human intervention: {}. Pause and wait for the user to confirm completion.",
                device, reason
            )))
        } else {
            Ok(ToolOutput::err(serde_json::to_string_pretty(&res)?))
        }
    }
}

pub(super) struct DfsListTool(pub HubClient);

#[async_trait]
impl Tool for DfsListTool {
    fn name(&self) -> &str {
        "dfs_list"
    }

    fn description(&self) -> &str {
        "List files stored in rustcode-hub's Shared DFS (accessible across all personal devices and AI agents)."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::ReadOnly
    }

    fn parameters_schema(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(&self, _input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let val = self.0.dfs_list().await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&val)?))
    }
}

pub(super) struct DfsReadTool(pub HubClient);

#[async_trait]
impl Tool for DfsReadTool {
    fn name(&self) -> &str {
        "dfs_read"
    }

    fn description(&self) -> &str {
        "Read a text file from rustcode-hub's Shared DFS."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::ReadOnly
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Filename in Shared DFS." }
            },
            "required": ["name"]
        })
    }

    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(name) = input.get("name").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: name"));
        };
        let mut text = self.0.dfs_read(name).await?;
        if text.len() > MAX_DFS_READ_BYTES {
            let cut = text.floor_char_boundary(MAX_DFS_READ_BYTES);
            text = format!(
                "{}\n... (truncated at {} bytes)",
                &text[..cut],
                MAX_DFS_READ_BYTES
            );
        }
        Ok(ToolOutput::ok(text))
    }
}

pub(super) struct DfsWriteTool(pub HubClient);

#[async_trait]
impl Tool for DfsWriteTool {
    fn name(&self) -> &str {
        "dfs_write"
    }

    fn description(&self) -> &str {
        "Write or update a file in rustcode-hub's Shared DFS so other devices/agents can read it."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Write
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Filename in Shared DFS (no path separators)." },
                "content": { "type": "string", "description": "File text content to upload." }
            },
            "required": ["name", "content"]
        })
    }

    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(name) = input.get("name").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: name"));
        };
        let Some(content) = input.get("content").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: content"));
        };
        let res = self.0.dfs_write(name, content.to_string()).await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&res)?))
    }
}

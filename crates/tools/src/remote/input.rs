use anyhow::Result;
use async_trait::async_trait;
use rustcode_core::{RiskLevel, Tool, ToolContext, ToolOutput};
use rustcode_protocol::NodeCommand;
use serde_json::{Value, json};

use super::client::HubClient;
use crate::shell::detect_catastrophic_command;

pub(super) struct DeviceClickTool(pub HubClient);

#[async_trait]
impl Tool for DeviceClickTool {
    fn name(&self) -> &str {
        "device_click"
    }
    fn description(&self) -> &str {
        "Click or tap at (x, y) coordinates on a remote device's screen."
    }
    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Execute
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "device": { "type": "string" },
                "x": { "type": "integer" },
                "y": { "type": "integer" },
                "button": { "type": "string", "enum": ["left", "right", "middle"] }
            },
            "required": ["device", "x", "y"]
        })
    }
    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(dev) = input.get("device").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing parameter: device"));
        };
        let Some(x_raw) = input.get("x").and_then(|v| v.as_i64()) else {
            return Ok(ToolOutput::err("Missing required integer parameter: x"));
        };
        let Some(y_raw) = input.get("y").and_then(|v| v.as_i64()) else {
            return Ok(ToolOutput::err("Missing required integer parameter: y"));
        };
        let Ok(x) = i32::try_from(x_raw) else {
            return Ok(ToolOutput::err("Parameter 'x' out of i32 range"));
        };
        let Ok(y) = i32::try_from(y_raw) else {
            return Ok(ToolOutput::err("Parameter 'y' out of i32 range"));
        };
        let button = input
            .get("button")
            .and_then(|v| v.as_str())
            .unwrap_or("left");
        if !matches!(button, "left" | "right" | "middle") {
            return Ok(ToolOutput::err(format!(
                "Invalid button '{button}': expected 'left', 'right', or 'middle'"
            )));
        }
        let res = self
            .0
            .command(
                dev,
                NodeCommand::Click {
                    x,
                    y,
                    button: button.to_string(),
                },
            )
            .await?;
        Ok(ToolOutput {
            unknown_effect: false,
            content: res.output,
            is_error: !res.ok,
            exit_code: None,
            images: Vec::new(),
        })
    }
}

pub(super) struct DeviceTypeTool(pub HubClient);

#[async_trait]
impl Tool for DeviceTypeTool {
    fn name(&self) -> &str {
        "device_type"
    }
    fn description(&self) -> &str {
        "Type text into the currently focused window on a remote device."
    }
    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Execute
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "device": { "type": "string" },
                "text": { "type": "string" }
            },
            "required": ["device", "text"]
        })
    }
    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(dev) = input.get("device").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing parameter: device"));
        };
        let Some(text) = input.get("text").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing parameter: text"));
        };
        let res = self
            .0
            .command(
                dev,
                NodeCommand::TypeText {
                    text: text.to_string(),
                },
            )
            .await?;
        Ok(ToolOutput {
            unknown_effect: false,
            content: res.output,
            is_error: !res.ok,
            exit_code: None,
            images: Vec::new(),
        })
    }
}

pub(super) struct DeviceKeyTool(pub HubClient);

#[async_trait]
impl Tool for DeviceKeyTool {
    fn name(&self) -> &str {
        "device_key"
    }
    fn description(&self) -> &str {
        "Send a key press or shortcut (e.g. 'Return', 'ctrl+l', 'KEYCODE_HOME') to a remote device."
    }
    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Execute
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "device": { "type": "string" },
                "key": { "type": "string" }
            },
            "required": ["device", "key"]
        })
    }
    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(dev) = input.get("device").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing parameter: device"));
        };
        let Some(key) = input.get("key").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing parameter: key"));
        };
        let res = self
            .0
            .command(
                dev,
                NodeCommand::KeyPress {
                    key: key.to_string(),
                },
            )
            .await?;
        Ok(ToolOutput {
            unknown_effect: false,
            content: res.output,
            is_error: !res.ok,
            exit_code: None,
            images: Vec::new(),
        })
    }
}

pub(super) struct DeviceShellTool(pub HubClient);

#[async_trait]
impl Tool for DeviceShellTool {
    fn name(&self) -> &str {
        "device_shell"
    }
    fn description(&self) -> &str {
        "Execute a shell command directly on a remote device node."
    }
    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Execute
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "device": { "type": "string" },
                "command": { "type": "string" },
                "timeout_secs": { "type": "integer" }
            },
            "required": ["device", "command"]
        })
    }
    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(dev) = input.get("device").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing parameter: device"));
        };
        let Some(command) = input.get("command").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing parameter: command"));
        };
        if let Some(reason) = detect_catastrophic_command(command) {
            return Ok(ToolOutput::err(format!(
                "Blocked dangerous remote shell command ({reason}): {command}"
            )));
        }
        let timeout_secs = input
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .unwrap_or(60)
            .clamp(1, 180);
        let res = self
            .0
            .command(
                dev,
                NodeCommand::Shell {
                    command: command.to_string(),
                    timeout_secs,
                },
            )
            .await?;
        Ok(ToolOutput {
            unknown_effect: false,
            content: res.output,
            is_error: !res.ok,
            exit_code: None,
            images: Vec::new(),
        })
    }
}

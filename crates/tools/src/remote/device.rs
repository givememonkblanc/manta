use anyhow::Result;
use async_trait::async_trait;
use rustcode_core::{ImageAttachment, RiskLevel, Tool, ToolContext, ToolOutput};
use rustcode_protocol::NodeCommand;
use serde_json::{Value, json};

use super::client::HubClient;

pub(super) struct ListDevicesTool(pub HubClient);

#[async_trait]
impl Tool for ListDevicesTool {
    fn name(&self) -> &str {
        "list_devices"
    }
    fn description(&self) -> &str {
        "List all connected personal computers, Raspberry Pis, and Android devices in the rustcode Hub."
    }
    fn parameters_schema(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }
    async fn execute(&self, _input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let devices = self.0.list_devices().await?;
        if devices.is_empty() {
            return Ok(ToolOutput::ok("No remote devices are currently connected."));
        }
        let lines: Vec<String> = devices
            .iter()
            .map(|d| {
                let lease = d.leased_by.as_deref().unwrap_or("free");
                format!(
                    "- {} (id={}, kind={:?}, os={}/{}, tags=[{}], lease={})",
                    d.capabilities.name,
                    d.capabilities.node_id,
                    d.capabilities.kind,
                    d.capabilities.os,
                    d.capabilities.arch,
                    d.capabilities.tags.join(","),
                    lease
                )
            })
            .collect();
        Ok(ToolOutput::ok(lines.join("\n")))
    }
}

pub(super) struct ClaimDeviceTool(pub HubClient);

#[async_trait]
impl Tool for ClaimDeviceTool {
    fn name(&self) -> &str {
        "claim_device"
    }
    fn description(&self) -> &str {
        "Exclusively lease a connected device by name, id, or tag so no other agent interferes with its screen."
    }
    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Execute
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "device": { "type": "string", "description": "Device name, id, or tag (e.g. 'home-pc', 'android')." }
            },
            "required": ["device"]
        })
    }
    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(dev) = input.get("device").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: device"));
        };
        let res = self.0.claim(dev).await?;
        let ok = res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        let body = serde_json::to_string_pretty(&res)?;
        if ok {
            Ok(ToolOutput::ok(body))
        } else {
            Ok(ToolOutput::err(body))
        }
    }
}

pub(super) struct ReleaseDeviceTool(pub HubClient);

#[async_trait]
impl Tool for ReleaseDeviceTool {
    fn name(&self) -> &str {
        "release_device"
    }
    fn description(&self) -> &str {
        "Release a previously leased remote device back to the pool."
    }
    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Execute
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "device": { "type": "string", "description": "Device name or id to release." }
            },
            "required": ["device"]
        })
    }
    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(dev) = input.get("device").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: device"));
        };
        let res = self.0.release(dev).await?;
        let ok = res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        let body = serde_json::to_string_pretty(&res)?;
        if ok {
            Ok(ToolOutput::ok(body))
        } else {
            Ok(ToolOutput::err(body))
        }
    }
}

pub(super) struct DeviceScreenshotTool(pub HubClient);

#[async_trait]
impl Tool for DeviceScreenshotTool {
    fn name(&self) -> &str {
        "device_screenshot"
    }
    fn description(&self) -> &str {
        "Capture the current screen of a remote device and refresh its live Control Room view."
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "device": { "type": "string", "description": "Device name or id." }
            },
            "required": ["device"]
        })
    }
    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(dev) = input.get("device").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: device"));
        };
        let res = self.0.command(dev, NodeCommand::Screenshot).await?;
        let mut images = Vec::new();
        if res.ok
            && let (Some(b64), Some(mime)) = (res.image_base64, res.image_mime)
            && matches!(
                mime.as_str(),
                "image/png" | "image/jpeg" | "image/webp" | "image/gif"
            )
        {
            images.push(ImageAttachment {
                label: format!("screenshot:{dev}"),
                mime_type: mime,
                base64_data: b64,
            });
        }
        Ok(ToolOutput {
            unknown_effect: false,
            content: res.output,
            is_error: !res.ok,
            exit_code: None,
            images,
        })
    }
}

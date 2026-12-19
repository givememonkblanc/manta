mod client;
mod device;
mod dfs;
mod input;

use rustcode_core::ToolRegistry;

use client::HubClient;
use device::{ClaimDeviceTool, DeviceScreenshotTool, ListDevicesTool, ReleaseDeviceTool};
use dfs::{DfsListTool, DfsReadTool, DfsWriteTool, RequestHumanHelpTool};
use input::{DeviceClickTool, DeviceKeyTool, DeviceShellTool, DeviceTypeTool};

/// Registers all remote device, human-help, and Shared DFS tools backed by `rustcode-hub`.
pub fn register_remote_device_tools(registry: &mut ToolRegistry, hub_url: &str, owner: &str) {
    register_remote_device_tools_with_token(registry, hub_url, owner, None);
}

/// Registers remote device, human-help, and Shared DFS tools with optional Bearer token auth.
pub fn register_remote_device_tools_with_token(
    registry: &mut ToolRegistry,
    hub_url: &str,
    owner: &str,
    auth_token: Option<&str>,
) {
    let client = HubClient::new(hub_url, owner, auth_token);
    registry.register(ListDevicesTool(client.clone()));
    registry.register(ClaimDeviceTool(client.clone()));
    registry.register(ReleaseDeviceTool(client.clone()));
    registry.register(DeviceScreenshotTool(client.clone()));
    registry.register(DeviceClickTool(client.clone()));
    registry.register(DeviceTypeTool(client.clone()));
    registry.register(DeviceKeyTool(client.clone()));
    registry.register(DeviceShellTool(client.clone()));
    registry.register(RequestHumanHelpTool(client.clone()));
    registry.register(DfsListTool(client.clone()));
    registry.register(DfsReadTool(client.clone()));
    registry.register(DfsWriteTool(client));
}

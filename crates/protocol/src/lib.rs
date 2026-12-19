use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Desktop,
    RaspberryPi,
    Android,
    Virtual,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceCapabilities {
    pub node_id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub os: String,
    pub arch: String,
    pub tags: Vec<String>,
    pub screen_width: u32,
    pub screen_height: u32,
    pub has_screen: bool,
    pub has_shell: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceView {
    pub capabilities: DeviceCapabilities,
    pub online: bool,
    pub leased_by: Option<String>,
    #[serde(default)]
    pub screen_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_help: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_screenshot_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_screenshot_mime: Option<String>,
}

/// Real-time events pushed from Hub -> Web Control Room clients over `/ws/ui`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum HubUiEvent {
    DevicesChanged,
    ScreenUpdated {
        node_id: String,
        name: String,
        version: u64,
    },
    HumanHelpRequested {
        node_id: String,
        name: String,
        reason: String,
    },
    HumanHelpResolved {
        node_id: String,
        name: String,
    },
    ChatMessage {
        sender: String,
        device: String,
        text: String,
        tool_events: Vec<String>,
    },
    FilesChanged,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum NodeCommand {
    Screenshot,
    Click { x: i32, y: i32, button: String },
    TypeText { text: String },
    KeyPress { key: String },
    Scroll { delta_y: i32 },
    Shell { command: String, timeout_secs: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeCommandResult {
    pub ok: bool,
    pub output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_mime: Option<String>,
}

/// Messages sent from a remote device node -> Hub over Reverse WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeToHub {
    Register {
        capabilities: DeviceCapabilities,
    },
    Heartbeat {
        node_id: String,
    },
    CommandResponse {
        request_id: String,
        result: NodeCommandResult,
    },
}

/// Messages sent from Hub -> remote device node over Reverse WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubToNode {
    Registered {
        node_id: String,
    },
    CommandRequest {
        request_id: String,
        command: NodeCommand,
    },
    Ping,
}

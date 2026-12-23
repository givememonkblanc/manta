use serde_json::{Value, json};

fn tool_def(
    name: &str,
    description: &str,
    read_only: bool,
    properties: Value,
    required: &[&str],
) -> Value {
    let mut schema = json!({
        "type": "object",
        "properties": properties,
    });
    if name.starts_with("device_") && !read_only {
        schema["properties"]["owner"] = json!({"type":"string","description":"Lease owner returned by claim_device, when the target is leased."});
    }
    if !required.is_empty() {
        schema["required"] = json!(required);
    }

    let mut def = json!({
        "name": name,
        "description": description,
        "inputSchema": schema,
    });
    if read_only {
        def["annotations"] = json!({
            "readOnlyHint": true,
            "destructiveHint": false,
            "openWorldHint": false
        });
    }
    def
}

pub fn hub_mcp_tool_definitions() -> Value {
    let device_prop = json!({ "type": "string", "description": "Device node_id, name, or tag." });
    Value::Array(vec![
        tool_def(
            "list_devices",
            "List all online personal devices connected to rustcode-hub (PC, Raspberry Pi, Android, Virtual) with capabilities, screen size, and lease status.",
            true,
            json!({}),
            &[],
        ),
        tool_def(
            "claim_device",
            "Exclusively lease a connected device before sending GUI or shell actions.",
            false,
            json!({
                "device": device_prop,
                "owner": { "type": "string", "description": "Optional lease owner identifier." }
            }),
            &["device"],
        ),
        tool_def(
            "release_device",
            "Release a device lease once done.",
            false,
            json!({
                "device": device_prop,
                "owner": { "type": "string", "description": "Optional lease owner identifier." }
            }),
            &["device"],
        ),
        tool_def(
            "device_screenshot",
            "Capture the current screen of a remote device. Updates the live Control Room wall and returns both a status description and image content when raster.",
            true,
            json!({ "device": device_prop }),
            &["device"],
        ),
        tool_def(
            "device_click",
            "Click mouse or touch screen at (x, y) coordinates on a remote device.",
            false,
            json!({
                "device": device_prop,
                "x": { "type": "integer", "description": "X coordinate in pixels." },
                "y": { "type": "integer", "description": "Y coordinate in pixels." },
                "button": { "type": "string", "description": "Mouse button (left/right/middle). Default: left." }
            }),
            &["device", "x", "y"],
        ),
        tool_def(
            "device_type",
            "Type text on a remote device's active window.",
            false,
            json!({
                "device": device_prop,
                "text": { "type": "string", "description": "Text to type." }
            }),
            &["device", "text"],
        ),
        tool_def(
            "device_key",
            "Press a key or shortcut on a remote device (e.g. Return, Tab, Escape, ctrl+l).",
            false,
            json!({
                "device": device_prop,
                "key": { "type": "string", "description": "Key name or shortcut." }
            }),
            &["device", "key"],
        ),
        tool_def(
            "device_shell",
            "Execute a shell command directly on a remote device (not on the hub host).",
            false,
            json!({
                "device": device_prop,
                "command": { "type": "string", "description": "Shell command to run on the remote device." },
                "timeout_secs": { "type": "integer", "description": "Timeout in seconds (1-180, default 60)." }
            }),
            &["device", "command"],
        ),
        tool_def(
            "request_human_help",
            "Pause and alert the human operator in the Control Room when login, 2FA, CAPTCHA, or human verification appears. Never bypass security checks.",
            false,
            json!({
                "device": device_prop,
                "reason": { "type": "string", "description": "Clear explanation of what needs human intervention." }
            }),
            &["device", "reason"],
        ),
        tool_def(
            "dfs_list",
            "List files stored in rustcode-hub's shared DFS directory accessible across all devices.",
            true,
            json!({}),
            &[],
        ),
        tool_def(
            "dfs_read",
            "Read a text file from rustcode-hub's shared DFS directory.",
            true,
            json!({
                "name": { "type": "string", "description": "Simple filename (no slashes)." }
            }),
            &["name"],
        ),
        tool_def(
            "dfs_write",
            "Write or update a file in rustcode-hub's shared DFS directory.",
            false,
            json!({
                "name": { "type": "string", "description": "Simple filename (no slashes)." },
                "content": { "type": "string", "description": "UTF-8 file content to store." }
            }),
            &["name", "content"],
        ),
    ])
}

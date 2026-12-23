use rustcode_protocol::{HubUiEvent, NodeCommand};
use serde_json::{Value, json};

use crate::server::HubState;

fn mcp_text(text: impl Into<String>, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": text.into() }],
        "isError": is_error
    })
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, Value> {
    args.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| mcp_text(format!("Missing required parameter: {key}"), true))
}

fn req_i64(args: &Value, key: &str) -> Result<i64, Value> {
    args.get(key)
        .and_then(|v| v.as_i64())
        .ok_or_else(|| mcp_text(format!("Missing required integer parameter: {key}"), true))
}

pub async fn execute_hub_mcp_tool(state: &HubState, name: &str, args: Value) -> Value {
    let owner = args.get("owner").and_then(Value::as_str);
    match name {
        "list_devices" => {
            let devices = state.pool.list_devices().await;
            let body = serde_json::to_string_pretty(&devices).unwrap_or_else(|_| "[]".to_string());
            mcp_text(body, false)
        }
        "claim_device" => {
            let dev = match req_str(&args, "device") {
                Ok(v) => v,
                Err(e) => return e,
            };
            let generated = format!("mcp-{}", uuid::Uuid::new_v4().simple());
            let owner = args
                .get("owner")
                .and_then(Value::as_str)
                .unwrap_or(&generated);
            match state.pool.claim_device(dev, owner).await {
                Ok(view) => mcp_text(
                    serde_json::to_string_pretty(&view).unwrap_or_else(|_| "ok".to_string()),
                    false,
                ),
                Err(e) => mcp_text(format!("claim_device failed: {e}"), true),
            }
        }
        "release_device" => {
            let dev = match req_str(&args, "device") {
                Ok(v) => v,
                Err(e) => return e,
            };
            let owner = args.get("owner").and_then(|v| v.as_str());
            match state.pool.release_device(dev, owner).await {
                Ok(n) => mcp_text(format!("Released device '{n}'"), false),
                Err(e) => mcp_text(format!("release_device failed: {e}"), true),
            }
        }
        "device_screenshot" => {
            let dev = match req_str(&args, "device") {
                Ok(v) => v,
                Err(e) => return e,
            };
            match state.pool.send_command(dev, NodeCommand::Screenshot).await {
                Ok(res) => {
                    let mut content = vec![json!({
                        "type": "text",
                        "text": if res.output.is_empty() {
                            format!("Captured screenshot of '{dev}'")
                        } else {
                            res.output.clone()
                        }
                    })];
                    if res.ok
                        && let (Some(b64), Some(mime)) = (&res.image_base64, &res.image_mime)
                    {
                        let norm = mime.trim().to_ascii_lowercase();
                        if matches!(
                            norm.as_str(),
                            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                        ) {
                            content.push(json!({
                                "type": "image",
                                "data": b64,
                                "mimeType": norm
                            }));
                        }
                    }
                    json!({ "content": content, "isError": !res.ok })
                }
                Err(e) => mcp_text(format!("device_screenshot failed: {e}"), true),
            }
        }
        "device_click" => {
            let (dev, x, y) = match (
                req_str(&args, "device"),
                req_i64(&args, "x"),
                req_i64(&args, "y"),
            ) {
                (Ok(d), Ok(x), Ok(y)) => (d, x as i32, y as i32),
                (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => return e,
            };
            let button = args
                .get("button")
                .and_then(|v| v.as_str())
                .unwrap_or("left")
                .to_string();
            send_device_cmd(
                state,
                dev,
                owner,
                "device_click",
                NodeCommand::Click { x, y, button },
            )
            .await
        }
        "device_type" => {
            let (dev, text) = match (req_str(&args, "device"), req_str(&args, "text")) {
                (Ok(d), Ok(t)) => (d, t.to_string()),
                (Err(e), _) | (_, Err(e)) => return e,
            };
            send_device_cmd(
                state,
                dev,
                owner,
                "device_type",
                NodeCommand::TypeText { text },
            )
            .await
        }
        "device_key" => {
            let (dev, key) = match (req_str(&args, "device"), req_str(&args, "key")) {
                (Ok(d), Ok(k)) => (d, k.to_string()),
                (Err(e), _) | (_, Err(e)) => return e,
            };
            send_device_cmd(
                state,
                dev,
                owner,
                "device_key",
                NodeCommand::KeyPress { key },
            )
            .await
        }
        "device_shell" => {
            let (dev, command) = match (req_str(&args, "device"), req_str(&args, "command")) {
                (Ok(d), Ok(c)) => (d, c),
                (Err(e), _) | (_, Err(e)) => return e,
            };
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .unwrap_or(60)
                .clamp(1, 180);
            send_device_cmd(
                state,
                dev,
                owner,
                "device_shell",
                NodeCommand::Shell {
                    command: command.to_string(),
                    timeout_secs,
                },
            )
            .await
        }
        "request_human_help" => {
            let (dev, reason) = match (req_str(&args, "device"), req_str(&args, "reason")) {
                (Ok(d), Ok(r)) => (d, r),
                (Err(e), _) | (_, Err(e)) => return e,
            };
            match state.pool.request_human_help(dev, reason).await {
                Ok(n) => mcp_text(
                    format!("Human help requested on '{n}': {reason}. Wait for operator."),
                    false,
                ),
                Err(e) => mcp_text(format!("request_human_help failed: {e}"), true),
            }
        }
        "dfs_list" => match state.files.list().await {
            Ok(list) => mcp_text(
                serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".to_string()),
                false,
            ),
            Err(e) => mcp_text(format!("dfs_list failed: {e}"), true),
        },
        "dfs_read" => {
            let file_name = match req_str(&args, "name") {
                Ok(v) => v,
                Err(e) => return e,
            };
            match state.files.read(file_name).await {
                Ok(bytes) => mcp_text(String::from_utf8_lossy(&bytes).into_owned(), false),
                Err(e) => mcp_text(format!("dfs_read failed: {e}"), true),
            }
        }
        "dfs_write" => {
            let (file_name, content) = match (req_str(&args, "name"), req_str(&args, "content")) {
                (Ok(n), Ok(c)) => (n, c),
                (Err(e), _) | (_, Err(e)) => return e,
            };
            match state.files.write(file_name, content.as_bytes()).await {
                Ok(entry) => {
                    state.pool.emit_event(HubUiEvent::FilesChanged);
                    mcp_text(
                        format!(
                            "Wrote '{}' ({} bytes) to shared DFS",
                            entry.name, entry.size_bytes
                        ),
                        false,
                    )
                }
                Err(e) => mcp_text(format!("dfs_write failed: {e}"), true),
            }
        }
        other => mcp_text(format!("Unknown rustcode-hub MCP tool: {other}"), true),
    }
}

async fn send_device_cmd(
    state: &HubState,
    dev: &str,
    owner: Option<&str>,
    label: &str,
    cmd: NodeCommand,
) -> Value {
    match state.pool.send_as(dev, cmd, owner).await {
        Ok(res) => mcp_text(res.output, !res.ok),
        Err(e) => mcp_text(format!("{label} failed: {e}"), true),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::chat::HubChatManager;
    use crate::files::SharedFileStore;
    use crate::pool::DevicePool;
    use crate::server::mcp::schema::hub_mcp_tool_definitions;

    #[tokio::test]
    async fn mcp_tool_dispatch_supports_dfs_devices_and_shell_guard() {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_hub_mcp_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let pool = DevicePool::new();
        let files = SharedFileStore::new(tmp.clone());
        let chat = Arc::new(HubChatManager::new(
            None,
            "http://127.0.0.1:0".into(),
            pool.clone(),
        ));
        let state = HubState {
            pool,
            files,
            chat,
            auth_token: None,
        };

        let tools = hub_mcp_tool_definitions();
        assert_eq!(tools.as_array().unwrap().len(), 12);

        let w = execute_hub_mcp_tool(
            &state,
            "dfs_write",
            json!({ "name": "note.txt", "content": "hello mcp" }),
        )
        .await;
        assert_eq!(w["isError"], false);

        let r = execute_hub_mcp_tool(&state, "dfs_read", json!({ "name": "note.txt" })).await;
        assert_eq!(r["isError"], false);
        assert_eq!(r["content"][0]["text"], "hello mcp");

        let blocked = execute_hub_mcp_tool(
            &state,
            "device_shell",
            json!({ "device": "pc", "command": "rm -rf /" }),
        )
        .await;
        assert_eq!(blocked["isError"], true);
        assert!(
            blocked["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Blocked catastrophic")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

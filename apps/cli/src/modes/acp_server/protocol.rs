use std::collections::HashMap;

use rustcode_core::{AgentMode, ImageAttachment, McpServerSpec, McpTransportSpec};
use serde_json::{Value, json};
use tokio::sync::mpsc;

pub(super) fn parse_acp_mode(mode_id: &str) -> Option<(AgentMode, bool)> {
    match mode_id.trim().to_ascii_lowercase().as_str() {
        "build" => Some((AgentMode::Build, false)),
        "plan" => Some((AgentMode::Plan, false)),
        "yolo" | "auto" => Some((AgentMode::Build, true)),
        _ => None,
    }
}

pub(super) fn extract_prompt_content(params: &Value) -> (String, Vec<ImageAttachment>) {
    let mut parts = Vec::new();
    let mut images = Vec::new();
    if let Some(arr) = params.get("prompt").and_then(|v| v.as_array()) {
        for (idx, block) in arr.iter().enumerate() {
            match block.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                "text" => {
                    if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                        parts.push(t.to_string());
                    }
                }
                "image" => {
                    if let (Some(mime), Some(data)) = (
                        block.get("mimeType").and_then(|v| v.as_str()),
                        block.get("data").and_then(|v| v.as_str()),
                    ) && !data.is_empty()
                    {
                        images.push(ImageAttachment {
                            label: format!("acp-image-{}", idx + 1),
                            mime_type: mime.to_string(),
                            base64_data: data.to_string(),
                        });
                    }
                }
                "resource" => {
                    if let Some(res) = block.get("resource") {
                        let uri = res.get("uri").and_then(|v| v.as_str()).unwrap_or("");
                        if let Some(t) = res.get("text").and_then(|v| v.as_str()) {
                            parts.push(format!("[Resource {uri}]\n{t}"));
                        }
                    }
                }
                "resource_link" => {
                    if let Some(uri) = block.get("uri").and_then(|v| v.as_str()) {
                        parts.push(format!("@{uri}"));
                    }
                }
                _ => {}
            }
        }
    }
    (parts.join("\n"), images)
}

pub(super) fn parse_acp_mcp_servers(params: &Value) -> Vec<McpServerSpec> {
    let mut specs = Vec::new();
    let Some(arr) = params.get("mcpServers").and_then(|v| v.as_array()) else {
        return specs;
    };
    for item in arr {
        let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        if let Some(cmd) = item.get("command").and_then(|v| v.as_str()) {
            let args: Vec<String> = item
                .get("args")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let mut env_map = HashMap::new();
            if let Some(env_arr) = item.get("env").and_then(|v| v.as_array()) {
                for kv in env_arr {
                    if let (Some(k), Some(v)) = (
                        kv.get("name").and_then(|x| x.as_str()),
                        kv.get("value").and_then(|x| x.as_str()),
                    ) {
                        env_map.insert(k.to_string(), v.to_string());
                    }
                }
            }
            specs.push(McpServerSpec {
                name: name.to_string(),
                transport: McpTransportSpec::Stdio {
                    command: cmd.to_string(),
                    args,
                    env: env_map,
                },
            });
        } else if let Some(url) = item.get("url").and_then(|v| v.as_str()) {
            let mut headers = HashMap::new();
            if let Some(hdr_arr) = item.get("headers").and_then(|v| v.as_array()) {
                for kv in hdr_arr {
                    if let (Some(k), Some(v)) = (
                        kv.get("name").and_then(|x| x.as_str()),
                        kv.get("value").and_then(|x| x.as_str()),
                    ) {
                        headers.insert(k.to_string(), v.to_string());
                    }
                }
            } else if let Some(hdr_obj) = item.get("headers").and_then(|v| v.as_object()) {
                for (k, v) in hdr_obj {
                    if let Some(val) = v.as_str() {
                        headers.insert(k.clone(), val.to_string());
                    }
                }
            }
            specs.push(McpServerSpec {
                name: name.to_string(),
                transport: McpTransportSpec::Http {
                    url: url.to_string(),
                    headers,
                },
            });
        }
    }
    specs
}

pub(super) fn infer_acp_tool_kind(name: &str) -> &'static str {
    match name {
        "read_file" | "read_image" | "read_skill" | "list_dir" | "memory_read" | "dfs_read"
        | "dfs_list" => "read",
        "write_file" | "edit_file" | "apply_patch" | "memory_write" | "dfs_write" => "edit",
        "glob_files" | "grep_search" | "git_status" | "git_diff" | "git_log" | "lsp_definition"
        | "lsp_references" | "lsp_symbols" => "search",
        "run_command" | "start_background" | "read_background" | "stop_background"
        | "device_shell" => "execute",
        "web_search" | "web_fetch" => "fetch",
        _ => "other",
    }
}

pub(super) fn send_result(tx: &mpsc::UnboundedSender<String>, id: Option<Value>, result: Value) {
    if let Some(id_val) = id {
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": result
        });
        let _ = tx.send(msg.to_string());
    }
}

pub(super) fn send_error(
    tx: &mpsc::UnboundedSender<String>,
    id: Option<Value>,
    code: i32,
    message: String,
) {
    if let Some(id_val) = id {
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "error": { "code": code, "message": message }
        });
        let _ = tx.send(msg.to_string());
    }
}

pub(super) fn send_update(tx: &mpsc::UnboundedSender<String>, session_id: &str, update: Value) {
    let msg = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": update
        }
    });
    let _ = tx.send(msg.to_string());
}

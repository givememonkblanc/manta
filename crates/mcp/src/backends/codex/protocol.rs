use std::collections::HashMap;
use std::sync::Arc;

use rustcode_core::{
    ApprovalDecision, ApprovalHandler, McpServerSpec, McpTransportSpec, RiskLevel, TokenUsage,
    ToolCall, ToolResult,
};
use serde_json::{Value, json};

pub fn extract_started_tool_item(item: &Value) -> Option<(String, String, Value)> {
    let kind = item.get("type")?.as_str()?;
    let id = item.get("id")?.as_str()?.to_string();
    match kind {
        "commandExecution" => {
            let cmd = item.get("command").and_then(|v| v.as_str()).unwrap_or("");
            let cwd = item.get("cwd").and_then(|v| v.as_str()).unwrap_or("");
            Some((
                id,
                "run_command".to_string(),
                json!({ "command": cmd, "cwd": cwd }),
            ))
        }
        "fileChange" => {
            let changes = item.get("changes").cloned().unwrap_or_else(|| json!([]));
            Some((id, "edit_file".to_string(), json!({ "changes": changes })))
        }
        "mcpToolCall" => {
            let server = item.get("server").and_then(|v| v.as_str()).unwrap_or("mcp");
            let tool = item.get("tool").and_then(|v| v.as_str()).unwrap_or("tool");
            let args = item.get("arguments").cloned().unwrap_or_else(|| json!({}));
            Some((id, format!("{server}:{tool}"), args))
        }
        "webSearch" => {
            let q = item.get("query").and_then(|v| v.as_str()).unwrap_or("");
            Some((id, "web_search".to_string(), json!({ "query": q })))
        }
        _ => None,
    }
}

pub fn extract_completed_tool_item(
    item: &Value,
    item_names: &mut HashMap<String, String>,
) -> Option<ToolResult> {
    let kind = item.get("type")?.as_str()?;
    let id = item.get("id")?.as_str()?.to_string();
    let status = item
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("completed");

    match kind {
        "commandExecution" => {
            let name = item_names
                .remove(&id)
                .unwrap_or_else(|| "run_command".to_string());
            let out = item
                .get("aggregatedOutput")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let exit_code = item.get("exitCode").and_then(|v| v.as_i64()).unwrap_or(0);
            Some(ToolResult {
                tool_call_id: id,
                tool_name: name,
                output: if out.is_empty() {
                    format!("exit code {exit_code}")
                } else {
                    out
                },
                is_error: status != "completed" || exit_code != 0,
                exit_code: None,
                images: Vec::new(),
            })
        }
        "fileChange" => {
            let name = item_names
                .remove(&id)
                .unwrap_or_else(|| "edit_file".to_string());
            let summary = item
                .get("changes")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| c.get("path").and_then(|v| v.as_str()))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| status.to_string());
            Some(ToolResult {
                tool_call_id: id,
                tool_name: name,
                output: summary,
                is_error: status != "completed",
                exit_code: None,
                images: Vec::new(),
            })
        }
        "mcpToolCall" => {
            let server = item.get("server").and_then(|v| v.as_str()).unwrap_or("mcp");
            let tool = item.get("tool").and_then(|v| v.as_str()).unwrap_or("tool");
            let name = item_names
                .remove(&id)
                .unwrap_or_else(|| format!("{server}:{tool}"));
            let (output, is_error) =
                if let Some(err) = item.pointer("/error/message").and_then(|v| v.as_str()) {
                    (err.to_string(), true)
                } else {
                    (
                        extract_mcp_result_text(item.get("result")),
                        status != "completed",
                    )
                };
            Some(ToolResult {
                tool_call_id: id,
                tool_name: name,
                output,
                is_error,
                exit_code: None,
                images: Vec::new(),
            })
        }
        "webSearch" => {
            let name = item_names
                .remove(&id)
                .unwrap_or_else(|| "web_search".to_string());
            let q = item.get("query").and_then(|v| v.as_str()).unwrap_or("ok");
            Some(ToolResult {
                tool_call_id: id,
                tool_name: name,
                output: format!("Searched: {q}"),
                is_error: false,
                exit_code: None,
                images: Vec::new(),
            })
        }
        _ => None,
    }
}

fn extract_mcp_result_text(res: Option<&Value>) -> String {
    let Some(val) = res else {
        return "ok".to_string();
    };
    if let Some(arr) = val.get("content").and_then(|v| v.as_array()) {
        let texts: Vec<&str> = arr
            .iter()
            .filter_map(|c| c.get("text").and_then(|v| v.as_str()))
            .collect();
        if !texts.is_empty() {
            return texts.join("\n");
        }
    }
    val.to_string()
}

pub async fn handle_server_request(
    req_id: Value,
    method: &str,
    params: &Value,
    approval: Arc<dyn ApprovalHandler>,
) -> Value {
    match method {
        "item/commandExecution/requestApproval" => {
            let item_id = params
                .get("itemId")
                .and_then(|v| v.as_str())
                .unwrap_or("cmd")
                .to_string();
            let command = params
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("(shell command)");
            let preview = match params.get("reason").and_then(|v| v.as_str()) {
                Some(r) => format!("$ {command}\nReason: {r}"),
                None => format!("$ {command}"),
            };
            let call = ToolCall {
                id: item_id,
                name: "run_command".to_string(),
                arguments: json!({ "command": command }),
            };
            let decision = match approval
                .request_approval(&call, RiskLevel::Execute, Some(&preview))
                .await
            {
                ApprovalDecision::AllowOnce => "accept",
                ApprovalDecision::AllowAllSession => "acceptForSession",
                ApprovalDecision::Deny(_) => "decline",
            };
            json!({ "jsonrpc": "2.0", "id": req_id, "result": { "decision": decision } })
        }
        "item/fileChange/requestApproval" => {
            let item_id = params
                .get("itemId")
                .and_then(|v| v.as_str())
                .unwrap_or("file")
                .to_string();
            let reason = params
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("Approve Codex file changes");
            let call = ToolCall {
                id: item_id,
                name: "edit_file".to_string(),
                arguments: json!({ "reason": reason }),
            };
            let decision = match approval
                .request_approval(&call, RiskLevel::Write, Some(reason))
                .await
            {
                ApprovalDecision::AllowOnce => "accept",
                ApprovalDecision::AllowAllSession => "acceptForSession",
                ApprovalDecision::Deny(_) => "decline",
            };
            json!({ "jsonrpc": "2.0", "id": req_id, "result": { "decision": decision } })
        }
        "item/permissions/requestApproval" => {
            let item_id = params
                .get("itemId")
                .and_then(|v| v.as_str())
                .unwrap_or("perm")
                .to_string();
            let requested = params
                .get("permissions")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let preview = serde_json::to_string_pretty(&requested).ok();
            let call = ToolCall {
                id: item_id,
                name: "permissions".to_string(),
                arguments: requested.clone(),
            };
            let result = match approval
                .request_approval(&call, RiskLevel::Execute, preview.as_deref())
                .await
            {
                ApprovalDecision::AllowOnce => json!({ "permissions": requested, "scope": "turn" }),
                ApprovalDecision::AllowAllSession => {
                    json!({ "permissions": requested, "scope": "session" })
                }
                ApprovalDecision::Deny(_) => json!({ "permissions": {} }),
            };
            json!({ "jsonrpc": "2.0", "id": req_id, "result": result })
        }
        "mcpServer/elicitation/request" => {
            let server = params
                .get("serverName")
                .and_then(|v| v.as_str())
                .unwrap_or("mcp");
            let message = params
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Approve MCP tool execution");
            let mode = params.get("mode").and_then(|v| v.as_str()).unwrap_or("");
            let call = ToolCall {
                id: format!("mcp_{server}"),
                name: format!("mcp:{server}"),
                arguments: json!({ "server": server, "message": message }),
            };
            let result = match approval
                .request_approval(&call, RiskLevel::Execute, Some(message))
                .await
            {
                ApprovalDecision::AllowOnce | ApprovalDecision::AllowAllSession => {
                    if mode == "form" {
                        json!({ "action": "accept", "content": {} })
                    } else {
                        json!({ "action": "accept" })
                    }
                }
                ApprovalDecision::Deny(_) => json!({ "action": "decline" }),
            };
            json!({ "jsonrpc": "2.0", "id": req_id, "result": result })
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {
                "code": -32601,
                "message": format!("Codex client method '{method}' not supported")
            }
        }),
    }
}

pub fn sanitize_toml_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        out.insert_str(0, "mcp_");
    }
    out
}

/// Converts `rustcode` `McpServerSpec`s into `-c mcp_servers.<name>.*=...` CLI overrides
/// plus secret-safe environment variables for bearer tokens.
pub fn build_codex_mcp_args(servers: &[McpServerSpec]) -> (Vec<String>, Vec<(String, String)>) {
    let mut args = Vec::new();
    let mut envs = Vec::new();

    for (idx, spec) in servers.iter().enumerate() {
        let key = sanitize_toml_key(&spec.name);
        match &spec.transport {
            McpTransportSpec::Stdio {
                command,
                args: srv_args,
                env,
            } => {
                if let Ok(cmd_val) = serde_json::to_string(command) {
                    args.push("-c".to_string());
                    args.push(format!("mcp_servers.{key}.command={cmd_val}"));
                }
                if !srv_args.is_empty()
                    && let Ok(arr_val) = serde_json::to_string(srv_args)
                {
                    args.push("-c".to_string());
                    args.push(format!("mcp_servers.{key}.args={arr_val}"));
                }
                for (ek, ev) in env {
                    if ek.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                        && let Ok(val) = serde_json::to_string(ev)
                    {
                        args.push("-c".to_string());
                        args.push(format!("mcp_servers.{key}.env.{ek}={val}"));
                    }
                }
            }
            McpTransportSpec::Http { url, headers } => {
                if let Ok(url_val) = serde_json::to_string(url) {
                    args.push("-c".to_string());
                    args.push(format!("mcp_servers.{key}.url={url_val}"));
                }
                for (hk, hv) in headers {
                    if hk.eq_ignore_ascii_case("authorization")
                        && let Some(token) = hv.strip_prefix("Bearer ")
                    {
                        let env_var = format!("RUSTCODE_CODEX_MCP_BEARER_{idx}");
                        envs.push((env_var.clone(), token.trim().to_string()));
                        args.push("-c".to_string());
                        args.push(format!(
                            "mcp_servers.{key}.bearer_token_env_var=\"{env_var}\""
                        ));
                    } else if let (Ok(k_quoted), Ok(v_quoted)) =
                        (serde_json::to_string(hk), serde_json::to_string(hv))
                    {
                        args.push("-c".to_string());
                        args.push(format!(
                            "mcp_servers.{key}.http_headers.{k_quoted}={v_quoted}"
                        ));
                    }
                }
            }
        }
    }

    (args, envs)
}

pub fn parse_codex_token_usage(u: &Value) -> TokenUsage {
    TokenUsage {
        input_tokens: u.get("inputTokens").and_then(|v| v.as_u64()).unwrap_or(0),
        output_tokens: u.get("outputTokens").and_then(|v| v.as_u64()).unwrap_or(0),
        cache_read_tokens: u
            .get("cachedInputTokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        cache_creation_tokens: u
            .get("cacheWriteInputTokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_mcp_args_sanitizes_key_and_keeps_bearer_token_in_env() {
        let mut headers = HashMap::new();
        headers.insert("Authorization".into(), "Bearer super-secret-tok".into());
        let specs = vec![McpServerSpec {
            name: "rustcode-hub".into(),
            transport: McpTransportSpec::Http {
                url: "http://127.0.0.1:7700/mcp".into(),
                headers,
            },
        }];

        let (args, envs) = build_codex_mcp_args(&specs);
        assert!(
            args.iter()
                .any(|a| a == r#"mcp_servers.rustcode_hub.url="http://127.0.0.1:7700/mcp""#)
        );
        assert!(args.iter().any(|a| {
            a == r#"mcp_servers.rustcode_hub.bearer_token_env_var="RUSTCODE_CODEX_MCP_BEARER_0""#
        }));
        assert!(!args.iter().any(|a| a.contains("super-secret-tok")));
        assert_eq!(
            envs,
            vec![(
                "RUSTCODE_CODEX_MCP_BEARER_0".to_string(),
                "super-secret-tok".to_string()
            )]
        );
    }

    #[test]
    fn parses_codex_token_usage_fields() {
        let u = parse_codex_token_usage(&json!({
            "inputTokens": 18412,
            "outputTokens": 250,
            "cachedInputTokens": 14080,
            "cacheWriteInputTokens": 300
        }));
        assert_eq!(u.input_tokens, 18412);
        assert_eq!(u.output_tokens, 250);
        assert_eq!(u.cache_read_tokens, 14080);
        assert_eq!(u.cache_creation_tokens, 300);
    }
}

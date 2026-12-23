mod dispatch;
mod schema;

use super::api::LeaseQuery;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::HubState;

/// Built-in Streamable HTTP MCP endpoint (`POST /mcp`) exposing all Hub device-control
/// and shared DFS tools directly to `agy`, `codex`, or any external MCP client.
pub async fn mcp_handler(
    State(state): State<HubState>,
    Query(lease): Query<LeaseQuery>,
    Json(req): Json<Value>,
) -> Response {
    let Some(method) = req.get("method").and_then(|v| v.as_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "jsonrpc": "2.0",
                "id": req.get("id").cloned().unwrap_or(Value::Null),
                "error": { "code": -32600, "message": "Invalid JSON-RPC request: missing method" }
            })),
        )
            .into_response();
    };

    let id = req.get("id").cloned();
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    if id.is_none() || method == "notifications/initialized" || method == "notifications/cancelled"
    {
        return StatusCode::ACCEPTED.into_response();
    }
    let req_id = id.unwrap_or(Value::Null);

    match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2025-03-26");
            let negotiated = match client_ver {
                "2025-06-18" | "2025-03-26" | "2024-11-05" => client_ver,
                _ => "2025-03-26",
            };
            Json(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": negotiated,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "rustcode-hub",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }))
            .into_response()
        }
        "ping" => Json(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {}
        }))
        .into_response(),
        "tools/list" => Json(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": { "tools": schema::hub_mcp_tool_definitions() }
        }))
        .into_response(),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(|v| v.as_str()) else {
                return Json(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": { "code": -32602, "message": "Missing params.name" }
                }))
                .into_response();
            };
            let mut args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if let (Some(owner), Some(params)) = (lease.owner, args.as_object_mut()) {
                params.insert("owner".into(), json!(owner));
            }
            let result = dispatch::execute_hub_mcp_tool(&state, name, args).await;
            Json(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": result
            }))
            .into_response()
        }
        _ => Json(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {
                "code": -32601,
                "message": format!("Method '{method}' not supported by rustcode-hub MCP server")
            }
        }))
        .into_response(),
    }
}

pub async fn mcp_delete_handler() -> StatusCode {
    StatusCode::NO_CONTENT
}

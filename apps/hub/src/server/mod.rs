mod api;
mod mcp;
mod ws;

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};

use crate::chat::HubChatManager;
use crate::files::SharedFileStore;
use crate::pool::DevicePool;

const CONTROL_ROOM_HTML: &str = include_str!("../../assets/index.html");

#[derive(Clone)]
pub struct HubState {
    pub pool: DevicePool,
    pub files: SharedFileStore,
    pub chat: Arc<HubChatManager>,
    pub auth_token: Option<String>,
}

pub fn build_router(state: HubState) -> Router {
    let protected = Router::new()
        .route("/ws/node", get(ws::ws_node_handler))
        .route("/ws/ui", get(ws::ws_ui_handler))
        .route("/api/devices", get(api::list_devices))
        .route("/api/devices/{id}/claim", post(api::claim_device))
        .route("/api/devices/{id}/release", post(api::release_device))
        .route("/api/devices/{id}/command", post(api::device_command))
        .route("/api/devices/{id}/screen", get(api::device_screen))
        .route("/api/devices/{id}/help", post(api::request_human_help))
        .route(
            "/api/devices/{id}/help/resolve",
            post(api::resolve_human_help),
        )
        .route("/api/files", get(api::list_files))
        .route("/api/files/{name}", get(api::get_file).put(api::put_file))
        .route("/api/chat/approvals", get(api::approvals).post(api::decide))
        .route("/api/chat", get(api::get_chat).post(api::post_chat))
        .route(
            "/mcp",
            post(mcp::mcp_handler).delete(mcp::mcp_delete_handler),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_hub_auth,
        ));

    Router::new()
        .route("/", get(index_page))
        .merge(protected)
        .with_state(state)
}

async fn index_page() -> Html<&'static str> {
    Html(CONTROL_ROOM_HTML)
}

async fn require_hub_auth(State(state): State<HubState>, req: Request, next: Next) -> Response {
    let Some(expected) = state.auth_token.as_deref() else {
        return next.run(req).await;
    };
    if expected.is_empty() || is_authorized(expected, req.headers(), req.uri().query()) {
        return next.run(req).await;
    }
    (
        StatusCode::UNAUTHORIZED,
        "Unauthorized: provide Authorization: Bearer <token> or ?token=<token>",
    )
        .into_response()
}

fn is_authorized(expected: &str, headers: &HeaderMap, query: Option<&str>) -> bool {
    // Supports either a single token or comma-separated tokens for zero-downtime key rotation.
    let allowed: Vec<&str> = expected
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if allowed.is_empty() {
        return false;
    }
    let matches_any = |candidate: &str| {
        let mut ok = false;
        for tok in &allowed {
            if constant_time_eq(candidate.as_bytes(), tok.as_bytes()) {
                ok = true;
            }
        }
        ok
    };
    if let Some(val) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        && let Some(token) = val.strip_prefix("Bearer ")
        && matches_any(token.trim())
    {
        return true;
    }
    if let Some(q) = query {
        for pair in q.split('&') {
            if let Some(raw_val) = pair.strip_prefix("token=") {
                let decoded = percent_decode_query_value(raw_val);
                if matches_any(decoded.trim()) {
                    return true;
                }
            }
        }
    }
    false
}

fn percent_decode_query_value(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = (a.len() ^ b.len()) as u64;
    for i in 0..max_len {
        let xa = if i < a.len() { a[i] } else { 0 };
        let xb = if i < b.len() { b[i] } else { 0 };
        diff |= (xa ^ xb) as u64;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_decodes_percent_encoded_query_token() {
        let headers = HeaderMap::new();
        assert!(is_authorized(
            "a+b/c=d&e",
            &headers,
            Some("v=1&token=a%2Bb%2Fc%3Dd%26e")
        ));
        assert!(!is_authorized("secret", &headers, Some("token=wrong")));

        // Comma-separated multi-token support for zero-downtime key rotation.
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, "Bearer tok-new".parse().unwrap());
        assert!(is_authorized("tok-old, tok-new", &h, None));
        assert!(!is_authorized("tok-old, tok-other", &h, None));
    }
}

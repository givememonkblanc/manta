use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use rustcode_protocol::{HubUiEvent, NodeCommand};
use serde::Deserialize;
use serde_json::json;

use super::HubState;

#[derive(Deserialize)]
pub struct LeaseQuery {
    pub owner: Option<String>,
}

#[derive(Deserialize)]
pub struct LeasePayload {
    pub owner: String,
}

#[derive(Deserialize)]
pub struct ChatPayload {
    pub device: Option<String>,
    pub message: String,
}

#[derive(Deserialize)]
pub struct HelpPayload {
    pub reason: String,
}

pub async fn list_devices(State(state): State<HubState>) -> impl IntoResponse {
    Json(state.pool.list_devices().await)
}

pub async fn claim_device(
    Path(id): Path<String>,
    State(state): State<HubState>,
    Json(payload): Json<LeasePayload>,
) -> impl IntoResponse {
    match state.pool.claim_device(&id, &payload.owner).await {
        Ok(view) => (StatusCode::OK, Json(json!({ "ok": true, "device": view }))),
        Err(err) => (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "error": err.to_string() })),
        ),
    }
}

pub async fn release_device(
    Path(id): Path<String>,
    State(state): State<HubState>,
    Json(payload): Json<LeasePayload>,
) -> impl IntoResponse {
    match state
        .pool
        .release_device(&id, Some(payload.owner.as_str()))
        .await
    {
        Ok(name) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "released": name })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        ),
    }
}

pub async fn device_command(
    Path(id): Path<String>,
    State(state): State<HubState>,
    Query(lease): Query<LeaseQuery>,
    Json(command): Json<NodeCommand>,
) -> impl IntoResponse {
    match state
        .pool
        .send_as(&id, command, lease.owner.as_deref())
        .await
    {
        Ok(res) => (StatusCode::OK, Json(json!(res))),
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "output": err.to_string() })),
        ),
    }
}

pub fn sanitize_screen_mime(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "image/png" => "image/png",
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/webp" => "image/webp",
        "image/gif" => "image/gif",
        "image/svg+xml" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

pub async fn device_screen(
    Path(id): Path<String>,
    State(state): State<HubState>,
) -> impl IntoResponse {
    match state.pool.latest_screenshot(&id).await {
        Some((bytes, mime, _ver)) => (
            StatusCode::OK,
            [
                (
                    header::CONTENT_TYPE,
                    sanitize_screen_mime(&mime).to_string(),
                ),
                (header::CACHE_CONTROL, "no-store".to_string()),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
                (
                    header::CONTENT_SECURITY_POLICY,
                    "sandbox; default-src 'none'".to_string(),
                ),
            ],
            bytes,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "No screenshot captured yet").into_response(),
    }
}

pub async fn request_human_help(
    Path(id): Path<String>,
    State(state): State<HubState>,
    Json(payload): Json<HelpPayload>,
) -> impl IntoResponse {
    match state.pool.request_human_help(&id, &payload.reason).await {
        Ok(name) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "device": name, "reason": payload.reason })),
        ),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": err.to_string() })),
        ),
    }
}

pub async fn resolve_human_help(
    Path(id): Path<String>,
    State(state): State<HubState>,
) -> impl IntoResponse {
    match state.pool.resolve_human_help(&id).await {
        Ok(name) => (StatusCode::OK, Json(json!({ "ok": true, "device": name }))),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": err.to_string() })),
        ),
    }
}

pub async fn list_files(State(state): State<HubState>) -> impl IntoResponse {
    match state.files.list().await {
        Ok(list) => (StatusCode::OK, Json(json!(list))),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        ),
    }
}

pub async fn get_file(
    Path(name): Path<String>,
    State(state): State<HubState>,
) -> impl IntoResponse {
    match state.files.read(&name).await {
        Ok(bytes) => {
            let safe_disp_name: String = name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                .collect();
            let disp = if safe_disp_name.is_empty() {
                "attachment".to_string()
            } else {
                format!("attachment; filename=\"{safe_disp_name}\"")
            };
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                    (header::CONTENT_DISPOSITION, disp),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
                ],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "File not found").into_response(),
    }
}

pub async fn put_file(
    Path(name): Path<String>,
    State(state): State<HubState>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    match state.files.write(&name, &body).await {
        Ok(entry) => {
            state.pool.emit_event(HubUiEvent::FilesChanged);
            (StatusCode::OK, Json(json!(entry)))
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        ),
    }
}

pub async fn get_chat(State(state): State<HubState>) -> impl IntoResponse {
    Json(state.chat.history().await)
}

pub async fn post_chat(
    State(state): State<HubState>,
    Json(payload): Json<ChatPayload>,
) -> impl IntoResponse {
    match state
        .chat
        .handle_chat(payload.device, payload.message)
        .await
    {
        Ok(entry) => (StatusCode::OK, Json(json!(entry))),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("{e:#}") })),
        ),
    }
}

pub async fn approvals(State(state): State<HubState>) -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(state.chat.approvals.list()),
    )
}

#[derive(Deserialize)]
pub struct Decision {
    id: String,
    allow: bool,
}

pub async fn decide(State(state): State<HubState>, Json(answer): Json<Decision>) -> StatusCode {
    if state.chat.approvals.answer(&answer.id, answer.allow) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CONFLICT
    }
}

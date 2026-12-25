mod approval;
mod protocol;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};
use rustcode_core::{
    Agent, AgentEvent, CancellationToken, ImageAttachment, ProviderConfig, Role, SharedProvider,
    SteeringHandle,
};
use rustcode_providers::catalog::lookup_model;
use rustcode_providers::create_provider;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc};

use crate::Cli;
use crate::runtime::bootstrap::build_runtime_with_extra_mcp;
use crate::runtime::env::resume_session_by_prefix;
use protocol::{
    extract_prompt_content, infer_acp_tool_kind, parse_acp_mcp_servers, parse_acp_mode, send_error,
    send_result, send_update,
};

struct AcpSession {
    agent: Arc<Mutex<Agent>>,
    steering: SteeringHandle,
    is_busy: Arc<AtomicBool>,
    provider_cfg: Arc<Mutex<ProviderConfig>>,
    shared_provider: SharedProvider,
    active_cancel: Arc<Mutex<Option<CancellationToken>>>,
}

struct BusyGuard(Arc<AtomicBool>);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Runs `rustcode` as a standard Agent Client Protocol (ACP) JSON-RPC 2.0 server over stdio.
/// Compatible with HAPI, Zed, and other ACP-compliant clients.
pub async fn run(base_cli: Cli) -> Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();

    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = out_rx.recv().await {
            if stdout.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if stdout.write_all(b"\n").await.is_err() {
                break;
            }
            let _ = stdout.flush().await;
        }
    });

    let sessions: Arc<Mutex<HashMap<String, Arc<AcpSession>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let pending = approval::Pending::default();
    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg = match serde_json::from_str::<Value>(trimmed) {
            Ok(v) => v,
            Err(e) => {
                send_error(
                    &out_tx,
                    Some(Value::Null),
                    -32700,
                    format!("Parse error: {e}"),
                );
                continue;
            }
        };

        let id = msg.get("id").cloned();
        let method = msg
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        if method.is_empty() {
            pending.answer(&msg);
            continue;
        }

        match method.as_str() {
            "initialize" => {
                let res = json!({
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": true,
                        "promptCapabilities": {
                            "image": true,
                            "audio": false,
                            "embeddedContext": true
                        },
                        "mcpCapabilities": {
                            "http": true,
                            "sse": false
                        }
                    },
                    "agentInfo": {
                        "name": "manta",
                        "title": "Manta",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "authMethods": []
                });
                send_result(&out_tx, id, res);
            }
            "authenticate" => {
                send_result(&out_tx, id, json!({}));
            }
            "session/new" => {
                match create_session(&base_cli, &params, &pending, &out_tx, None).await {
                    Ok((session_id, session, meta, _)) => {
                        sessions.lock().await.insert(session_id, session);
                        send_result(&out_tx, id, meta);
                    }
                    Err(e) => send_error(&out_tx, id, -32000, format!("session/new failed: {e:#}")),
                }
            }
            "session/load" => {
                let sid = params
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let Some(requested_sid) = sid else {
                    send_error(
                        &out_tx,
                        id,
                        -32602,
                        "Missing required parameter: sessionId".into(),
                    );
                    continue;
                };
                match create_session(&base_cli, &params, &pending, &out_tx, Some(requested_sid))
                    .await
                {
                    Ok((session_id, session, meta, replayed_history)) => {
                        sessions.lock().await.insert(session_id.clone(), session);
                        // Replay loaded conversation history via ACP session/update notifications.
                        for hist_msg in replayed_history {
                            match hist_msg.role {
                                Role::User if !hist_msg.content.is_empty() => {
                                    send_update(
                                        &out_tx,
                                        &session_id,
                                        json!({
                                            "sessionUpdate": "user_message_chunk",
                                            "content": { "type": "text", "text": hist_msg.content }
                                        }),
                                    );
                                }
                                Role::Assistant if !hist_msg.content.is_empty() => {
                                    send_update(
                                        &out_tx,
                                        &session_id,
                                        json!({
                                            "sessionUpdate": "agent_message_chunk",
                                            "content": { "type": "text", "text": hist_msg.content }
                                        }),
                                    );
                                }
                                _ => {}
                            }
                        }
                        send_result(&out_tx, id, meta);
                    }
                    Err(e) => {
                        send_error(&out_tx, id, -32000, format!("session/load failed: {e:#}"))
                    }
                }
            }
            "session/set_mode" => {
                let sid = params
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let mode_id = params.get("modeId").and_then(|v| v.as_str()).unwrap_or("");
                let Some((next_mode, enable_auto)) = parse_acp_mode(mode_id) else {
                    send_error(&out_tx, id, -32602, format!("Invalid modeId: '{mode_id}'"));
                    continue;
                };
                if let Some(sess) = sessions.lock().await.get(sid).cloned() {
                    let Ok(mut ag) = sess.agent.try_lock() else {
                        send_error(
                            &out_tx,
                            id,
                            -32000,
                            "Session is busy; wait for or cancel the active turn first".into(),
                        );
                        continue;
                    };
                    ag.set_mode(next_mode);
                    ag.set_auto_approve(base_cli.auto || enable_auto);
                    send_update(
                        &out_tx,
                        sid,
                        json!({
                            "sessionUpdate": "current_mode_update",
                            "currentModeId": next_mode.as_str()
                        }),
                    );
                    send_result(&out_tx, id, json!({}));
                } else {
                    send_error(&out_tx, id, -32602, format!("Unknown sessionId: {sid}"));
                }
            }
            "session/set_model" => {
                let sid = params
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let model_id = params
                    .get("modelId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if model_id.is_empty() {
                    send_error(
                        &out_tx,
                        id,
                        -32602,
                        "Missing required parameter: modelId".into(),
                    );
                    continue;
                }
                if let Some(sess) = sessions.lock().await.get(sid).cloned() {
                    let Ok(mut ag) = sess.agent.try_lock() else {
                        send_error(
                            &out_tx,
                            id,
                            -32000,
                            "Session is busy; wait for or cancel the active turn first".into(),
                        );
                        continue;
                    };
                    let mut cfg = sess.provider_cfg.lock().await;
                    cfg.model = model_id.to_string();
                    let next_provider = create_provider(cfg.clone());
                    *sess
                        .shared_provider
                        .write()
                        .unwrap_or_else(|e| e.into_inner()) = Arc::clone(&next_provider);
                    ag.set_provider(next_provider);
                    send_result(&out_tx, id, json!({}));
                } else {
                    send_error(&out_tx, id, -32602, format!("Unknown sessionId: {sid}"));
                }
            }
            "session/set_config_option" => {
                let sid = params
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let cfg_id = params
                    .get("configId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let val = params
                    .get("value")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if let Some(sess) = sessions.lock().await.get(sid).cloned() {
                    let Ok(mut ag) = sess.agent.try_lock() else {
                        send_error(
                            &out_tx,
                            id,
                            -32000,
                            "Session is busy; wait for or cancel the active turn first".into(),
                        );
                        continue;
                    };
                    match cfg_id {
                        "model" if !val.is_empty() => {
                            let mut cfg = sess.provider_cfg.lock().await;
                            cfg.model = val.to_string();
                            let next_provider = create_provider(cfg.clone());
                            *sess
                                .shared_provider
                                .write()
                                .unwrap_or_else(|e| e.into_inner()) = Arc::clone(&next_provider);
                            ag.set_provider(next_provider);
                            send_result(&out_tx, id, json!({ "configOptions": [] }));
                        }
                        "mode" => {
                            if let Some((next_mode, enable_auto)) = parse_acp_mode(val) {
                                ag.set_mode(next_mode);
                                ag.set_auto_approve(base_cli.auto || enable_auto);
                                send_result(&out_tx, id, json!({ "configOptions": [] }));
                            } else {
                                send_error(
                                    &out_tx,
                                    id,
                                    -32602,
                                    format!("Invalid mode value: '{val}'"),
                                );
                            }
                        }
                        _ => {
                            send_error(
                                &out_tx,
                                id,
                                -32602,
                                format!("Unknown configId: '{cfg_id}'"),
                            );
                        }
                    }
                } else {
                    send_error(&out_tx, id, -32602, format!("Unknown sessionId: {sid}"));
                }
            }
            "session/cancel" => {
                let sid = params
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if let Some(sess) = sessions.lock().await.get(sid).cloned()
                    && let Some(tok) = sess.active_cancel.lock().await.as_ref()
                {
                    tok.cancel();
                }
                if id.is_some() {
                    send_result(&out_tx, id, json!({}));
                }
            }
            "session/prompt" => {
                let sid = params
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let Some(sess) = sessions.lock().await.get(&sid).cloned() else {
                    send_error(&out_tx, id, -32602, format!("Unknown sessionId: {sid}"));
                    continue;
                };
                let (prompt_text, prompt_images) = extract_prompt_content(&params);
                // Atomically claim the busy slot; if already busy, fold prompt in as live mid-turn steering!
                if sess
                    .is_busy
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
                {
                    sess.steering.push(prompt_text);
                    send_result(&out_tx, id, json!({ "stopReason": "end_turn" }));
                    continue;
                }
                let out_clone = out_tx.clone();
                tokio::spawn(async move {
                    handle_prompt(sess, sid, prompt_text, prompt_images, id, out_clone).await;
                });
            }
            _ => {
                if id.is_some() {
                    send_error(&out_tx, id, -32601, format!("Method not found: {method}"));
                }
            }
        }
    }

    pending.close();
    for session in sessions.lock().await.values() {
        if let Some(cancel) = session.active_cancel.lock().await.as_ref() {
            cancel.cancel();
        }
    }
    drop(sessions);
    drop(out_tx);
    let _ = writer.await;
    Ok(())
}

async fn create_session(
    base_cli: &Cli,
    params: &Value,
    pending: &approval::Pending,
    out: &mpsc::UnboundedSender<String>,
    resume_id: Option<&str>,
) -> Result<(String, Arc<AcpSession>, Value, Vec<rustcode_core::Message>)> {
    let mut cli = base_cli.clone();
    if let Some(cwd) = params.get("cwd").and_then(|v| v.as_str())
        && !cwd.trim().is_empty()
    {
        cli.cwd = Some(PathBuf::from(cwd));
    }
    let approval = Arc::new(approval::AcpApproval {
        session: Default::default(),
        pending: pending.clone(),
        out: out.clone(),
    });

    // Connect any MCP servers passed by the ACP client (e.g., HAPI's built-in peer/title/media MCP tools)
    // directly into the Agent's active ToolRegistry!
    let extra_mcp = parse_acp_mcp_servers(params);
    let mut runtime =
        build_runtime_with_extra_mcp(&cli, false, &extra_mcp, Some(approval.clone())).await?;

    let mut replayed_history = Vec::new();
    if let Some(rid) = resume_id {
        let resumed = resume_session_by_prefix(
            &mut runtime.agent,
            runtime.session_store.as_ref(),
            &runtime.workspace_str,
            rid,
        )
        .await?;
        if resumed.is_none() {
            bail!(
                "Saved session '{rid}' not found for workspace '{}'",
                runtime.workspace_str
            );
        }
        replayed_history = runtime.agent.history().to_vec();
    }

    let session_id = runtime.agent.session_id().to_string();
    let _ = approval.session.set(session_id.clone());
    let current_mode = runtime.agent.mode().as_str().to_string();
    let current_model = runtime.provider_cfg.model.clone();
    let provider_label = format!(
        "{} ({})",
        runtime.provider_cfg.kind.as_str(),
        runtime.provider_cfg.base_url
    );

    let steering = runtime.agent.steering_handle();
    let session = Arc::new(AcpSession {
        agent: Arc::new(Mutex::new(runtime.agent)),
        steering,
        is_busy: Arc::new(AtomicBool::new(false)),
        provider_cfg: Arc::new(Mutex::new(runtime.provider_cfg)),
        shared_provider: runtime.shared_provider,
        active_cancel: Arc::new(Mutex::new(None)),
    });

    let meta = json!({
        "sessionId": session_id,
        "modes": {
            "currentModeId": current_mode,
            "availableModes": [
                { "id": "build", "name": "Build", "description": "Full coding and shell execution mode" },
                { "id": "plan", "name": "Plan", "description": "Read-only exploration and planning mode" }
            ]
        },
        "models": {
            "currentModelId": current_model,
            "availableModels": [
                {
                    "modelId": current_model,
                    "name": current_model,
                    "description": provider_label
                }
            ]
        }
    });

    Ok((session_id, session, meta, replayed_history))
}

async fn handle_prompt(
    sess: Arc<AcpSession>,
    sid: String,
    prompt_text: String,
    prompt_images: Vec<ImageAttachment>,
    req_id: Option<Value>,
    out_tx: mpsc::UnboundedSender<String>,
) {
    // Caller already atomically flipped `is_busy` from false -> true; guard resets it on exit/panic.
    let _busy_guard = BusyGuard(Arc::clone(&sess.is_busy));
    let cancel = CancellationToken::new();
    *sess.active_cancel.lock().await = Some(cancel.clone());

    let context_size = {
        let cfg = sess.provider_cfg.lock().await;
        lookup_model(&cfg.model)
            .map(|m| m.context_window)
            .unwrap_or(128_000)
    };

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<AgentEvent>();
    let fwd_tx = out_tx.clone();
    let fwd_sid = sid.clone();

    let forwarder = tokio::spawn(async move {
        let mut running_tools: Vec<(String, String)> = Vec::new();
        let mut cancelled = false;
        let mut meta = Value::Null;
        while let Some(ev) = ev_rx.recv().await {
            match ev {
                AgentEvent::TextDelta(text) => {
                    send_update(
                        &fwd_tx,
                        &fwd_sid,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": text }
                        }),
                    );
                }
                AgentEvent::ToolCallStarted { call, .. } => {
                    let kind = infer_acp_tool_kind(&call.name);
                    let title = {
                        let summary = call.summary();
                        if summary.is_empty() {
                            call.name.clone()
                        } else {
                            format!("{}: {summary}", call.name)
                        }
                    };
                    running_tools.push((call.id.clone(), call.name.clone()));
                    send_update(
                        &fwd_tx,
                        &fwd_sid,
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": call.id,
                            "title": title,
                            "kind": kind,
                            "status": "in_progress",
                            "rawInput": call.arguments
                        }),
                    );
                }
                AgentEvent::ToolOutputDelta { tool_name, chunk } => {
                    if let Some((tid, _)) = running_tools
                        .iter()
                        .rev()
                        .find(|(_, name)| name == &tool_name)
                        .or_else(|| running_tools.last())
                    {
                        send_update(
                            &fwd_tx,
                            &fwd_sid,
                            json!({
                                "sessionUpdate": "tool_call_update",
                                "toolCallId": tid,
                                "status": "in_progress",
                                "content": [{
                                    "type": "content",
                                    "content": { "type": "text", "text": chunk }
                                }]
                            }),
                        );
                    }
                }
                AgentEvent::ToolCallFinished { result } => {
                    running_tools.retain(|(id, _)| id != &result.tool_call_id);
                    let status = if result.is_error {
                        "failed"
                    } else {
                        "completed"
                    };
                    send_update(
                        &fwd_tx,
                        &fwd_sid,
                        json!({
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": result.tool_call_id,
                            "status": status,
                            "content": [{
                                "type": "content",
                                "content": { "type": "text", "text": result.output }
                            }],
                            "rawOutput": result.output
                        }),
                    );
                }
                AgentEvent::ToolCallRejected { call, reason, .. } => {
                    send_update(
                        &fwd_tx,
                        &fwd_sid,
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": call.id,
                            "title": call.name,
                            "kind": infer_acp_tool_kind(&call.name),
                            "status": "failed",
                            "content": [{
                                "type": "content",
                                "content": { "type": "text", "text": reason }
                            }]
                        }),
                    );
                }
                AgentEvent::RunState {
                    run_id,
                    outcome,
                    usage,
                } => {
                    meta = json!({"manta":{"runId":run_id,"outcome":outcome,"usage":usage}});
                }
                AgentEvent::GraphNode { .. }
                | AgentEvent::ModelRequest { .. }
                | AgentEvent::RecoveryChecked { .. } => {}
                AgentEvent::TurnCompleted { total_usage, .. } => {
                    send_update(
                        &fwd_tx,
                        &fwd_sid,
                        json!({
                            "sessionUpdate": "usage_update",
                            "used": total_usage.input_tokens + total_usage.output_tokens,
                            "size": context_size
                        }),
                    );
                }
                AgentEvent::Cancelled => {
                    cancelled = true;
                }
                AgentEvent::Status(_) | AgentEvent::AssistantMessageEnd { .. } => {}
            }
        }
        (cancelled, meta)
    });

    let run_res = {
        let mut ag = sess.agent.lock().await;
        let prompt_for_traj = prompt_text.clone();
        rustcode_storage::reef::observe_turn_with_prompt(
            "native",
            ag.provider().model().to_owned(),
            Some(&prompt_for_traj),
            ev_tx,
            |ev_tx| {
                ag.run_turn_cancellable_with_images(
                    prompt_text,
                    prompt_images,
                    ev_tx,
                    cancel.clone(),
                )
            },
        )
        .await
    };
    *sess.active_cancel.lock().await = None;
    let (cancelled, meta) = forwarder.await.unwrap_or_default();
    let was_cancelled = cancelled || cancel.is_cancelled();

    match run_res {
        Ok(()) => {
            let stop_reason = if was_cancelled {
                "cancelled"
            } else {
                "end_turn"
            };
            send_result(
                &out_tx,
                req_id,
                json!({ "stopReason": stop_reason,"_meta":meta }),
            );
        }
        Err(e) if e.is::<rustcode_core::agent::EmptyModelResponse>() => {
            if let Some(id) = req_id {
                let msg = json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {
                        "code": -32000, "message": e.to_string(),
                        "data": { "kind": "empty_model_response", "cancelled": was_cancelled, "_meta": meta }
                    }
                });
                let _ = out_tx.send(msg.to_string());
            }
        }
        Err(e) => {
            send_error(&out_tx, req_id, -32000, format!("{e:#}"));
        }
    }
}

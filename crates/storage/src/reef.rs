//! Optional per-user Reef outbox. No prompt, workspace, argument or output enters a record.
use std::collections::HashMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use rustcode_core::{AgentEvent, TokenUsage};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::AppPaths;

fn span(phase: &str, result: &str, ms: u128) -> Value {
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    json!({"phase":phase, "result":result, "ms":ms, "at":at.as_millis()})
}

fn tokens(row: &mut Value, usage: &TokenUsage) {
    if usage.input_tokens != 0 || usage.output_tokens != 0 {
        row["input"] = usage.input_tokens.into();
        row["output"] = usage.output_tokens.into();
        row["cached"] = usage.cache_read_tokens.into();
    }
}

fn tool_label(name: &str) -> &str {
    match name {
        "read_file" | "write_file" | "edit_file" | "list_files" | "apply_patch" | "run_command"
        | "glob" | "grep" | "web_search" | "web_fetch" | "search_files" | "list_dir"
        | "explore_subagent" | "execute_subagent" | "ask_user" => name,
        _ => "other",
    }
}

fn label(name: &str) -> &str {
    if name.len() <= 100
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.:/-".contains(&c))
    {
        name
    } else {
        "other"
    }
}

/// Resolves a caller-supplied trace UUID (`MANTA_TRACE_ID`, e.g. propagated from `fin` or
/// `manta-ide`) so cross-service Reef/Remora/trajectory records join under one trace ID.
pub fn resolve_trace_id() -> Uuid {
    std::env::var("MANTA_TRACE_ID")
        .ok()
        .and_then(|raw| Uuid::parse_str(raw.trim()).ok())
        .unwrap_or_else(Uuid::new_v4)
}

/// Observe a turn at the UI boundary, including external backends that only report aggregate usage.
pub async fn observe_turn<T, F: Future<Output = Result<T>>>(
    backend: &str,
    model: String,
    destination: mpsc::UnboundedSender<AgentEvent>,
    run: impl FnOnce(mpsc::UnboundedSender<AgentEvent>) -> F,
) -> Result<T> {
    observe_turn_with_prompt(backend, model, None, destination, run).await
}

/// Same as `observe_turn`, plus optional prompt capture when the user explicitly opts in via
/// `MANTA_TRAJECTORY_FILE` (Reef outbox itself never receives prompts or replies).
pub async fn observe_turn_with_prompt<T, F: Future<Output = Result<T>>>(
    backend: &str,
    model: String,
    prompt: Option<&str>,
    destination: mpsc::UnboundedSender<AgentEvent>,
    run: impl FnOnce(mpsc::UnboundedSender<AgentEvent>) -> F,
) -> Result<T> {
    let id = resolve_trace_id();
    let outbox = AppPaths::resolve().data_dir.join("reef-outbox");
    let traj_path = std::env::var("MANTA_TRAJECTORY_FILE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from);
    if !outbox.is_dir() && (traj_path.is_none() || prompt.is_none()) {
        return rustcode_core::provider::TURN_TRACE
            .scope(id, run(destination))
            .await;
    }
    let start = Instant::now();
    let mut spans = Vec::new();
    let mut active = HashMap::new();
    let mut graph = HashMap::new();
    let mut state = None;
    let mut cancelled = false;
    let mut usage = None;
    let mut completion = String::new();
    let mut tools_used: Vec<String> = Vec::new();
    let mut verified_ok = false;
    let capture_traj = traj_path.is_some() && prompt.is_some();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let turn = rustcode_core::provider::TURN_TRACE.scope(id, run(tx));
    tokio::pin!(turn);
    let mut observe = |event: AgentEvent| {
        match &event {
            AgentEvent::TextDelta(chunk) if capture_traj => {
                completion.push_str(chunk);
            }
            AgentEvent::RunState {
                run_id,
                outcome,
                usage,
            } => state = Some((run_id.clone(), *outcome, usage.clone())),
            AgentEvent::GraphNode {
                call_id,
                run_id,
                plan_rev,
                operation_id,
                attempt_id,
            } => {
                graph.insert(call_id.clone(),(Instant::now(),json!({"runId":run_id,"planRev":plan_rev,"operationId":operation_id,"attemptId":attempt_id})));
            }
            AgentEvent::ModelRequest {
                request_ids,
                failed,
                ms,
                usage,
                calls,
                available,
                cancelled,
            } => {
                let result = if *cancelled {
                    "cancelled"
                } else if !failed {
                    "ok"
                } else {
                    "failed"
                };
                let mut row = span("model", result, *ms);
                row["model"] = label(&model).into();
                if !request_ids.is_empty() {
                    row["requestIds"] =
                        json!(request_ids.iter().map(Uuid::to_string).collect::<Vec<_>>());
                }
                row["calls"] = (*calls).into();
                row["available"] = (*available).into();
                if let Some(usage) = usage {
                    tokens(&mut row, usage);
                }
                spans.push(row);
            }
            AgentEvent::RecoveryChecked { confirmed, ms } => {
                spans.push(span(
                    "recovery",
                    if *confirmed { "ok" } else { "missing" },
                    *ms,
                ));
            }
            AgentEvent::ToolCallStarted { call, .. } => {
                active.insert(call.id.clone(), Instant::now());
            }
            AgentEvent::ToolCallFinished { result } => {
                if capture_traj {
                    tools_used.push(result.tool_name.clone());
                    if result.tool_call_id.starts_with("verify_") && !result.is_error {
                        verified_ok = true;
                    }
                }
                // A cached result has no matching start and did not execute again.
                if let Some(began) = active.remove(&result.tool_call_id) {
                    let phase = if result.tool_call_id.starts_with("verify_") {
                        "verification"
                    } else {
                        "tool"
                    };
                    let mut row = span(
                        phase,
                        if result.is_error { "failed" } else { "ok" },
                        began.elapsed().as_millis(),
                    );
                    if let Some((queued, link)) = graph.remove(&result.tool_call_id) {
                        row["graph"] = link;
                        row["waitMs"] = json!(began.duration_since(queued).as_millis());
                    }
                    row["tool"] = tool_label(&result.tool_name).into();
                    spans.push(row);
                }
            }
            AgentEvent::ToolCallRejected { call, blocked, .. } => {
                let mut row = span("tool", if *blocked { "blocked" } else { "rejected" }, 0);
                if let Some((queued, link)) = graph.remove(&call.id) {
                    row["graph"] = link;
                    row["waitMs"] = json!(queued.elapsed().as_millis());
                }
                row["tool"] = tool_label(&call.name).into();
                spans.push(row);
            }
            AgentEvent::Cancelled => cancelled = true,
            AgentEvent::TurnCompleted { total_usage, .. } => usage = Some(total_usage.clone()),
            _ => {}
        }
        let _ = destination.send(event);
    };
    let result = loop {
        tokio::select! {
            Some(event) = rx.recv() => observe(event),
            result = &mut turn => break result,
        }
    };
    while let Ok(event) = rx.try_recv() {
        observe(event);
    }
    let status = if cancelled {
        "cancelled"
    } else if result.is_ok() {
        "ok"
    } else {
        "failed"
    };
    let mut summary = span("turn", status, start.elapsed().as_millis());
    if backend != "native" {
        summary["model"] = label(&model).into();
        if let Some(usage) = usage {
            tokens(&mut summary, &usage);
        }
    }
    if let Some((run_id, outcome, usage)) = state {
        summary["outcome"] = json!(outcome);
        summary["usage"] = json!(usage);
        for row in &mut spans {
            row["runId"] = json!(&run_id);
        }
        summary["runId"] = json!(run_id);
    }
    spans.push(summary);
    if outbox.is_dir() {
        let payload = json!({"version":2,"trace":id.to_string(), "backend":backend, "spans":spans});
        if let Err(err) =
            crate::db::atomic_write_file(&outbox.join(format!("{id}.json")), &payload.to_string()).await
        {
            eprintln!("Reef outbox write failed: {err}");
        }
    }
    if let (Some(path), Some(prompt_text)) = (traj_path, prompt) {
        let client = std::env::var("MANTA_REMORA_CLIENT").unwrap_or_else(|_| "manta".into());
        let trace_str = id.to_string();
        let rec = crate::trajectory::TrajectoryRecord {
            trace: &trace_str,
            backend,
            client: &client,
            model: &model,
            status,
            verified: verified_ok,
            prompt: prompt_text,
            completion: &completion,
            tools: &tools_used,
            ms: start.elapsed().as_millis(),
        };
        if let Err(err) = crate::trajectory::append_record(&path, &rec) {
            eprintln!("Trajectory log write failed: {err}");
        }
    }
    result
}

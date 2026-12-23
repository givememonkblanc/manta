use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::session::{TurnSnapshot, UNCERTAIN_MUTATION};
use crate::agent::Agent;
use crate::config::PermissionAction;
use crate::event::AgentEvent;
use crate::tool::{ApprovalDecision, RiskLevel, ToolContext};
use crate::types::{Message, Role, ToolCall, ToolResult, ToolSkip};

pub(super) fn succeeded(message: &Message) -> bool {
    message
        .tool_result
        .as_ref()
        .is_some_and(|result| !result.is_error && result.exit_code.is_none_or(|code| code == 0))
}

fn blocked(
    call: &ToolCall,
    parent: &ToolCall,
    events: &mpsc::UnboundedSender<AgentEvent>,
) -> Message {
    rejection(
        call,
        format!("Skipped because prerequisite {} failed", parent.id),
        events,
        ToolSkip::Dependency,
    )
}

impl Agent {
    pub(super) async fn execute_schedule(
        &mut self,
        calls: &[ToolCall],
        schedule: anyhow::Result<super::graph::Dependencies>,
        turn: &mut TurnSnapshot,
        ctx: &ToolContext,
        events: &mpsc::UnboundedSender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> bool {
        let parents = match schedule {
            Ok(parents) => parents,
            Err(err) => {
                for call in calls {
                    self.reject_tool_call(call, format!("Invalid graph: {err}"), events);
                }
                return cancel.is_cancelled();
            }
        };
        let start = self.history.len();
        let mut index = 0;
        while index < calls.len() {
            // Writes and approvals are barriers. Within a read segment, release
            // each child as soon as its own parents finish, in any completion order.
            let count = calls[index..]
                .iter()
                .take_while(|call| self.can_parallel_read(call))
                .count();
            if count <= 1 || cancel.is_cancelled() {
                let call = &calls[index];
                if let Some(&failed) = parents[index]
                    .iter()
                    .find(|&&p| !succeeded(&self.history[start + p]))
                {
                    self.history.push(blocked(call, &calls[failed], events));
                } else {
                    self.execute_sequential(std::slice::from_ref(call), turn, ctx, events, cancel)
                        .await;
                }
                index += 1;
                continue;
            }
            let end = index + count;
            let mut results = vec![None; count];
            let mut waiting: Vec<_> = (index..end).collect();
            let mut running = FuturesUnordered::new();
            let mut announced = false;
            loop {
                waiting.retain(|&i| {
                    let call = &calls[i];
                    for &parent in &parents[i] {
                        let outcome = if parent < index {
                            &self.history[start + parent]
                        } else if let Some(message) = results[parent - index].as_ref() {
                            message
                        } else {
                            return true;
                        };
                        if !succeeded(outcome) {
                            results[i - index] = Some(blocked(call, &calls[parent], events));
                            return false;
                        }
                    }
                    if running.len() >= super::budget::parallelism() {
                        return true;
                    }
                    running.push(self.run_read(i, call, ctx, events, cancel));
                    false
                });
                if !announced && running.len() > 1 {
                    let _ = events.send(AgentEvent::Status(format!(
                        "Running {} read-only tools in parallel...",
                        running.len()
                    )));
                    announced = true;
                }
                let Some((i, result)) = running.next().await else {
                    break;
                };
                results[i - index] = Some(result);
            }
            drop(running);
            // The provider and the mutation journal both require positional order.
            self.history.extend(
                results
                    .into_iter()
                    .map(|m| m.expect("topologically ordered reads")),
            );
            index = end;
        }
        cancel.is_cancelled()
    }

    async fn run_read(
        &self,
        index: usize,
        call: &ToolCall,
        ctx: &ToolContext,
        events: &mpsc::UnboundedSender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> (usize, Message) {
        use crate::tool::ToolOutput;
        if cancel.is_cancelled() || super::budget::tool().is_err() {
            return (
                index,
                rejection(
                    call,
                    "Stopped before read dispatch".into(),
                    events,
                    ToolSkip::Rejected,
                ),
            );
        }
        let tool = self.tools.get(&call.name).expect("checked read-only");
        let _ = events.send(AgentEvent::ToolCallStarted {
            call: call.clone(),
            preview: None,
        });
        let output = tokio::select! {
            biased;
            _ = cancel.cancelled() => ToolOutput::err("Cancelled by user."),
            result = tool.execute(call.arguments.clone(), ctx) =>
                result.unwrap_or_else(|err| ToolOutput::err(format!("Tool execution failed: {err:#}"))),
        };
        let result = ToolResult {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            output: output.content,
            is_error: output.is_error,
            exit_code: output.exit_code,
            images: output.images,
        };
        let _ = events.send(AgentEvent::ToolCallFinished {
            result: result.clone(),
        });
        (index, Message::tool(result))
    }

    pub(super) async fn execute_sequential(
        &mut self,
        calls: &[ToolCall],
        turn: &mut TurnSnapshot,
        exec_ctx: &ToolContext,
        event_tx: &mpsc::UnboundedSender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> bool {
        let mut cancelled_flag = false;

        for call in calls {
            if cancelled_flag || cancel.is_cancelled() {
                cancelled_flag = true;
                self.history.push(Message::tool(ToolResult {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    output: "Cancelled by user.".to_string(),
                    is_error: true,
                    exit_code: None,
                    images: Vec::new(),
                }));
                continue;
            }

            let Some(tool) = self.tools.get(&call.name) else {
                let result = ToolResult {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    output: format!("Error: unknown tool '{}'", call.name),
                    is_error: true,
                    exit_code: None,
                    images: Vec::new(),
                };
                let _ = event_tx.send(AgentEvent::ToolCallFinished {
                    result: result.clone(),
                });
                self.history.push(Message::tool(result));
                continue;
            };

            let risk = tool.risk_level();

            if !self.config.mode.allows_risk(risk) {
                let reason = format!(
                    "Blocked in {} mode (read-only). Switch to build mode to modify files or run commands.",
                    self.config.mode.as_str()
                );
                self.reject_tool_call(call, reason, event_tx);
                continue;
            }

            let policy_action = self
                .config
                .permission_policy
                .evaluate(&call.name, &call.arguments);

            if policy_action == Some(PermissionAction::Deny) {
                let reason = format!("Denied by permission policy for tool '{}'", call.name);
                self.reject_tool_call(call, reason, event_tx);
                continue;
            }

            let needs_approval = match policy_action {
                Some(PermissionAction::Allow) => false,
                Some(PermissionAction::Ask) => true,
                Some(PermissionAction::Deny) => unreachable!(),
                None => risk != RiskLevel::ReadOnly && !self.config.auto_approve,
            };

            if policy_action == Some(PermissionAction::Ask) && self.approval.automatic() {
                self.reject_tool_call(
                    call,
                    "Permission policy requires explicit approval".into(),
                    event_tx,
                );
                continue;
            }
            let targets = tool.target_paths(&call.arguments, exec_ctx);
            let before = if needs_approval {
                match fingerprint(&targets).await {
                    Ok(evidence) => evidence,
                    Err(_) => {
                        self.reject_tool_call(
                            call,
                            "Cannot establish approval target".into(),
                            event_tx,
                        );
                        continue;
                    }
                }
            } else {
                Vec::new()
            };
            let preview = tool.preview(&call.arguments, exec_ctx).await;
            if needs_approval {
                let decision = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        cancelled_flag = true;
                        let result = ToolResult {
                            tool_call_id: call.id.clone(),
                            tool_name: call.name.clone(),
                            output: "Cancelled by user.".to_string(),
                            is_error: true,
                            exit_code: None,
                            images: Vec::new(),
                        };
                        self.history.push(Message::tool(result));
                        continue;
                    }
                    d = self.approval.request_approval(call, risk, preview.as_deref()) => d,
                };
                match decision {
                    ApprovalDecision::AllowOnce => {}
                    ApprovalDecision::AllowAllSession => {
                        if policy_action.is_none() {
                            self.config.auto_approve = true;
                        }
                    }
                    ApprovalDecision::Deny(reason) => {
                        self.reject_tool_call(
                            call,
                            format!("Tool execution rejected by user: {reason}"),
                            event_tx,
                        );
                        continue;
                    }
                }
            }

            if super::budget::tool().is_err() {
                self.reject_tool_call(call, "Tool budget exhausted".into(), event_tx);
                cancelled_flag = true;
                continue;
            }
            let mut expected_file = None;
            if risk != RiskLevel::ReadOnly {
                let receipt_paths = if call.name == "run_command"
                    && call.arguments.get("commit_receipt").is_some()
                {
                    tool.target_paths(&call.arguments, exec_ctx)
                } else {
                    Vec::new()
                };
                if self
                    .ledger
                    .archived_receipts
                    .iter()
                    .any(|file| receipt_paths.contains(&file.path))
                    || self.history.iter().any(|m| {
                        // A new call ID or an intervening turn cannot resolve an unknown effect.
                        m.uncertain_mutations.iter().any(|pending| {
                            pending.name == call.name && pending.arguments == call.arguments
                        }) || m
                            .expected_file
                            .as_ref()
                            .is_some_and(|file| receipt_paths.contains(&file.path))
                    })
                {
                    self.reject_tool_call(call, UNCERTAIN_MUTATION.into(), event_tx);
                    continue;
                }
                if let Some((original, result)) = &turn.recovered_call
                    && original.name == call.name
                    && original.arguments == call.arguments
                {
                    let mut result = result.clone();
                    result.tool_call_id.clone_from(&call.id);
                    let _ = event_tx.send(AgentEvent::ToolCallFinished {
                        result: result.clone(),
                    });
                    self.history.push(Message::tool(result));
                    continue;
                }
                if let Some(result) = completed_result(&self.history[turn.replay_from..], call) {
                    let result = result.clone();
                    let _ = event_tx.send(AgentEvent::ToolCallFinished {
                        result: result.clone(),
                    });
                    self.history.push(Message::tool(result));
                    continue;
                }

                if self.session_store.is_some()
                    && (risk != RiskLevel::Write || self.post_edit_listeners.is_empty())
                    && self.can_verify_file(call)
                {
                    expected_file = tool.expected_file(&call.arguments, exec_ctx).await;
                }
                if self.session_store.is_some()
                    && let Err(err) = self.save_mutation_intent(call, expected_file.clone()).await
                {
                    self.reject_tool_call(
                        call,
                        format!("Could not record mutation before dispatch: {err:#}"),
                        event_tx,
                    );
                    continue;
                }
            }

            if risk != RiskLevel::ReadOnly {
                turn.recovered_call = None;
            }
            let target_paths = if risk == RiskLevel::Write {
                tool.target_paths(&call.arguments, exec_ctx)
            } else {
                Vec::new()
            };

            if risk == RiskLevel::Write
                && let Some(cp_store) = &self.checkpoint_store
            {
                for target_path in &target_paths {
                    if cp_store
                        .capture_file(&turn.turn_id, target_path)
                        .await
                        .is_ok()
                    {
                        turn.has_file_checkpoint = true;
                    }
                }
            }

            if needs_approval
                && (targets != tool.target_paths(&call.arguments, exec_ctx)
                    || fingerprint(&targets).await.ok().as_ref() != Some(&before)
                    || tool.preview(&call.arguments, exec_ctx).await != preview)
            {
                self.reject_tool_call(
                    call,
                    "Approval target changed; request fresh permission".into(),
                    event_tx,
                );
                continue;
            }
            if cancel.is_cancelled() || super::budget::check().is_err() {
                cancelled_flag = true;
                self.reject_tool_call(call, "Cancelled before dispatch".into(), event_tx);
                continue;
            }
            let _ = event_tx.send(AgentEvent::ToolCallStarted {
                call: call.clone(),
                preview,
            });

            let receipt_ctx = expected_file
                .as_ref()
                .and_then(|f| f.dispatch_token.as_deref())
                .map(|token| exec_ctx.with_commit_token(token));
            let mut unknown_effect = false;
            let mut exec_res = tokio::select! {
                biased;
                _ = cancel.cancelled(), if !tool.handles_cancellation() => {
                    cancelled_flag = true;
                    ToolResult {
                        tool_call_id: call.id.clone(),
                        tool_name: call.name.clone(),
                        output: "Tool execution cancelled by user.".to_string(),
                        is_error: true,
                        exit_code: None,
                        images: Vec::new(),
                    }
                }
                res = tool.execute(call.arguments.clone(), receipt_ctx.as_ref().unwrap_or(exec_ctx)) => {
                    unknown_effect=match &res {
                        Ok(out)=>out.unknown_effect,
                        Err(_)=>risk==RiskLevel::Execute && call.name!="run_command",
                    };
                    match res {
                        Ok(out) => ToolResult {
                            tool_call_id: call.id.clone(),
                            tool_name: call.name.clone(),
                            output: out.content,
                            is_error: out.is_error,
                            exit_code: out.exit_code,
                            images: out.images,
                        },
                        Err(err) => ToolResult {
                            tool_call_id: call.id.clone(),
                            tool_name: call.name.clone(),
                            output: format!("Tool execution failed: {err:#}"),
                            is_error: true,
                            exit_code: None,
                            images: Vec::new(),
                        },
                    }
                }
            };

            cancelled_flag |= cancel.is_cancelled();
            if !exec_res.is_error && risk != RiskLevel::ReadOnly {
                turn.completed_mutations += 1;
            }
            if !exec_res.is_error
                && risk == RiskLevel::Write
                && !self.post_edit_listeners.is_empty()
            {
                for target_path in &target_paths {
                    for listener in &self.post_edit_listeners {
                        if let Some(note) = listener
                            .on_file_edited(target_path, &exec_ctx.workspace_root)
                            .await
                        {
                            exec_res.output.push_str("\n\n");
                            exec_res.output.push_str(&note);
                        }
                    }
                }
            }

            let _ = event_tx.send(AgentEvent::ToolCallFinished {
                result: exec_res.clone(),
            });
            let mut message = Message::tool(exec_res);
            if (cancelled_flag || unknown_effect) && risk != RiskLevel::ReadOnly {
                message.uncertain_mutations.push(call.clone());
                message.expected_file = expected_file;
            }
            self.history.push(message);
        }

        cancelled_flag
    }

    fn reject_tool_call(
        &mut self,
        call: &ToolCall,
        reason: String,
        event_tx: &mpsc::UnboundedSender<AgentEvent>,
    ) {
        self.history
            .push(rejection(call, reason, event_tx, ToolSkip::Rejected));
    }
}

fn rejection(
    call: &ToolCall,
    reason: String,
    event_tx: &mpsc::UnboundedSender<AgentEvent>,
    kind: ToolSkip,
) -> Message {
    let _ = event_tx.send(AgentEvent::ToolCallRejected {
        blocked: kind == ToolSkip::Dependency,
        call: call.clone(),
        reason: reason.clone(),
    });
    let mut message = Message::tool(ToolResult {
        tool_call_id: call.id.clone(),
        tool_name: call.name.clone(),
        output: reason,
        is_error: true,
        exit_code: None,
        images: Vec::new(),
    });
    message.tool_skip = Some(kind);
    message
}

/// Match the original request and its positional tool response, including within one batch.
fn completed_result<'a>(history: &'a [Message], call: &ToolCall) -> Option<&'a ToolResult> {
    for (index, group) in history.iter().enumerate().rev() {
        if group.role != Role::Assistant {
            continue;
        }
        for (request, response) in group.tool_calls.iter().zip(&history[index + 1..]) {
            if response.role != Role::Tool {
                break;
            }
            if request == call
                && let Some(result) = &response.tool_result
                && !result.is_error
                && result.tool_call_id == call.id
                && result.tool_name == call.name
            {
                return Some(result);
            }
        }
    }
    None
}

async fn fingerprint(paths: &[std::path::PathBuf]) -> std::io::Result<Vec<Option<[u8; 32]>>> {
    use tokio::io::AsyncReadExt;
    let mut result = Vec::new();
    for path in paths {
        match tokio::fs::metadata(path).await {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                result.push(None);
                continue;
            }
            Ok(meta) if meta.is_file() => {}
            _ => return Err(std::io::Error::other("unreadable target")),
        }
        let mut file = tokio::fs::File::open(path).await?;
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        let mut buf = vec![0u8; 65536];
        loop {
            let n = file.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
        result.push(Some(hash.finish().as_ref().try_into().unwrap()));
    }
    Ok(result)
}

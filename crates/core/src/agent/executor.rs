use futures_util::future::join_all;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::agent::Agent;
use crate::config::PermissionAction;
use crate::event::AgentEvent;
use crate::tool::{ApprovalDecision, RiskLevel, ToolContext};
use crate::types::{Message, ToolCall, ToolResult};

impl Agent {
    pub(super) async fn execute_parallel_readonly(
        &mut self,
        calls: Vec<ToolCall>,
        exec_ctx: &ToolContext,
        event_tx: &mpsc::UnboundedSender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> bool {
        let mut futures = Vec::with_capacity(calls.len());
        for call in &calls {
            let _ = event_tx.send(AgentEvent::ToolCallStarted {
                call: call.clone(),
                preview: None,
            });
            let tool = self.tools.get(&call.name).expect("checked above");
            let call_clone = call.clone();
            let ctx_clone = exec_ctx.clone();
            futures.push(async move {
                match tool.execute(call_clone.arguments.clone(), &ctx_clone).await {
                    Ok(out) => ToolResult {
                        tool_call_id: call_clone.id,
                        tool_name: call_clone.name,
                        output: out.content,
                        is_error: out.is_error,
                        images: out.images,
                    },
                    Err(err) => ToolResult {
                        tool_call_id: call_clone.id,
                        tool_name: call_clone.name,
                        output: format!("Tool execution failed: {err:#}"),
                        is_error: true,
                        images: Vec::new(),
                    },
                }
            });
        }

        let results = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                for call in calls {
                    let result = ToolResult {
                        tool_call_id: call.id,
                        tool_name: call.name,
                        output: "Cancelled by user.".to_string(),
                        is_error: true,
                        images: Vec::new(),
                    };
                    let _ = event_tx.send(AgentEvent::ToolCallFinished {
                        result: result.clone(),
                    });
                    self.history.push(Message::tool(result));
                }
                return true;
            }
            res = join_all(futures) => res,
        };

        for result in results {
            let _ = event_tx.send(AgentEvent::ToolCallFinished {
                result: result.clone(),
            });
            self.history.push(Message::tool(result));
        }
        false
    }

    pub(super) async fn execute_sequential(
        &mut self,
        calls: Vec<ToolCall>,
        turn_id: &str,
        turn_captured_any: &mut bool,
        exec_ctx: &ToolContext,
        event_tx: &mpsc::UnboundedSender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> bool {
        let mut cancelled_flag = false;

        for call in calls {
            if cancelled_flag || cancel.is_cancelled() {
                cancelled_flag = true;
                self.history.push(Message::tool(ToolResult {
                    tool_call_id: call.id,
                    tool_name: call.name,
                    output: "Cancelled by user.".to_string(),
                    is_error: true,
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
                    images: Vec::new(),
                };
                let _ = event_tx.send(AgentEvent::ToolCallFinished {
                    result: result.clone(),
                });
                self.history.push(Message::tool(result));
                continue;
            };

            let preview = tool.preview(&call.arguments, exec_ctx).await;
            let risk = tool.risk_level();

            if !self.config.mode.allows_risk(risk) {
                let reason = format!(
                    "Blocked in {} mode (read-only). Switch to build mode to modify files or run commands.",
                    self.config.mode.as_str()
                );
                self.reject_tool_call(&call, reason, event_tx);
                continue;
            }

            let policy_action = self
                .config
                .permission_policy
                .evaluate(&call.name, &call.arguments);

            if policy_action == Some(PermissionAction::Deny) {
                let reason = format!("Denied by permission policy for tool '{}'", call.name);
                self.reject_tool_call(&call, reason, event_tx);
                continue;
            }

            let needs_approval = match policy_action {
                Some(PermissionAction::Allow) => false,
                Some(PermissionAction::Ask) => true,
                Some(PermissionAction::Deny) => unreachable!(),
                None => risk != RiskLevel::ReadOnly && !self.config.auto_approve,
            };

            if needs_approval {
                let decision = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        cancelled_flag = true;
                        let result = ToolResult {
                            tool_call_id: call.id,
                            tool_name: call.name,
                            output: "Cancelled by user.".to_string(),
                            is_error: true,
                            images: Vec::new(),
                        };
                        self.history.push(Message::tool(result));
                        continue;
                    }
                    d = self.approval.request_approval(&call, risk, preview.as_deref()) => d,
                };
                match decision {
                    ApprovalDecision::AllowOnce => {}
                    ApprovalDecision::AllowAllSession => {
                        self.config.auto_approve = true;
                    }
                    ApprovalDecision::Deny(reason) => {
                        self.reject_tool_call(
                            &call,
                            format!("Tool execution rejected by user: {reason}"),
                            event_tx,
                        );
                        continue;
                    }
                }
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
                    if cp_store.capture_file(turn_id, target_path).await.is_ok() {
                        *turn_captured_any = true;
                    }
                }
            }

            let _ = event_tx.send(AgentEvent::ToolCallStarted {
                call: call.clone(),
                preview,
            });

            let mut exec_res = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    cancelled_flag = true;
                    ToolResult {
                        tool_call_id: call.id.clone(),
                        tool_name: call.name.clone(),
                        output: "Tool execution cancelled by user.".to_string(),
                        is_error: true,
                        images: Vec::new(),
                    }
                }
                res = tool.execute(call.arguments.clone(), exec_ctx) => {
                    match res {
                        Ok(out) => ToolResult {
                            tool_call_id: call.id.clone(),
                            tool_name: call.name.clone(),
                            output: out.content,
                            is_error: out.is_error,
                            images: out.images,
                        },
                        Err(err) => ToolResult {
                            tool_call_id: call.id.clone(),
                            tool_name: call.name.clone(),
                            output: format!("Tool execution failed: {err:#}"),
                            is_error: true,
                            images: Vec::new(),
                        },
                    }
                }
            };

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
            self.history.push(Message::tool(exec_res));
        }

        cancelled_flag
    }

    fn reject_tool_call(
        &mut self,
        call: &ToolCall,
        reason: String,
        event_tx: &mpsc::UnboundedSender<AgentEvent>,
    ) {
        let _ = event_tx.send(AgentEvent::ToolCallRejected {
            call: call.clone(),
            reason: reason.clone(),
        });
        self.history.push(Message::tool(ToolResult {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            output: reason,
            is_error: true,
            images: Vec::new(),
        }));
    }
}

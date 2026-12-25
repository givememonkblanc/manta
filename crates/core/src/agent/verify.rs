use super::{Agent, TurnSnapshot, VerifyFailure, VerifyFailureKind};
use crate::event::AgentEvent;
use crate::tool::ToolContext;
use crate::types::{Message, ToolCall};
use anyhow::{Context, Result};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub(super) const MAX_CHECKS: usize = 3;

#[derive(Default)]
pub(super) struct CheckProgress {
    pub attempts: usize,
    pub last_failure: Option<(usize, [u8; 32])>,
}

impl Agent {
    /// Run the operator's fixed acceptance command through the normal approval and journal path.
    pub(super) async fn check_acceptance(
        &mut self,
        command: &str,
        progress: &mut CheckProgress,
        turn: &mut TurnSnapshot,
        ctx: &ToolContext,
        events: &mpsc::UnboundedSender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<bool> {
        progress.attempts += 1;
        let number = progress.attempts;
        if number > MAX_CHECKS {
            return Err(VerifyFailure::error(
                VerifyFailureKind::CheckFailed,
                "Acceptance check budget exhausted",
            ));
        }
        if let Some((mutations, previous)) = &progress.last_failure
            && !(turn.completed_mutations > *mutations
                && self.repair_baseline(cancel).await? != *previous)
        {
            return Err(VerifyFailure::error(
                VerifyFailureKind::CheckFailed,
                "Acceptance check still failed: no observed workspace repair",
            ));
        }
        let call = ToolCall {
            id: format!("verify_{}", uuid::Uuid::new_v4().simple()),
            name: "run_command".into(),
            arguments: serde_json::json!({"command": command}),
        };
        let _ = events.send(AgentEvent::Status(format!(
            "Acceptance check {number}/{MAX_CHECKS}"
        )));
        self.history.push(Message::assistant(
            "Running the requested acceptance check.",
            vec![call.clone()],
        ));
        let cancelled = self
            .execute_sequential(std::slice::from_ref(&call), turn, ctx, events, cancel)
            .await;
        self.persist_session_including_empty().await?;
        if cancelled || cancel.is_cancelled() {
            return Err(VerifyFailure::error(
                VerifyFailureKind::Incomplete,
                "Acceptance check cancelled",
            ));
        }
        let result = self
            .history
            .last()
            .and_then(|m| m.tool_result.as_ref())
            .context("Missing acceptance result")?;
        match (result.exit_code, result.is_error) {
            (Some(0), false) => {
                let _ = events.send(AgentEvent::Status("Acceptance check passed".into()));
                Ok(true)
            }
            (Some(code), true) if code != 0 => {
                let _ = events.send(AgentEvent::Status(format!(
                    "Acceptance check exited with {code}"
                )));
                Ok(false)
            }
            _ => Err(VerifyFailure::error(
                VerifyFailureKind::CouldNotRun,
                format!("Acceptance check could not run: {}", result.output),
            )),
        }
    }

    /// Compare readable, non-ignored workspace files only after a failed check.
    pub(super) async fn repair_baseline(&self, cancel: &CancellationToken) -> Result<[u8; 32]> {
        let root = self.context.workspace_root.canonicalize()?;
        let policy = self.config.permission_policy.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || -> Result<[u8; 32]> {
            use ring::digest::{Context as Hash, SHA256};
            use std::io::Read;
            let mut tree = Hash::new(&SHA256);
            let mut buffer = [0u8; 65536];
            let walker = ignore::WalkBuilder::new(&root)
                .hidden(false)
                .require_git(false)
                .sort_by_file_path(|a, b| a.cmp(b))
                .filter_entry(|entry| entry.file_name() != ".git")
                .build();
            for entry in walker {
                anyhow::ensure!(!cancel.is_cancelled(), "Verification cancelled");
                let entry = entry?;
                let path = entry.path();
                if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                    continue;
                }
                let relative = path.strip_prefix(&root)?;
                if [relative, path].iter().any(|p| {
                    matches!(
                        policy.evaluate(
                            "read_file",
                            &serde_json::json!({"path": p.to_string_lossy()})
                        ),
                        Some(
                            crate::config::PermissionAction::Deny
                                | crate::config::PermissionAction::Ask
                        )
                    )
                }) {
                    continue;
                }
                let mut file = std::fs::File::open(path)?;
                let mut content = Hash::new(&SHA256);
                loop {
                    anyhow::ensure!(!cancel.is_cancelled(), "Verification cancelled");
                    let n = file.read(&mut buffer)?;
                    if n == 0 {
                        break;
                    }
                    content.update(&buffer[..n]);
                }
                let name = relative.as_os_str().as_encoded_bytes();
                tree.update(&(name.len() as u64).to_le_bytes());
                tree.update(name);
                tree.update(content.finish().as_ref());
            }
            Ok(tree
                .finish()
                .as_ref()
                .try_into()
                .expect("SHA256 has 32 bytes"))
        })
        .await?
    }
}

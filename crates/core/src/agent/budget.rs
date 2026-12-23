//! One accounting scope per root turn, inherited by in-task tool and subagent futures.
use crate::{CancellationToken, TokenUsage};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use tokio::time::{Duration, Instant};

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub timeout_secs: Option<u64>,
    pub max_model_attempts: Option<u64>,
    pub max_tool_calls: Option<u64>,
    pub max_tokens: Option<u64>,
    /// Per-request estimated input, independent of cumulative reported usage.
    pub max_context_tokens: Option<usize>,
    pub max_parallel_reads: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub model_attempts: u64,
    pub tool_calls: u64,
    pub tokens: u64,
    pub stopped: Option<String>,
}

struct Budget {
    limits: Limits,
    usage: Usage,
    deadline: Option<Instant>,
    cancel: CancellationToken,
}
tokio::task_local! { static ACTIVE: RefCell<Budget>; }

pub(super) async fn scope<T>(
    limits: Limits,
    cancel: CancellationToken,
    run: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    if ACTIVE.try_with(|_| ()).is_ok() {
        return run.await;
    }
    let deadline = limits
        .timeout_secs
        .map(|s| {
            Instant::now()
                .checked_add(Duration::from_secs(s))
                .ok_or_else(|| anyhow::anyhow!("Invalid turn timeout"))
        })
        .transpose()?;
    ACTIVE
        .scope(
            RefCell::new(Budget {
                limits,
                deadline,
                cancel,
                usage: Usage::default(),
            }),
            async move {
                tokio::pin!(run);
                let result = if let Some(end) = deadline {
                    tokio::select! {
                        biased;
                        _=tokio::time::sleep_until(end)=>{stop("deadline"); run.await}
                        result=&mut run=>result,
                    }
                } else {
                    run.await
                };
                if let Some(reason) = usage().stopped {
                    anyhow::bail!("Execution budget exhausted: {reason}");
                }
                result
            },
        )
        .await
}

fn stop(reason: &str) {
    ACTIVE.with(|cell| {
        let mut b = cell.borrow_mut();
        b.usage.stopped.get_or_insert_with(|| reason.to_owned());
        b.cancel.cancel();
    });
}

fn charge(f: impl FnOnce(&mut Usage, &Limits) -> Option<&'static str>) -> anyhow::Result<()> {
    let reason = ACTIVE
        .try_with(|cell| {
            let mut budget = cell.borrow_mut();
            let Budget {
                usage,
                limits,
                deadline,
                ..
            } = &mut *budget;
            if usage.stopped.is_some() {
                return Some("already exhausted");
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Some("deadline");
            }
            f(usage, limits)
        })
        .unwrap_or(None);
    if let Some(reason) = reason {
        stop(reason);
        anyhow::bail!("Execution budget exhausted: {reason}");
    }
    Ok(())
}

pub fn model_attempt() -> anyhow::Result<()> {
    charge(|u, l| {
        if l.max_model_attempts.is_some_and(|n| u.model_attempts >= n) {
            return Some("model_attempts");
        }
        if l.max_tokens.is_some_and(|n| u.tokens >= n) {
            return Some("tokens");
        }
        u.model_attempts += 1;
        None
    })
}
pub(super) fn tool() -> anyhow::Result<()> {
    charge(|u, l| {
        if l.max_tool_calls.is_some_and(|n| u.tool_calls >= n) {
            return Some("tool_calls");
        }
        u.tool_calls += 1;
        None
    })
}
pub(super) fn tokens(t: &TokenUsage) -> anyhow::Result<()> {
    charge(|u, l| {
        u.tokens = u
            .tokens
            .saturating_add(t.input_tokens)
            .saturating_add(t.output_tokens);
        l.max_tokens
            .is_some_and(|n| u.tokens > n)
            .then_some("tokens")
    })
}
pub(super) fn usage() -> Usage {
    ACTIVE
        .try_with(|b| b.borrow().usage.clone())
        .unwrap_or_default()
}
pub(super) fn context_limit(local: &Limits) -> usize {
    // Nested agents share the root limit, but never the parent's messages.
    ACTIVE
        .try_with(|b| b.borrow().limits.max_context_tokens)
        .unwrap_or(local.max_context_tokens)
        .unwrap_or(120_000)
}

pub(super) fn parallelism() -> usize {
    ACTIVE
        .try_with(|b| b.borrow().limits.max_parallel_reads)
        .ok()
        .flatten()
        .unwrap_or(8)
        .clamp(1, 16)
}
pub(super) fn check() -> anyhow::Result<()> {
    charge(|_, _| None)
}

/// A successful tool round may have used the last inference slot. A fixed
/// operator check can still run within its own tool and wall-time limits.
pub(super) fn inference_spent() -> bool {
    ACTIVE
        .try_with(|cell| {
            let b = cell.borrow();
            b.limits
                .max_model_attempts
                .is_some_and(|n| b.usage.model_attempts >= n)
                || b.limits.max_tokens.is_some_and(|n| b.usage.tokens >= n)
        })
        .unwrap_or(false)
}

/// Expose pressure before the hard stop. This advisory never changes enforced limits.
pub(super) fn reminder(steps: usize, verify: bool) -> Option<String> {
    ACTIVE
        .try_with(|cell| cell.borrow().reminder(steps, verify))
        .ok()
        .flatten()
}

impl Budget {
    fn reminder(&self, steps: usize, verify: bool) -> Option<String> {
        let remaining = self
            .limits
            .max_model_attempts
            .map(|n| n.saturating_sub(self.usage.model_attempts))
            .unwrap_or(u64::MAX)
            .min(steps as u64);
        let seconds = self
            .deadline
            .map(|end| end.saturating_duration_since(Instant::now()).as_secs());
        let tools = self
            .limits
            .max_tool_calls
            .map(|n| n.saturating_sub(self.usage.tool_calls));
        let tokens = self
            .limits
            .max_tokens
            .map(|n| n.saturating_sub(self.usage.tokens));
        if remaining > 2
            && seconds.is_none_or(|n| n > 45)
            && tools.is_none_or(|n| n > 2)
            && tokens.is_none_or(|n| n > 2048)
        {
            return None;
        }
        let mut text = format!("Model steps remaining (including this response): {remaining}");
        for (value, label) in [
            (seconds, "seconds"),
            (tools, "tool calls"),
            (tokens, "reported tokens"),
        ] {
            if let Some(n) = value {
                text.push_str(&format!(", {n} {label}"));
            }
        }
        if verify {
            text.push_str(". Reserve one tool call for the required acceptance check");
        }
        text.push_str(". Prioritize unfinished requirements. Stop exploring, avoid speculative changes, and report any unverified work.");
        Some(text)
    }
}

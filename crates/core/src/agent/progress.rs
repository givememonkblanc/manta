use crate::tool::{RiskLevel, ToolRegistry};
use crate::types::{Message, ToolCall, ToolSkip};

const LIMIT: usize = 3;

#[derive(Default)]
pub(super) struct Progress {
    // History offsets are stable until the end of the turn. Avoid retaining file contents twice.
    failures: Vec<(usize, usize, usize)>,
    read_rounds: Vec<usize>,
    partial_graphs: Vec<usize>,
    feedback: Option<String>,
    edited_without_command: bool,
}

fn same(a: &ToolCall, b: &ToolCall) -> bool {
    a.name == b.name && a.arguments == b.arguments
}

fn read_only(call: &ToolCall, registry: &ToolRegistry) -> bool {
    registry
        .get(&call.name)
        .is_some_and(|tool| tool.risk_level() == RiskLevel::ReadOnly)
}

// Only structured status envelopes declare volatile metadata. Never normalize file text.
fn same_observation(left: &str, right: &str) -> bool {
    fn status(raw: &str) -> Option<serde_json::Value> {
        if raw.len() > 16384 || !raw.starts_with('{') {
            return None;
        }
        let mut value: serde_json::Value = serde_json::from_str(raw).ok()?;
        let fields = value.as_object_mut()?;
        fields.get("status")?.as_str()?;
        for key in ["timestamp", "observed_at", "elapsed_ms"] {
            fields.remove(key);
        }
        Some(value)
    }
    if let Some(a) = status(left) {
        if matches!(
            a["status"].as_str(),
            Some("queued" | "pending" | "running" | "waiting")
        ) {
            return false;
        }
        return status(right).as_ref() == Some(&a);
    }
    left == right
}

fn same_reads(history: &[Message], a: usize, b: usize) -> bool {
    let left = &history[a].tool_calls;
    let right = &history[b].tool_calls;
    left.len() == right.len()
        && left.iter().zip(right).enumerate().all(|(i, (x, y))| {
            same(x, y) && same_observation(&history[a + i + 1].content, &history[b + i + 1].content)
        })
}

impl Progress {
    pub fn unresolved(&self) -> bool {
        !self.failures.is_empty()
    }
    pub fn check_replay(
        &self,
        calls: &[ToolCall],
        history: &[Message],
        registry: &ToolRegistry,
    ) -> anyhow::Result<()> {
        for &group in &self.partial_graphs {
            for (call, msg) in history[group].tool_calls.iter().zip(&history[group + 1..]) {
                if !read_only(call, registry)
                    && msg.tool_skip.is_none()
                    && calls.iter().any(|other| same(call, other))
                {
                    anyhow::bail!(
                        "This operation already ran in a partial graph. Inspect its result and use resume_from for unfinished work."
                    );
                }
            }
        }
        Ok(())
    }

    pub fn observe(
        &mut self,
        history: &[Message],
        group: usize,
        registry: &ToolRegistry,
    ) -> anyhow::Result<()> {
        self.feedback = None;
        self.edited_without_command = false;
        let calls = &history[group].tool_calls;
        let mut errors = Vec::new();
        let mut reads = true;
        for (index, (call, msg)) in calls.iter().zip(&history[group + 1..]).enumerate() {
            let Some(result) = &msg.tool_result else {
                continue;
            };
            reads &= read_only(call, registry) && result.images.is_empty();
            if msg.tool_skip == Some(ToolSkip::Dependency) {
                continue;
            }
            let previous = self
                .failures
                .iter()
                .position(|&(g, i, _)| same(&history[g].tool_calls[i], call));
            if !result.is_error && result.exit_code.is_none_or(|code| code == 0) {
                // Commands and writes are ordered barriers in both flat batches and graphs.
                match call.name.as_str() {
                    "edit_file" | "apply_patch" | "write_file" => {
                        self.edited_without_command = true
                    }
                    "run_command" if result.exit_code == Some(0) => {
                        self.edited_without_command = false
                    }
                    _ => {}
                }
                if let Some(pos) = previous {
                    self.failures.swap_remove(pos);
                }
                continue;
            }
            let count = if let Some(pos) = previous {
                let (last, _, attempts) = self.failures.swap_remove(pos);
                attempts + usize::from(last != group)
            } else {
                1
            };
            self.failures.push((group, index, count));
            anyhow::ensure!(
                count < LIMIT,
                "Stopped after {LIMIT} consecutive failures of {} with unchanged arguments",
                call.name
            );
            errors.push(format!("{} ({count}/{LIMIT})", call.name));
        }
        if !reads || !errors.is_empty() {
            self.read_rounds.clear();
        }
        if !errors.is_empty() {
            if history[group].graph_request.is_some() {
                self.partial_graphs.push(group);
            }
            self.feedback = Some(format!(
                "Failed operations: {}. Inspect each error and repair the cause or change approach. Respect denials. Use resume_from for a repaired graph. Avoid repeating successful side effects and report unresolved work.",
                errors.join(", ")
            ));
        } else if reads {
            self.read_rounds.push(group);
            let rounds = &self.read_rounds;
            // Match repeated suffixes such as A,B,A,B. A changed observation breaks the cycle.
            for width in 1..=(rounds.len() / 2).min(8) {
                let mut chunks = rounds.rchunks_exact(width);
                let latest = chunks.next().unwrap();
                let repeats = 1 + chunks
                    .take_while(|earlier| {
                        earlier
                            .iter()
                            .zip(latest)
                            .all(|(&a, &b)| same_reads(history, a, b))
                    })
                    .count();
                anyhow::ensure!(
                    repeats < LIMIT,
                    "Stopped a repeated read-only cycle of {width} step(s) with unchanged results"
                );
                if repeats > 1 {
                    self.feedback = Some(format!(
                        "The last {width} read step(s) returned the same evidence twice. Use the evidence, change strategy or report the blocker."
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn edited_without_command(&self) -> bool {
        self.edited_without_command && self.feedback.is_none()
    }

    pub fn feedback(&self) -> Option<String> {
        self.feedback.clone()
    }
}

#[cfg(test)]
mod observations {
    use super::*;
    #[test]
    fn timestamps_do_not_hide_stalls_and_polling_is_bounded_by_the_turn_budget() {
        for (left, right, same) in [
            (
                r#"{"status":"done","timestamp":1}"#,
                r#"{"status":"done","timestamp":2}"#,
                true,
            ),
            (r#"{"status":"running"}"#, r#"{"status":"running"}"#, false),
            (
                r#"{"status":"done","result":1}"#,
                r#"{"status":"done","result":2}"#,
                false,
            ),
            ("1: timestamp=1", "1: timestamp=2", false),
            ("unchanged", "unchanged", true),
        ] {
            assert_eq!(same_observation(left, right), same);
        }
    }
}

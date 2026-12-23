//! A disposable provider view. No selections or excerpts are written to the journal.
use super::{ExecutionLedger, graph};
use crate::context::{Focus, estimate_messages_tokens, project_history};
use crate::{Message, Role, ToolDefinition};
use anyhow::{Result, ensure};

pub(super) fn overhead(system: &str, tools: &[ToolDefinition]) -> usize {
    4 + system.len().div_ceil(4)
        + tools
            .iter()
            .map(|tool| 8 + serde_json::to_vec(tool).unwrap().len().div_ceil(4))
            .sum::<usize>()
}

pub(super) struct Projection {
    pub messages: Vec<Message>,
    active: usize,
    focus: Focus,
}

impl Projection {
    pub fn new(history: &[Message], start: usize, ledger: &ExecutionLedger) -> Self {
        // The turn can contain additional user messages from steering or verification.
        // Transient retry hints are added later and never become the retrieval query.
        let prompts = history[start..]
            .iter()
            .rev()
            .filter(|m| m.role == Role::User);
        let focus = Focus::new(prompts.clone().map(|m| m.content.as_str()));
        let mut messages = project_history(history, prompts.clone().count() + 1, 2000, &focus);
        graph::project(&mut messages, ledger);
        // Folding graph nodes changes message offsets but preserves user boundaries.
        let active = messages
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, m)| m.role == Role::User)
            .nth(prompts.count().saturating_sub(1))
            .map_or(0, |(i, _)| i);
        let pending = ledger.pending_ids();
        if !pending.is_empty() {
            messages.push(Message::user(format!("Archived unfinished graph checkpoint IDs (newest first). Inspect the task before using resume_from: {}",pending.join(", "))));
        }
        Self {
            messages,
            active,
            focus,
        }
    }

    pub fn fit(&mut self, fixed: usize, limit: usize) -> Result<(usize, usize)> {
        let before = fixed + estimate_messages_tokens(&self.messages);
        if before <= limit {
            return Ok((before, before));
        }

        // If this turn alone overflows, avoid throwing out all retrieved history
        // before making room for the new results.
        let active_cost = fixed + estimate_messages_tokens(&self.messages[self.active..]);
        let mut after =
            before - active_cost + self.shorten_outputs(self.active, active_cost, limit);
        // Evict complete past turns by relevance, oldest first on ties. Preserve
        // system instructions, the first goal, summaries, and unresolved effects.
        let mut ranges = Vec::new();
        let mut start = 0;
        for end in
            (1..=self.active).filter(|&i| i == self.active || self.messages[i].role == Role::User)
        {
            let turn = &self.messages[start..end];
            let pinned = turn.iter().any(|m| {
                m.role == Role::System
                    || !m.uncertain_mutations.is_empty()
                    || m.tool_result
                        .as_ref()
                        .is_some_and(|r| r.tool_name == graph::NAME && r.is_error)
            });
            if !pinned && turn[0].content != "[Session context compacted]" {
                let score = turn
                    .iter()
                    .map(|m| self.focus.score(&m.content))
                    .max()
                    .unwrap_or(0);
                let first = start + usize::from(start == 0 && turn[0].role == Role::User);
                ranges.push((score, first, end));
            }
            start = end;
        }
        ranges.sort_unstable();

        let mut keep = vec![true; self.messages.len()];
        for (_, start, end) in ranges {
            if after <= limit {
                break;
            }
            after -= estimate_messages_tokens(&self.messages[start..end]);
            keep[start..end].fill(false);
        }
        self.active -= keep.iter().filter(|&&k| !k).count();
        let mut selected = keep.into_iter();
        self.messages.retain(|_| selected.next().unwrap());

        after = self.shorten_outputs(0, after, limit);
        ensure!(
            after <= limit,
            "Context budget exceeded: ~{after} input tokens required after pruning, limit {limit}. Shorten the prompt or increase budget.max_context_tokens."
        );
        Ok((before, after))
    }

    fn shorten_outputs(&mut self, start: usize, mut after: usize, limit: usize) -> usize {
        // Large outputs can also overflow a single active turn. Shrink bodies
        // in place, never remove tool envelopes, graph IDs or dependency states.
        for size in [2048, 512] {
            for message in &mut self.messages[start..] {
                if after <= limit {
                    break;
                }
                let cost = estimate_messages_tokens(std::slice::from_ref(message));
                let Some(result) = &mut message.tool_result else {
                    continue;
                };
                if result.output.len() <= size {
                    continue;
                }
                if result.tool_name == graph::NAME {
                    let Ok(mut rows) =
                        serde_json::from_str::<Vec<serde_json::Value>>(&result.output)
                    else {
                        continue;
                    };
                    for row in &mut rows {
                        if let Some(body) = row["output"].as_str() {
                            row["output"] = self.focus.excerpt(body, size).into();
                        }
                    }
                    result.output = serde_json::Value::Array(rows).to_string();
                } else {
                    result.output = self.focus.excerpt(&result.output, size);
                }
                message.content.clone_from(&result.output);
                after = after - cost + estimate_messages_tokens(std::slice::from_ref(message));
            }
        }
        after
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ImageAttachment, ToolCall, ToolResult};
    use serde_json::json;

    fn read(id: &str, output: &str) -> [Message; 2] {
        let call = ToolCall {
            id: id.into(),
            name: "read_file".into(),
            arguments: json!({"path": "sensor.rs"}),
        };
        let result = ToolResult {
            tool_call_id: id.into(),
            tool_name: call.name.clone(),
            output: output.into(),
            is_error: false,
            exit_code: None,
            images: vec![],
        };
        [Message::assistant("", vec![call]), Message::tool(result)]
    }

    #[test]
    fn focus_survives_eviction_steering_and_retry_without_mutating_history() {
        let fact = "보정계수 SENSOR_GAIN = 73";
        let pad = "측정\n".repeat(900);
        let mut history = vec![
            Message::user("original goal"),
            Message::assistant("ok", vec![]),
            Message::user("read sensor"),
        ];
        history.extend(read("early", &format!("{pad}{fact}\n{pad}")));
        for i in 0..97 {
            history.push(Message::user(format!("noise {i}")));
            history.extend(read(&format!("noise{i}"), &"x".repeat(800)));
        }
        let start = history.len();
        history.push(Message::user("SENSOR_GAIN 확인"));
        history.push(Message::user("do not write"));
        let original = serde_json::to_vec(&history).unwrap();
        let mut view = Projection::new(&history, start, &ExecutionLedger::default());
        for _ in 0..2 {
            let (_, after) = view.fit(123, 750).unwrap();
            assert_eq!(after, 123 + estimate_messages_tokens(&view.messages));
            assert!(after <= 750);
            assert_eq!(view.messages[0].content, "original goal");
            for expected in [fact, "SENSOR_GAIN 확인", "do not write"] {
                assert!(view.messages.iter().any(|m| m.content.contains(expected)));
            }
            for pair in view.messages.windows(2) {
                if let Some(r) = &pair[1].tool_result {
                    assert_eq!(pair[0].tool_calls[0].id, r.tool_call_id);
                    assert_eq!(pair[1].content, r.output);
                }
            }
            view.messages.push(Message::user("retry".repeat(90)));
        }
        assert_eq!(original, serde_json::to_vec(&history).unwrap());
    }

    #[test]
    fn repeated_reads_keep_latest_body_and_both_receipts() {
        let mut history = vec![Message::user("read")];
        let body = "raw data".repeat(200);
        history.extend(read("one", &body));
        history.extend(read("two", &body));
        let view = Projection::new(&history, 0, &ExecutionLedger::default());
        assert_eq!(view.messages.len(), 5);
        assert!(view.messages[2].content.contains("Identical"));
        assert_eq!(view.messages[4].content, body);
        assert_eq!(history[2].content, body);
    }

    #[test]
    fn graph_output_is_shortened_inside_node_envelopes() {
        let mut history = vec![Message::user("find FAULT_CODE")];
        let (pad, fact) = ("값".repeat(2500), "FAULT_CODE=71");
        let [mut call, mut result] = read("graph", "");
        call.tool_calls[0].name = graph::NAME.into();
        let r = result.tool_result.as_mut().unwrap();
        r.tool_name = graph::NAME.into();
        r.is_error = true;
        r.output = json!([{"id":"alarm", "state":"failed","resume_from":"cp1",
            "output":format!("{pad}{fact}{pad}")},{"id":"next","state":"not_started"}])
        .to_string();
        result.content.clone_from(&r.output);
        history.extend([call, result]);
        let mut view = Projection::new(&history, 0, &ExecutionLedger::default());
        let (_, after) = view.fit(20, 300).unwrap();
        assert_eq!(after, 20 + estimate_messages_tokens(&view.messages));
        let rows: serde_json::Value = serde_json::from_str(&view.messages[2].content).unwrap();
        assert_eq!(rows[0]["resume_from"], "cp1");
        assert!(rows[0]["output"].as_str().unwrap().contains(fact));
        assert_eq!(rows[1]["state"], "not_started");
    }

    #[test]
    fn input_limit_includes_schema_images_and_pinned_summary() {
        let history = vec![
            Message::user("[Session context compacted]"),
            Message::assistant("checkpoint", vec![]),
            Message::user_with_images(
                "question",
                vec![ImageAttachment {
                    label: "x".into(),
                    mime_type: "image/png".into(),
                    base64_data: "AA==".into(),
                }],
            ),
        ];
        let fixed = overhead(
            "instructions",
            &[ToolDefinition {
                name: "tool".into(),
                description: "x".repeat(1000),
                parameters: json!({}),
            }],
        );
        let total = fixed + estimate_messages_tokens(&history);
        assert!(total > 512 + 250);
        let mut view = Projection::new(&history, 2, &ExecutionLedger::default());
        assert!(view.fit(fixed, total - 1).is_err());
        assert_eq!(view.fit(fixed, total).unwrap(), (total, total));
    }
}

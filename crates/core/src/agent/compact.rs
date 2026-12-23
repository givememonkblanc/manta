use anyhow::Result;
use tokio::sync::mpsc;

use crate::agent::Agent;
use crate::context::{Focus, estimate_messages_tokens};
use crate::event::AgentEvent;
use crate::types::{Message, Role};

const VERBATIM_TAIL_TURNS: usize = 2;
const MAX_TRANSCRIPT_BYTES: usize = 80_000;
const MAX_SINGLE_TOOL_BYTES: usize = 2_000;

impl Agent {
    /// Summarizes older conversation turns into a compact checkpoint while preserving the most
    /// recent verbatim turns (OpenCode verbatim-tail compaction pattern).
    pub async fn compact(
        &mut self,
        event_tx: mpsc::UnboundedSender<AgentEvent>,
    ) -> Result<(usize, usize)> {
        let _lease = self.claim_session().await?;
        self.compact_claimed(event_tx, "").await
    }

    pub(super) async fn compact_claimed(
        &mut self,
        event_tx: mpsc::UnboundedSender<AgentEvent>,
        query: &str,
    ) -> Result<(usize, usize)> {
        let before = estimate_messages_tokens(&self.history);
        if self.history.len() < 2 {
            return Ok((before, before));
        }

        let user_positions: Vec<usize> = self
            .history
            .iter()
            .enumerate()
            .filter_map(|(i, m)| (m.role == Role::User).then_some(i))
            .collect();

        // Keep the last VERBATIM_TAIL_TURNS user turns intact when there are older turns to summarize.
        let (to_summarize, verbatim_tail) = if user_positions.len() > VERBATIM_TAIL_TURNS {
            let split_idx = user_positions[user_positions.len() - VERBATIM_TAIL_TURNS];
            (
                self.history[..split_idx].to_vec(),
                self.history[split_idx..].to_vec(),
            )
        } else {
            (self.history.clone(), Vec::new())
        };

        if to_summarize.is_empty() {
            return Ok((before, before));
        }

        let _ = event_tx.send(AgentEvent::Status(format!(
            "Compacting {} older message(s) while preserving {} recent message(s) (~{} tokens)...",
            to_summarize.len(),
            verbatim_tail.len(),
            before
        )));

        // Flatten history into a single bounded plain-text transcript (stripping base64 images
        // and raw tool_use/tool_result protocol blocks) so every provider summarizes reliably.
        let system =
            "You condense coding agent sessions into faithful, concise engineering summaries.";
        let limit = super::budget::context_limit(&self.config.budget);
        let prompt = |transcript: &str| {
            Message::user(format!(
                "Summarize the earlier coding-session transcript below into a concise, high-signal engineering checkpoint.\n\
             Include: (1) User goal, (2) Key files & architectural decisions, (3) Changes already completed, \
             (4) Open issues or constraints. Do not call any tools.\n\n\
             === TRANSCRIPT ===\n{transcript}\n=== END TRANSCRIPT ==="
            ))
        };
        let fixed = super::context::overhead(system, &[]) + estimate_messages_tokens(&[prompt("")]);
        let available = limit
            .saturating_sub(fixed)
            .saturating_mul(4)
            .min(MAX_TRANSCRIPT_BYTES);
        let focus = Focus::new(std::iter::once(query));
        let transcript = render_compaction_transcript(&to_summarize, &focus);
        anyhow::ensure!(
            available >= transcript.len().min(1024),
            "Context budget too small for a session summary"
        );
        let compact_messages = [prompt(&focus.excerpt(&transcript, available))];

        super::budget::model_attempt()?;
        let (delta_tx, _delta_rx) = mpsc::unbounded_channel();
        let response = self
            .provider
            .stream_chat(system, &compact_messages, &[], delta_tx)
            .await?;

        super::budget::tokens(&response.usage)?;
        self.session_usage.add(&response.usage);

        anyhow::ensure!(
            !response.content.trim().is_empty() && response.tool_calls.is_empty(),
            "Invalid session summary, retaining original history"
        );
        let mut next_history = vec![
            Message::user("[Session context compacted]"),
            Message::assistant(response.content, Vec::new()),
        ];
        next_history[0].uncertain_mutations.extend(
            to_summarize
                .iter()
                .flat_map(|message| message.uncertain_mutations.iter().cloned()),
        );
        self.ledger = self.ledger.snapshot(&self.history);
        self.ledger
            .archived_receipts
            .extend(to_summarize.iter().filter_map(|m| m.expected_file.clone()));
        self.ledger.archived += to_summarize
            .iter()
            .filter(|m| m.graph_request.is_some())
            .count();
        next_history.extend(verbatim_tail);
        self.history = next_history;
        self.undo_stack.clear();
        self.redo_stack.clear();

        let after = estimate_messages_tokens(&self.history);
        self.persist_session_including_empty().await?;

        let _ = event_tx.send(AgentEvent::Status(format!(
            "Compacted context: ~{} -> ~{} est. tokens",
            before, after
        )));
        Ok((before, after))
    }
}

fn render_compaction_transcript(messages: &[Message], focus: &Focus) -> String {
    let mut out = String::new();
    for msg in messages {
        match msg.role {
            Role::System => {
                if !msg.content.trim().is_empty() {
                    out.push_str(&format!("[system]\n{}\n\n", msg.content.trim()));
                }
            }
            Role::User => {
                let img_note = if msg.images.is_empty() {
                    String::new()
                } else {
                    format!(" [{} image(s) attached]", msg.images.len())
                };
                out.push_str(&format!("[user{img_note}]\n{}\n\n", msg.content.trim()));
            }
            Role::Assistant => {
                if !msg.content.trim().is_empty() {
                    out.push_str(&format!("[assistant]\n{}\n", msg.content.trim()));
                }
                for tc in &msg.tool_calls {
                    out.push_str(&format!(
                        "[assistant tool_call] {}({})\n",
                        tc.name,
                        tc.summary()
                    ));
                }
                out.push('\n');
            }
            Role::Tool => {
                if let Some(res) = &msg.tool_result {
                    let body = focus.excerpt(&res.output, MAX_SINGLE_TOOL_BYTES);
                    let status = if res.is_error { "error" } else { "ok" };
                    out.push_str(&format!(
                        "[tool {} ({status})]\n{}\n\n",
                        res.tool_name,
                        body.trim()
                    ));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolResult;

    #[test]
    fn compaction_keeps_goal_matching_tool_evidence_and_final_error() {
        let focus = Focus::new(["SENSOR_GAIN"]);
        let pad = "unrelated".repeat(10_000);
        let history = [
            Message::user("retain calibration"),
            Message::assistant(&pad, vec![]),
            Message::tool(ToolResult {
                tool_call_id: "id".into(),
                tool_name: "read_file".into(),
                output: format!("{pad}\nSENSOR_GAIN=47\n{pad}"),
                is_error: false,
                images: vec![],
                exit_code: None,
            }),
            Message::assistant(&pad, vec![]),
            Message::user("final failure"),
        ];
        let view = focus.excerpt(&render_compaction_transcript(&history, &focus), 4096);
        assert!(view.len() <= 4096);
        for fact in ["retain calibration", "SENSOR_GAIN=47", "final failure"] {
            assert!(view.contains(fact));
        }
    }
}

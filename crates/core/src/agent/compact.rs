use anyhow::Result;
use tokio::sync::mpsc;

use crate::agent::Agent;
use crate::context::estimate_messages_tokens;
use crate::event::AgentEvent;
use crate::types::{Message, Role};

const VERBATIM_TAIL_TURNS: usize = 2;
const MAX_TRANSCRIPT_CHARS: usize = 80_000;
const MAX_SINGLE_TOOL_CHARS: usize = 2_000;

impl Agent {
    /// Summarizes older conversation turns into a compact checkpoint while preserving the most
    /// recent verbatim turns (OpenCode verbatim-tail compaction pattern).
    pub async fn compact(
        &mut self,
        event_tx: mpsc::UnboundedSender<AgentEvent>,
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
        let transcript = render_compaction_transcript(&to_summarize);
        let compact_messages = vec![Message::user(format!(
            "Summarize the earlier coding-session transcript below into a concise, high-signal engineering checkpoint.\n\
             Include: (1) User goal, (2) Key files & architectural decisions, (3) Changes already completed, \
             (4) Open issues or constraints. Do not call any tools.\n\n\
             === TRANSCRIPT ===\n{transcript}\n=== END TRANSCRIPT ==="
        ))];

        let (delta_tx, _delta_rx) = mpsc::unbounded_channel();
        let response = self
            .provider
            .stream_chat(
                "You condense coding agent sessions into faithful, concise engineering summaries.",
                &compact_messages,
                &[],
                delta_tx,
            )
            .await?;

        self.session_usage.add(&response.usage);

        let mut next_history = vec![
            Message::user("[Session context compacted]"),
            Message::assistant(response.content, Vec::new()),
        ];
        next_history.extend(verbatim_tail);
        self.history = next_history;
        self.undo_stack.clear();
        self.redo_stack.clear();

        let after = estimate_messages_tokens(&self.history);
        self.persist_session().await;

        let _ = event_tx.send(AgentEvent::Status(format!(
            "Compacted context: ~{} -> ~{} est. tokens",
            before, after
        )));
        Ok((before, after))
    }
}

fn render_compaction_transcript(messages: &[Message]) -> String {
    let mut out = String::new();
    for msg in messages {
        if out.len() >= MAX_TRANSCRIPT_CHARS {
            out.push_str("\n... [earlier transcript truncated]");
            break;
        }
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
                    let body = if res.output.len() > MAX_SINGLE_TOOL_CHARS {
                        let cut = res.output.floor_char_boundary(MAX_SINGLE_TOOL_CHARS);
                        format!("{}... [truncated]", &res.output[..cut])
                    } else {
                        res.output.clone()
                    };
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
    if out.len() > MAX_TRANSCRIPT_CHARS {
        let cut = out.floor_char_boundary(MAX_TRANSCRIPT_CHARS);
        out.truncate(cut);
        out.push_str("\n... [transcript truncated]");
    }
    out
}

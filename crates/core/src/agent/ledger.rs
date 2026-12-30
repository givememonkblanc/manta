//! Durable execution metadata. Model context can be compacted independently.
use super::graph::node_call_id;
use crate::types::{Message, ToolCall, ToolSkip};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    #[default]
    Incomplete,
    TurnFinished,
    Verified,
    UnknownEffect,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExecutionLedger {
    pub run_id: String,
    pub outcome: RunOutcome,
    #[serde(default)]
    pub archived_receipts: Vec<crate::ExpectedFile>,
    #[serde(default)]
    pub acceptance_sha256: Option<String>,
    pub checks: usize,
    #[serde(default)]
    pub usage: super::budget::Usage,
    pub graphs: Vec<Checkpoint>,
    /// Requests, files and checkpoints that outlive the removed transcript.
    #[serde(default, skip_serializing_if = "super::carried::Carried::is_empty")]
    pub carried: super::carried::Carried,
    // Prefix already removed from the model transcript.
    pub(super) archived: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    #[serde(default = "new_id")]
    pub checkpoint_id: String,
    pub run_id: String,
    pub plan_rev: usize,
    pub request: ToolCall,
    pub nodes: Vec<Receipt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub node_id: String,
    pub operation_id: String,
    pub attempt_id: String,
    pub state: NodeState,
    pub output_sha256: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeState {
    Completed,
    Failed,
    Blocked,
    Rejected,
    Unknown,
    NotStarted,
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    digest
        .as_ref()
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            write!(hex, "{byte:02x}").unwrap();
            hex
        })
}

pub(super) fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

impl Checkpoint {
    pub(super) fn matches(&self, id: &str) -> bool {
        self.checkpoint_id == id || self.request.id == id
    }
    pub(super) fn follows(&self, parent: &Checkpoint) -> bool {
        self.request.arguments["resume_from"]
            .as_str()
            .is_some_and(|id| parent.matches(id))
    }
}

impl ExecutionLedger {
    pub(super) fn pending_ids(&self) -> Vec<&str> {
        self.graphs
            .iter()
            .take(self.archived)
            .rev()
            .filter(|g| {
                g.nodes.iter().any(|n| n.state != NodeState::Completed)
                    && !self.graphs.iter().any(|next| next.follows(g))
            })
            .take(8)
            .map(|g| g.checkpoint_id.as_str())
            .collect()
    }

    // Capture only the plan, identities and evidence, never copies of tool output.
    pub(super) fn snapshot(&self, history: &[Message]) -> Self {
        let mut next = self.clone();
        next.graphs.truncate(self.archived);
        for (i, message) in history.iter().enumerate() {
            let Some(request) = message.graph_request.as_deref() else {
                continue;
            };
            let old = self
                .graphs
                .get(next.graphs.len())
                .filter(|g| g.request == *request);
            let parent = next.graphs.iter().find(|g| {
                request.arguments["resume_from"]
                    .as_str()
                    .is_some_and(|id| g.matches(id))
            });
            let run_id = old
                .or(parent)
                .map_or_else(|| self.run_id.clone(), |g| g.run_id.clone());
            let mut nodes = Vec::new();
            for node in request.arguments["nodes"].as_array().into_iter().flatten() {
                let id = node["id"].as_str().unwrap_or_default();
                let child = node_call_id(&request.id, id);
                let previous = |g: &Checkpoint| g.nodes.iter().find(|n| n.node_id == id).cloned();
                let prior = old.and_then(previous);
                let operation_id = prior
                    .clone()
                    .or_else(|| parent.and_then(previous))
                    .map_or_else(new_id, |n| n.operation_id);
                let mut receipt = Receipt {
                    node_id: id.into(),
                    operation_id,
                    attempt_id: prior.map_or_else(new_id, |n| n.attempt_id),
                    state: NodeState::NotStarted,
                    output_sha256: None,
                };
                if let Some((pos, call)) = message
                    .tool_calls
                    .iter()
                    .enumerate()
                    .find(|(_, c)| c.id == child)
                {
                    receipt.state = NodeState::Unknown;
                    if let Some(m) = history.get(i + 1 + pos)
                        && let Some(r) = &m.tool_result
                        && r.tool_call_id == child
                        && r.tool_name == call.name
                        && node["tool"] == call.name
                        && node["arguments"] == call.arguments
                        && m.uncertain_mutations.is_empty()
                    {
                        receipt.state = match m.tool_skip {
                            Some(ToolSkip::Dependency) => NodeState::Blocked,
                            Some(ToolSkip::Rejected) => NodeState::Rejected,
                            None if r.is_error || r.exit_code.is_some_and(|c| c != 0) => {
                                NodeState::Failed
                            }
                            None => NodeState::Completed,
                        };
                        receipt.output_sha256 = Some(sha256(r.output.as_bytes()));
                    }
                }
                nodes.push(receipt);
            }
            next.graphs.push(Checkpoint {
                checkpoint_id: old.map_or_else(new_id, |g| g.checkpoint_id.clone()),
                run_id,
                plan_rev: next.graphs.len() + 1,
                request: request.clone(),
                nodes,
            });
        }
        if history.iter().any(|m| !m.uncertain_mutations.is_empty()) {
            next.outcome = RunOutcome::UnknownEffect;
        }
        next
    }
}

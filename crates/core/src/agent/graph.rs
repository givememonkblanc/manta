//! Compile a model's dependency graph into the same ordered call/result groups as
//! ordinary tool use. The mutation journal relies on this exact positional order.
use super::ledger::{ExecutionLedger, NodeState};
use crate::tool::{RiskLevel, ToolRegistry};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

use crate::types::{Message, ToolCall, ToolDefinition, ToolResult, ToolSkip};

pub(super) const NAME: &str = "run_graph";
const LIMIT: usize = 16;

pub(super) fn offer(tools: &mut Vec<ToolDefinition>) -> bool {
    if tools.is_empty() || tools.iter().any(|t| t.name == NAME) {
        return false;
    }
    tools.push(ToolDefinition {
        name: NAME.into(),
        description: "Use alone for dependent calls with known arguments. Each node names an offered tool. depends_on lists node IDs that must succeed first. Independent reads may overlap. After repairing a failed read, call run_graph with only resume_from from the latest failure. It rechecks required reads and runs unfinished nodes, never committed effects. For a read_file node use file_from to consume a write_file artifact with checksum validation. No command interpolation.".into(),
        parameters: json!({
            "type":"object",
            "properties":{"changed_inputs":{"type":"array","items":{"type":"string"},"description":"With resume_from on a completed read-only plan, recheck these nodes and only their downstream branches."},"resume_from":{"type":"string","description":"Previous graph checkpoint. Omit nodes when resuming."},"nodes":{"type":"array","minItems":1,"maxItems":LIMIT,
                "items":{"type":"object","required":["id","tool","arguments"],"properties":{
                    "id":{"type":"string","description":"Unique short identifier (letters, digits, - or _)."},
                    "tool":{"type":"string"},
                    "arguments":{"type":"object","description":"Arguments matching the named tool's schema."},
                    "file_from":{"type":"string","description":"A write_file dependency. Omit path in read_file arguments."},
                    "depends_on":{"type":"array","items":{"type":"string"}}
                }}
            }}
        }),
    });
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Graph {
    nodes: Vec<Node>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Node {
    id: String,
    tool: String,
    arguments: Map<String, Value>,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_from: Option<String>,
}

/// Each entry contains the positions of a node's prerequisites in the flattened group.
pub(super) type Dependencies = Vec<Vec<usize>>;

/// Prepare a new provider call without changing its ID or dispatching anything
/// until both the schedule and the checkpoint have been validated.
pub(super) fn prepare(
    calls: &mut Vec<ToolCall>,
    tools: &[ToolDefinition],
    ledger: &ExecutionLedger,
    registry: &ToolRegistry,
) -> Result<(ToolCall, Dependencies)> {
    ensure!(
        calls.len() == 1,
        "run_graph must be the only call in a response"
    );
    let mut request = calls[0].clone();
    let mut expanded = vec![request.clone()];
    if let Some(source) = request.arguments.get("resume_from") {
        ensure!(
            request.arguments.as_object().is_some_and(|o| o
                .keys()
                .all(|k| matches!(k.as_str(), "resume_from" | "changed_inputs"))),
            "resume_from accepts only optional changed_inputs"
        );
        let id = source
            .as_str()
            .filter(|s| !s.is_empty())
            .context("missing checkpoint ID")?;
        let nodes = residual(
            ledger,
            id,
            registry,
            request.arguments.get("changed_inputs"),
        )?;
        // Journal the remaining plan even if the parent checkpoint is later compacted.
        request.arguments["nodes"] = nodes.clone();
        expanded[0].arguments = json!({"nodes":nodes});
    }
    if expanded[0].arguments["nodes"]
        .as_array()
        .is_some_and(|nodes| nodes.iter().any(|n| n.get("file_from").is_some()))
    {
        let Graph { mut nodes } = serde_json::from_value(expanded[0].arguments.clone())?;
        ensure!(nodes.len() <= LIMIT, "too many nodes");
        for i in 0..nodes.len() {
            let Some(source) = nodes[i].file_from.take() else {
                continue;
            };
            ensure!(
                nodes[i].tool == "read_file"
                    && nodes[i].depends_on.contains(&source)
                    && !nodes[i].arguments.contains_key("path")
                    && !nodes[i].arguments.contains_key("expected_sha256"),
                "invalid file_from consumer"
            );
            let producer = nodes
                .iter()
                .find(|n| n.id == source && n.tool == "write_file")
                .context("file_from needs a write_file producer")?;
            let path = producer
                .arguments
                .get("path")
                .and_then(Value::as_str)
                .context("missing artifact path")?
                .to_owned();
            let bytes = producer
                .arguments
                .get("content")
                .and_then(Value::as_str)
                .context("missing artifact content")?
                .as_bytes();
            ensure!(bytes.len() <= 4 * 1024 * 1024, "artifact exceeds 4 MiB");
            let hash = crate::ExpectedFile::new(path.clone().into(), bytes).sha256;
            nodes[i].arguments.insert("path".into(), json!(path));
            nodes[i]
                .arguments
                .insert("expected_sha256".into(), json!(hash));
        }
        request.arguments["nodes"] = serde_json::to_value(nodes)?;
        expanded[0].arguments["nodes"] = request.arguments["nodes"].clone();
    }
    let parents = schedule(&mut expanded, tools)?;
    *calls = expanded;
    Ok((request, parents))
}

fn residual(
    ledger: &ExecutionLedger,
    source: &str,
    registry: &ToolRegistry,
    changed: Option<&Value>,
) -> Result<Value> {
    let mut matches = ledger.graphs.iter().filter(|g| g.matches(source));
    let checkpoint = matches.next().context("unknown graph checkpoint")?;
    ensure!(matches.next().is_none(), "ambiguous graph checkpoint");
    ensure!(
        !ledger.graphs.iter().any(|g| g.follows(checkpoint)),
        "checkpoint already resumed; use the newest graph result"
    );
    let request = &checkpoint.request;
    let mut nodes: Vec<Node> = serde_json::from_value(request.arguments["nodes"].clone())?;

    let mut pending = HashSet::new();
    let mut reads = HashSet::new();
    for node in &nodes {
        let id = &node.id;
        let tool = node.tool.as_str();
        let is_read =
            registry.get(tool).context("tool unavailable")?.risk_level() == RiskLevel::ReadOnly;
        if is_read {
            reads.insert(id.to_owned());
        }
        let receipt = checkpoint
            .nodes
            .iter()
            .find(|n| n.node_id == *id)
            .context("missing checkpoint result")?;
        match receipt.state {
            NodeState::Completed => continue,
            NodeState::Blocked | NodeState::NotStarted => {}
            NodeState::Failed if is_read => {}
            NodeState::Unknown => {
                anyhow::bail!("unconfirmed outcome at {id}; inspect before continuing")
            }
            _ => anyhow::bail!(
                "node {id} was refused or may have side effects; inspect before continuing"
            ),
        }
        pending.insert(id.to_owned());
    }
    if let Some(changed) = changed {
        ensure!(
            pending.is_empty() && reads.len() == nodes.len(),
            "changed_inputs requires a completed read-only graph"
        );
        let ids: Vec<String> = serde_json::from_value(changed.clone())?;
        ensure!(
            !ids.is_empty() && ids.len() <= LIMIT && ids.iter().all(|id| reads.contains(id)),
            "invalid changed_inputs"
        );
        pending.extend(ids);
        loop {
            let before = pending.len();
            for node in &nodes {
                if node.depends_on.iter().any(|id| pending.contains(id)) {
                    pending.insert(node.id.clone());
                }
            }
            if pending.len() == before {
                break;
            }
        }
    }
    ensure!(!pending.is_empty(), "graph is already complete");
    // Recheck read prerequisites of unfinished work, but never replay a committed
    // operation or a successful branch unrelated to the remaining work.
    while changed.is_none() {
        let before = pending.len();
        for node in &nodes {
            if pending.contains(&node.id) {
                pending.extend(
                    node.depends_on
                        .iter()
                        .filter(|id| reads.contains(*id))
                        .cloned(),
                );
            }
        }
        if before == pending.len() {
            break;
        }
    }
    nodes.retain(|node| pending.contains(&node.id));
    for node in &mut nodes {
        node.depends_on.retain(|id| pending.contains(id));
    }
    Ok(serde_json::to_value(nodes)?)
}

fn schedule(calls: &mut Vec<ToolCall>, tools: &[ToolDefinition]) -> Result<Dependencies> {
    ensure!(
        calls.len() == 1,
        "run_graph must be the only call in a response"
    );
    let Graph { mut nodes } = serde_json::from_value(calls[0].arguments.clone())?;
    ensure!(
        (1..=LIMIT).contains(&nodes.len()),
        "expected 1..={LIMIT} nodes"
    );
    for (i, node) in nodes.iter().enumerate() {
        ensure!(
            (1..=32).contains(&node.id.len())
                && node
                    .id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            "invalid node identifier"
        );
        ensure!(
            !nodes[..i].iter().any(|n| n.id == node.id),
            "duplicate node {}",
            node.id
        );
        ensure!(
            node.tool != NAME && tools.iter().any(|t| t.name == node.tool),
            "unavailable tool at node {}",
            node.id
        );
        ensure!(
            node.depends_on.len() <= LIMIT
                && node
                    .depends_on
                    .iter()
                    .all(|id| nodes.iter().any(|n| &n.id == id)),
            "invalid dependencies at node {}",
            node.id
        );
    }

    let mut ordered = Vec::with_capacity(nodes.len());
    let mut positions = HashMap::new();
    let mut parents = Dependencies::new();
    while !nodes.is_empty() {
        let (ready, waiting): (Vec<_>, _) = nodes
            .into_iter()
            .partition(|n| n.depends_on.iter().all(|id| positions.contains_key(id)));
        ensure!(!ready.is_empty(), "dependency cycle");
        for node in ready {
            parents.push(node.depends_on.iter().map(|id| positions[id]).collect());
            ordered.push(ToolCall {
                id: node_call_id(&calls[0].id, &node.id),
                name: node.tool,
                arguments: Value::Object(node.arguments),
            });
            positions.insert(node.id, ordered.len() - 1);
        }
        nodes = waiting;
    }
    *calls = ordered;
    Ok(parents)
}

// Keep IDs short even for providers with long opaque call IDs.
pub(super) fn node_call_id(graph: &str, node: &str) -> String {
    let key = format!("{graph}:{node}");
    let digest = ring::digest::digest(&ring::digest::SHA256, key.as_bytes());
    let tag = u64::from_be_bytes(digest.as_ref()[..8].try_into().unwrap());
    format!("graph_{tag:016x}_{node:.17}")
}

/// Keep the per-operation journal intact, but show the model its actual call and
/// one matching result. Otherwise it can mistake expanded nodes for a missed graph.
pub(super) fn project(messages: &mut Vec<Message>, ledger: &ExecutionLedger) {
    let mut plans = ledger.graphs.iter().rev();
    for i in (0..messages.len()).rev() {
        let Some(mut request) = messages[i].graph_request.take() else {
            continue;
        };
        let checkpoint = plans
            .next()
            .filter(|g| g.request == *request)
            .map_or(request.id.as_str(), |g| g.checkpoint_id.as_str());
        let Some(nodes) = request.arguments["nodes"].as_array() else {
            continue;
        };
        let count = messages[i].tool_calls.len();
        if count == 0 || count > nodes.len() || i + count >= messages.len() {
            continue;
        }
        let mut outputs = Vec::new();
        let mut images = Vec::new();
        let mut failed = false;
        for node in nodes {
            let Some(id) = node["id"].as_str() else { break };
            let child = node_call_id(&request.id, id);
            let Some(pos) = messages[i].tool_calls.iter().position(|c| c.id == child) else {
                outputs.push(json!({"id":id, "state":"not_started", "is_error":true, "resume_from":checkpoint}));
                failed = true;
                continue;
            };
            let message = &messages[i + 1 + pos];
            let Some(result) = message
                .tool_result
                .as_ref()
                .filter(|r| r.tool_call_id == child)
            else {
                break;
            };
            let error = result.is_error || result.exit_code.is_some_and(|code| code != 0);
            let state = match message.tool_skip {
                Some(ToolSkip::Dependency) => "blocked",
                Some(ToolSkip::Rejected) => "rejected",
                None if !message.uncertain_mutations.is_empty() => "uncertain",
                None if error => "failed",
                None => "completed",
            };
            let mut row = json!({"checkpoint_id":checkpoint,"id":id,"state":state,"is_error":error,"exit_code":result.exit_code,"output":result.output});
            if error {
                row["resume_from"] = json!(checkpoint);
            }
            outputs.push(row);
            images.extend(result.images.iter().cloned());
            failed |= error;
        }
        if outputs.len() != nodes.len() {
            continue;
        }
        if let Some(args) = request.arguments.as_object_mut()
            && args.contains_key("resume_from")
        {
            args.remove("nodes");
        }
        let result = Message::tool(ToolResult {
            tool_call_id: request.id.clone(),
            tool_name: NAME.into(),
            output: Value::Array(outputs).to_string(),
            is_error: failed,
            exit_code: None,
            images,
        });
        messages[i].tool_calls = vec![*request];
        messages.splice(i + 1..=i + count, [result]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_sees_one_original_graph_with_results_matched_by_node_after_reload() {
        let request = ToolCall {
            id: "outer".into(),
            name: NAME.into(),
            arguments: json!({"nodes":[
                {"id":"last","tool":"read","arguments":{},"depends_on":["first"]},
                {"id":"first","tool":"read","arguments":{}}
            ]}),
        };
        let mut calls = vec![request.clone()];
        let tools = [ToolDefinition {
            name: "read".into(),
            description: String::new(),
            parameters: json!({}),
        }];
        schedule(&mut calls, &tools).unwrap();
        let mut group = Message::assistant("inspect", calls.clone());
        group.graph_request = Some(Box::new(request.clone()));
        let mut history = vec![group];
        for (i, call) in calls.into_iter().enumerate() {
            history.push(Message::tool(ToolResult {
                tool_call_id: call.id,
                tool_name: call.name,
                output: i.to_string(),
                is_error: i == 1,
                exit_code: None,
                images: vec![],
            }));
        }
        let mut loaded = serde_json::from_value(serde_json::to_value(history).unwrap()).unwrap();
        project(&mut loaded, &ExecutionLedger::default());
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].tool_calls, [request]);
        let result = loaded[1].tool_result.as_ref().unwrap();
        assert_eq!(result.tool_call_id, "outer");
        assert!(result.is_error);
        let rows: Value = serde_json::from_str(&result.output).unwrap();
        assert_eq!(rows[0]["id"], "last");
        assert_eq!(rows[0]["output"], "1");
        assert_eq!(rows[1]["id"], "first");
        assert_eq!(rows[1]["output"], "0");
    }

    #[test]
    fn invalid_graphs_never_expand_even_a_valid_prefix() {
        let tools = [ToolDefinition {
            name: "read".into(),
            description: String::new(),
            parameters: json!({}),
        }];
        let node = json!({"id":"x","tool":"read","arguments":{}});
        for nodes in [
            json!([]),
            json!(vec![node.clone(); LIMIT + 1]),
            json!([node, node]),
            json!([node, {"id":"y","tool":"read","arguments":{},"depends_on":["missing"]}]),
            json!([node, {"id":"y","tool":"read","arguments":{},"depends_on":["z"]},
                {"id":"z","tool":"read","arguments":{},"depends_on":["y"]}]),
            json!([node, {"id":"y","tool":"read","arguments":{},"depends_on":["y"]}]),
            json!([node, {"id":"y","tool":"write","arguments":{}}]),
            json!([node, {"id":"y","tool":"run_graph","arguments":{}}]),
            json!([node, {"id":"y","tool":"read","arguments":{},"depends":["x"]}]),
        ] {
            let request = ToolCall {
                id: "g".into(),
                name: NAME.into(),
                arguments: json!({"nodes":nodes}),
            };
            let mut calls = vec![request.clone()];
            assert!(schedule(&mut calls, &tools).is_err());
            assert_eq!(calls, [request]);
        }
    }
}

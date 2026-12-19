use crate::types::{TokenUsage, ToolCall, ToolResult};

#[derive(Debug, Clone)]
pub enum AgentEvent {
    /// Assistant streamed text chunk.
    TextDelta(String),
    /// End of a single LLM response stream (before tool execution if any).
    AssistantMessageEnd {
        has_tool_calls: bool,
        usage: TokenUsage,
    },
    /// A tool is about to execute (after approval if required).
    ToolCallStarted {
        call: ToolCall,
        preview: Option<String>,
    },
    /// Incremental live output streamed while a tool (e.g. `run_command`) is running.
    ToolOutputDelta { tool_name: String, chunk: String },
    /// A tool execution finished.
    ToolCallFinished { result: ToolResult },
    /// A tool call was rejected by the user or mode/approval policy.
    ToolCallRejected { call: ToolCall, reason: String },
    /// The current turn was cancelled by user interrupt (`Ctrl+C`).
    Cancelled,
    /// Informational status message from the agent loop.
    Status(String),
    /// Full user turn completed (no more tool calls).
    TurnCompleted {
        total_usage: TokenUsage,
        steps: usize,
    },
}

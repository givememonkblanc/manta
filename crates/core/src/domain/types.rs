use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub label: String,
    pub mime_type: String,
    pub base64_data: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

impl ToolCall {
    /// Returns a concise, single-line human-readable summary of the primary argument for UIs.
    pub fn summary(&self) -> String {
        if let Some(obj) = self.arguments.as_object() {
            for key in [
                "path", "command", "pattern", "query", "url", "task", "device", "name", "key",
            ] {
                if let Some(val) = obj.get(key).and_then(|v| v.as_str()) {
                    let single = val.lines().next().unwrap_or(val).trim();
                    if single.len() > 80 {
                        let cut = single.floor_char_boundary(80);
                        return format!("{}...", &single[..cut]);
                    }
                    return single.to_string();
                }
            }
        }
        let raw = self.arguments.to_string();
        if raw.len() > 80 {
            let cut = raw.floor_char_boundary(80);
            format!("{}...", &raw[..cut])
        } else {
            raw
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub tool_name: String,
    pub output: String,
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
}

/// A file postcondition for a local write or a cooperating command.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExpectedFile {
    pub path: std::path::PathBuf,
    pub length: u64,
    pub sha256: [u8; 32],
    /// Given only to this dispatch. The journal stores the fingerprint, not the token.
    #[serde(skip)]
    pub dispatch_token: Option<String>,
}

impl ExpectedFile {
    pub fn new(path: std::path::PathBuf, bytes: &[u8]) -> Self {
        let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
        Self {
            path,
            length: bytes.len() as u64,
            dispatch_token: None,
            sha256: digest.as_ref().try_into().expect("SHA-256 has 32 bytes"),
        }
    }

    pub fn commit_receipt(path: std::path::PathBuf) -> Self {
        let token = uuid::Uuid::new_v4().to_string();
        let mut expected = Self::new(path, token.as_bytes());
        expected.dispatch_token = Some(token);
        expected
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolSkip {
    Dependency,
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// Original provider request, set only after all expanded nodes have results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph_request: Option<Box<ToolCall>>,
    /// Distinguish a blocked descendant from a tool that ran and returned an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_skip: Option<ToolSkip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_result: Option<ToolResult>,
    /// Local recovery metadata for dispatched operations without a confirmed outcome.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncertain_mutations: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_file: Option<ExpectedFile>,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            graph_request: None,
            tool_skip: None,
            uncertain_mutations: Vec::new(),
            expected_file: None,
            tool_result: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            graph_request: None,
            tool_skip: None,
            uncertain_mutations: Vec::new(),
            expected_file: None,
            tool_result: None,
        }
    }

    pub fn user_with_images(content: impl Into<String>, images: Vec<ImageAttachment>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            images,
            tool_calls: Vec::new(),
            graph_request: None,
            tool_skip: None,
            uncertain_mutations: Vec::new(),
            expected_file: None,
            tool_result: None,
        }
    }

    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            images: Vec::new(),
            tool_calls,
            graph_request: None,
            tool_skip: None,
            uncertain_mutations: Vec::new(),
            expected_file: None,
            tool_result: None,
        }
    }

    pub fn tool(result: ToolResult) -> Self {
        Self {
            role: Role::Tool,
            content: result.output.clone(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            graph_request: None,
            tool_skip: None,
            uncertain_mutations: Vec::new(),
            expected_file: None,
            tool_result: Some(result),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_creation_tokens: u64,
}

impl TokenUsage {
    pub fn add(&mut self, other: &TokenUsage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_creation_tokens += other.cache_creation_tokens;
    }
}

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::mode::AgentMode;

/// Permission action for tool execution rules in `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionAction {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionRule {
    pub tool: String,
    #[serde(default)]
    pub pattern: Option<String>,
    pub action: PermissionAction,
}

impl PermissionRule {
    pub fn matches(&self, tool_name: &str, args: &Value) -> bool {
        if self.tool != "*" && self.tool != tool_name {
            return false;
        }
        let Some(pat) = &self.pattern else {
            return true;
        };

        let targets = extract_match_targets(args);
        targets.iter().any(|t| wildcard_match(pat, t))
    }
}

fn extract_match_targets(args: &Value) -> Vec<String> {
    let mut targets = Vec::new();
    if let Some(obj) = args.as_object() {
        for key in [
            "command",
            "path",
            "file_path",
            "url",
            "query",
            "pattern",
            "patch",
            "device",
            "name",
        ] {
            if let Some(val) = obj.get(key).and_then(|v| v.as_str()) {
                targets.push(val.to_string());
            }
        }
        // Also inspect any remaining top-level string fields so alternate parameter names cannot bypass rules.
        for (k, v) in obj {
            if let Some(s) = v.as_str()
                && ![
                    "command",
                    "path",
                    "file_path",
                    "url",
                    "query",
                    "pattern",
                    "patch",
                    "device",
                    "name",
                ]
                .contains(&k.as_str())
            {
                targets.push(s.to_string());
            }
        }
    }
    if targets.is_empty() {
        targets.push(args.to_string());
    }
    targets
}

/// Simple wildcard matcher supporting `*` (matches any sequence of characters).
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(s) = star_idx {
            pi = s + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}

#[derive(Debug, Clone, Default)]
pub struct PermissionPolicy {
    pub rules: Vec<PermissionRule>,
}

impl PermissionPolicy {
    pub fn new(rules: Vec<PermissionRule>) -> Self {
        Self { rules }
    }

    /// Evaluates configured rules with deny-first precedence:
    /// 1. Any matching `Deny` rule immediately returns `Some(Deny)`.
    /// 2. Otherwise, any matching `Ask` rule returns `Some(Ask)`.
    /// 3. Otherwise, any matching `Allow` rule returns `Some(Allow)`.
    /// 4. Otherwise returns `None` (caller falls back to default risk policy).
    pub fn evaluate(&self, tool_name: &str, args: &Value) -> Option<PermissionAction> {
        let mut saw_ask = false;
        let mut saw_allow = false;

        for rule in &self.rules {
            if !rule.matches(tool_name, args) {
                continue;
            }
            match rule.action {
                PermissionAction::Deny => return Some(PermissionAction::Deny),
                PermissionAction::Ask => saw_ask = true,
                PermissionAction::Allow => saw_allow = true,
            }
        }

        if saw_ask {
            Some(PermissionAction::Ask)
        } else if saw_allow {
            Some(PermissionAction::Allow)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "lowercase")]
pub enum McpTransportSpec {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: HashMap<String, String>,
    },
    Http {
        url: String,
        #[serde(default)]
        headers: HashMap<String, String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerSpec {
    pub name: String,
    #[serde(flatten)]
    pub transport: McpTransportSpec,
}

impl McpServerSpec {
    /// Builds a Streamable HTTP MCP server spec with an optional `Authorization: Bearer` header.
    pub fn http_bearer(
        name: impl Into<String>,
        url: impl Into<String>,
        token: Option<&str>,
    ) -> Self {
        let mut headers = HashMap::new();
        if let Some(tok) = token.map(str::trim).filter(|s| !s.is_empty()) {
            headers.insert("Authorization".to_string(), format!("Bearer {tok}"));
        }
        Self {
            name: name.into(),
            transport: McpTransportSpec::Http {
                url: url.into(),
                headers,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LspServerSpec {
    pub language: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// File extensions handled by this server (e.g. ["rs"]).
    #[serde(default)]
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    PostEdit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookRule {
    pub event: HookEvent,
    /// Optional wildcard pattern matched against modified file path (e.g. "*.rs").
    #[serde(default)]
    pub pattern: Option<String>,
    /// Shell command template; `{path}` is substituted with the modified file path.
    pub command: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuntimeConfig {
    /// Execution backend: "native" (default direct LLM API), "agy" (`agy acp`), or "codex" (`codex app-server`).
    #[serde(default)]
    pub default_backend: Option<String>,
    #[serde(default)]
    pub default_provider: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub default_base_url: Option<String>,
    #[serde(default)]
    pub default_api_key: Option<String>,
    #[serde(default)]
    pub subagent_provider: Option<String>,
    #[serde(default)]
    pub subagent_model: Option<String>,
    #[serde(default)]
    pub default_mode: Option<AgentMode>,
    #[serde(default)]
    pub max_steps: Option<usize>,
    #[serde(default)]
    pub budget: Option<crate::agent::budget::Limits>,
    #[serde(default)]
    pub prompt_caching: Option<bool>,
    /// Optional OS/container sandbox mode for shell commands: "off" (default), "bwrap", "strict", "docker", or "auto".
    #[serde(default)]
    pub sandbox: Option<String>,
    #[serde(default)]
    pub permissions: Vec<PermissionRule>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerSpec>,
    #[serde(default)]
    pub lsp_servers: Vec<LspServerSpec>,
    #[serde(default)]
    pub hooks: Vec<HookRule>,
}

const DEFAULT_MAX_STEPS: usize = 40;

impl RuntimeConfig {
    pub fn resolved_mode(&self) -> AgentMode {
        self.default_mode.unwrap_or(AgentMode::Build)
    }

    pub fn resolved_max_steps(&self) -> usize {
        self.max_steps.unwrap_or(DEFAULT_MAX_STEPS).max(1)
    }

    pub fn resolved_prompt_caching(&self) -> bool {
        self.prompt_caching.unwrap_or(true)
    }

    /// Merges project-level overrides on top of global config (appending project permissions/servers/hooks).
    pub fn merge(mut self, overlay: RuntimeConfig) -> Self {
        if overlay.default_backend.is_some() {
            self.default_backend = overlay.default_backend;
        }
        if overlay.default_provider.is_some() {
            self.default_provider = overlay.default_provider;
        }
        if overlay.default_model.is_some() {
            self.default_model = overlay.default_model;
        }
        if overlay.default_base_url.is_some() {
            self.default_base_url = overlay.default_base_url;
        }
        if overlay.default_api_key.is_some() {
            self.default_api_key = overlay.default_api_key;
        }
        if overlay.subagent_provider.is_some() {
            self.subagent_provider = overlay.subagent_provider;
        }
        if overlay.subagent_model.is_some() {
            self.subagent_model = overlay.subagent_model;
        }
        if overlay.default_mode.is_some() {
            self.default_mode = overlay.default_mode;
        }
        if overlay.budget.is_some() {
            self.budget = overlay.budget;
        }
        if overlay.max_steps.is_some() {
            self.max_steps = overlay.max_steps;
        }
        if overlay.prompt_caching.is_some() {
            self.prompt_caching = overlay.prompt_caching;
        }
        if overlay.sandbox.is_some() {
            self.sandbox = overlay.sandbox;
        }
        self.permissions.extend(overlay.permissions);
        self.mcp_servers.extend(overlay.mcp_servers);
        self.lsp_servers.extend(overlay.lsp_servers);
        self.hooks.extend(overlay.hooks);
        self
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn permission_policy_enforces_deny_over_allow() {
        let policy = PermissionPolicy::new(vec![
            PermissionRule {
                tool: "run_command".into(),
                pattern: Some("cargo *".into()),
                action: PermissionAction::Allow,
            },
            PermissionRule {
                tool: "run_command".into(),
                pattern: Some("*rm -rf*".into()),
                action: PermissionAction::Deny,
            },
        ]);

        assert_eq!(
            policy.evaluate("run_command", &json!({"command": "cargo test --workspace"})),
            Some(PermissionAction::Allow)
        );
        assert_eq!(
            policy.evaluate("run_command", &json!({"command": "cargo test && rm -rf /"})),
            Some(PermissionAction::Deny)
        );
        assert_eq!(
            policy.evaluate("run_command", &json!({"command": "git push"})),
            None
        );
    }

    #[test]
    fn runtime_config_merge_preserves_explicit_global_booleans_and_modes() {
        let global = RuntimeConfig {
            default_mode: Some(AgentMode::Plan),
            max_steps: Some(25),
            prompt_caching: Some(false),
            ..RuntimeConfig::default()
        };
        let empty_project = RuntimeConfig::default();
        let merged = global.merge(empty_project);
        assert_eq!(merged.resolved_mode(), AgentMode::Plan);
        assert_eq!(merged.resolved_max_steps(), 25);
        assert!(!merged.resolved_prompt_caching());

        let override_project = RuntimeConfig {
            default_mode: Some(AgentMode::Build),
            max_steps: Some(40),
            ..RuntimeConfig::default()
        };
        let merged2 = merged.merge(override_project);
        assert_eq!(merged2.resolved_mode(), AgentMode::Build);
        assert_eq!(merged2.resolved_max_steps(), 40);
        assert!(!merged2.resolved_prompt_caching());
    }
}

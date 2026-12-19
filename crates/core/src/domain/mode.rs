use serde::{Deserialize, Serialize};

use crate::tool::RiskLevel;

/// Operational mode of the coding agent (inspired by OpenCode's PLAN/BUILD switch).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentMode {
    /// Full coding mode: read, edit, write, and execute shell commands.
    #[default]
    Build,
    /// Read-only analysis & planning mode: blocks file writes and shell mutations.
    Plan,
}

impl AgentMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Plan => "plan",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Build => Self::Plan,
            Self::Plan => Self::Build,
        }
    }

    pub fn allows_risk(&self, risk: RiskLevel) -> bool {
        match self {
            Self::Build => true,
            Self::Plan => risk == RiskLevel::ReadOnly,
        }
    }
}

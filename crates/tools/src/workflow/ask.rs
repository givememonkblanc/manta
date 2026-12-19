use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use rustcode_core::{
    NonInteractivePrompter, RiskLevel, Tool, ToolContext, ToolOutput, UserPrompter, UserQuestion,
};
use serde_json::{Value, json};

/// Lets the agent pose structured clarification questions (with recommended options)
/// early instead of exhaustively exploring unrelated paths on ambiguous requests.
pub struct AskUserQuestionTool {
    prompter: Arc<dyn UserPrompter>,
}

impl AskUserQuestionTool {
    pub fn new(prompter: Arc<dyn UserPrompter>) -> Self {
        Self { prompter }
    }

    pub fn non_interactive() -> Self {
        Self::new(Arc::new(NonInteractivePrompter))
    }
}

#[async_trait]
impl Tool for AskUserQuestionTool {
    fn name(&self) -> &str {
        "ask_user_question"
    }

    fn description(&self) -> &str {
        "Ask the user 1-3 concise clarifying questions with suggested options when a request is genuinely ambiguous and multiple distinct paths exist."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::ReadOnly
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array",
                    "description": "1 to 3 concise clarifying questions.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": {
                                "type": "string",
                                "description": "Clear question text."
                            },
                            "options": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "2 to 4 short choices (put recommended option first)."
                            }
                        },
                        "required": ["question"]
                    }
                }
            },
            "required": ["questions"]
        })
    }

    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(raw) = input.get("questions") else {
            return Ok(ToolOutput::err("Missing required parameter: questions"));
        };
        let questions: Vec<UserQuestion> = match serde_json::from_value(raw.clone()) {
            Ok(q) => q,
            Err(e) => return Ok(ToolOutput::err(format!("Invalid questions array: {e}"))),
        };
        if questions.is_empty() {
            return Ok(ToolOutput::err("questions array cannot be empty"));
        }

        if let Some(answers) = self.prompter.ask(&questions).await {
            let mut lines = Vec::with_capacity(questions.len());
            for (idx, q) in questions.iter().enumerate() {
                let ans = answers.get(idx).map(String::as_str).unwrap_or("(skipped)");
                lines.push(format!(
                    "Q{}: {}\nA{}: {}",
                    idx + 1,
                    q.question,
                    idx + 1,
                    ans
                ));
            }
            return Ok(ToolOutput::ok(lines.join("\n\n")));
        }

        // Non-interactive / one-shot mode: instruct the model to present these questions cleanly and stop.
        let mut formatted = String::from(
            "Non-interactive session: do NOT call more tools. Present these clarifying questions concisely to the user in your final reply and wait for their answer:\n",
        );
        for (idx, q) in questions.iter().enumerate() {
            formatted.push_str(&format!("\n{}. {}", idx + 1, q.question));
            for opt in &q.options {
                formatted.push_str(&format!("\n   - {opt}"));
            }
        }
        Ok(ToolOutput::ok(formatted))
    }
}

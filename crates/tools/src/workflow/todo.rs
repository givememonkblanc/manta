use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use rustcode_core::{Tool, ToolContext, ToolOutput};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoItem {
    pub title: String,
    pub status: String,
}

#[derive(Default, Clone)]
pub struct TodoWriteTool {
    items: Arc<Mutex<Vec<TodoItem>>>,
}

impl TodoWriteTool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> Vec<TodoItem> {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[async_trait]
impl Tool for TodoWriteTool {
    fn name(&self) -> &str {
        "todo_write"
    }

    fn description(&self) -> &str {
        "Create or update the working checklist for multi-step coding tasks."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "items": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": { "type": "string" },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "done"]
                            }
                        },
                        "required": ["title", "status"]
                    }
                }
            },
            "required": ["items"]
        })
    }

    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let parsed: Vec<TodoItem> = match input.get("items") {
            Some(v) => serde_json::from_value(v.clone())?,
            None => return Ok(ToolOutput::err("Missing required parameter: items")),
        };

        let mut guard = self.items.lock().unwrap_or_else(|e| e.into_inner());
        *guard = parsed.clone();

        let rendered: Vec<String> = parsed
            .iter()
            .map(|item| {
                let mark = match item.status.as_str() {
                    "done" => "[x]",
                    "in_progress" => "[~]",
                    _ => "[ ]",
                };
                format!("{mark} {}", item.title)
            })
            .collect();

        Ok(ToolOutput::ok(format!(
            "Updated checklist ({} items):\n{}",
            rendered.len(),
            rendered.join("\n")
        )))
    }
}

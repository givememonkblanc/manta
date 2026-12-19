use std::path::PathBuf;
use std::sync::Mutex;

use async_trait::async_trait;
use base64::Engine as _;
use rustcode_protocol::{NodeCommand, NodeCommandResult};

use super::{NodeExecutor, render_svg_screen, run_shell};

/// Interactive virtual screen executor for local testing & live Control Room demos.
pub struct VirtualScreenExecutor {
    title: String,
    workdir: PathBuf,
    events: Mutex<Vec<String>>,
}

impl VirtualScreenExecutor {
    pub fn new(title: impl Into<String>, workdir: PathBuf) -> Self {
        Self {
            title: title.into(),
            workdir,
            events: Mutex::new(vec!["Virtual desktop ready.".to_string()]),
        }
    }

    fn record(&self, line: String) {
        let mut guard = self.events.lock().unwrap();
        guard.push(line);
        if guard.len() > 12 {
            guard.remove(0);
        }
    }

    fn snapshot_svg(&self) -> (String, String) {
        let lines = self.events.lock().unwrap().clone();
        let svg = render_svg_screen(&self.title, &lines);
        let b64 = base64::engine::general_purpose::STANDARD.encode(svg.as_bytes());
        (b64, "image/svg+xml".to_string())
    }
}

#[async_trait]
impl NodeExecutor for VirtualScreenExecutor {
    async fn execute(&self, command: NodeCommand) -> NodeCommandResult {
        match command {
            NodeCommand::Screenshot => {
                let (b64, mime) = self.snapshot_svg();
                NodeCommandResult {
                    ok: true,
                    output: format!("Captured virtual screen for '{}'", self.title),
                    image_base64: Some(b64),
                    image_mime: Some(mime),
                }
            }
            NodeCommand::Click { x, y, button } => {
                self.record(format!("CLICK ({x}, {y}) [{button}]"));
                let (b64, mime) = self.snapshot_svg();
                NodeCommandResult {
                    ok: true,
                    output: format!("Clicked ({x}, {y}) [{button}]"),
                    image_base64: Some(b64),
                    image_mime: Some(mime),
                }
            }
            NodeCommand::TypeText { text } => {
                self.record(format!("TYPE \"{text}\""));
                let (b64, mime) = self.snapshot_svg();
                NodeCommandResult {
                    ok: true,
                    output: format!("Typed \"{text}\""),
                    image_base64: Some(b64),
                    image_mime: Some(mime),
                }
            }
            NodeCommand::KeyPress { key } => {
                self.record(format!("KEY [{key}]"));
                let (b64, mime) = self.snapshot_svg();
                NodeCommandResult {
                    ok: true,
                    output: format!("Pressed key [{key}]"),
                    image_base64: Some(b64),
                    image_mime: Some(mime),
                }
            }
            NodeCommand::Scroll { delta_y } => {
                self.record(format!("SCROLL dy={delta_y}"));
                let (b64, mime) = self.snapshot_svg();
                NodeCommandResult {
                    ok: true,
                    output: format!("Scrolled {delta_y}"),
                    image_base64: Some(b64),
                    image_mime: Some(mime),
                }
            }
            NodeCommand::Shell {
                command,
                timeout_secs,
            } => {
                self.record(format!("$ {command}"));
                run_shell(&self.workdir, &command, timeout_secs).await
            }
        }
    }
}

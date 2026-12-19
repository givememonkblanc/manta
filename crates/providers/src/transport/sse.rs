use anyhow::{Context, Result};
use futures_util::StreamExt;
use reqwest::Response;

/// Lightweight incremental Server-Sent Events (SSE) parser shared across providers.
#[derive(Debug, Default)]
pub struct SseParser {
    buffer: Vec<u8>,
    current_event: Option<String>,
    current_data: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

impl SseParser {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();

        while let Some(pos) = self.buffer.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = self.buffer.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            let line = line.trim_end_matches(['\r', '\n']);

            if line.is_empty() {
                if let Some(ev) = self.flush_current() {
                    events.push(ev);
                }
                continue;
            }

            self.process_line(line);
        }

        events
    }

    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut events = Vec::new();
        if !self.buffer.is_empty() {
            let tail = std::mem::take(&mut self.buffer);
            let line = String::from_utf8_lossy(&tail);
            for sub in line.split('\r') {
                let trimmed = sub.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    if let Some(ev) = self.flush_current() {
                        events.push(ev);
                    }
                } else {
                    self.process_line(trimmed);
                }
            }
        }
        if let Some(ev) = self.flush_current() {
            events.push(ev);
        }
        events
    }

    fn process_line(&mut self, line: &str) {
        if line.starts_with(':') {
            return;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            self.current_event = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            let data = rest.strip_prefix(' ').unwrap_or(rest);
            self.current_data.push(data.to_string());
        }
    }

    fn flush_current(&mut self) -> Option<SseEvent> {
        if self.current_data.is_empty() {
            self.current_event = None;
            return None;
        }
        let data = self.current_data.join("\n");
        self.current_data.clear();
        let event = self.current_event.take();
        Some(SseEvent { event, data })
    }
}

/// Streams an HTTP SSE response through `SseParser`, invoking `on_event` for each event.
pub(crate) async fn consume_sse_stream<F>(
    resp: Response,
    label: &str,
    mut on_event: F,
) -> Result<()>
where
    F: FnMut(SseEvent) -> Result<()>,
{
    let mut parser = SseParser::default();
    let mut stream = resp.bytes_stream();
    while let Some(item) = stream.next().await {
        let chunk = item.with_context(|| format!("Error reading {label} stream"))?;
        for ev in parser.push(&chunk) {
            on_event(ev)?;
        }
    }
    for ev in parser.finish() {
        on_event(ev)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_parser_handles_split_chunks_and_events() {
        let mut parser = SseParser::default();
        let ev1 = parser.push(b"event: content_block_delta\ndata: {\"a\":");
        assert!(ev1.is_empty());

        let ev2 = parser.push(b"1}\n\ndata: second\r\n\r\n");
        assert_eq!(ev2.len(), 2);
        assert_eq!(ev2[0].event.as_deref(), Some("content_block_delta"));
        assert_eq!(ev2[0].data, "{\"a\":1}");
        assert_eq!(ev2[1].event, None);
        assert_eq!(ev2[1].data, "second");
    }
}

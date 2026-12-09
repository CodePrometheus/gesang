//! Server-Sent Events (SSE) client stream with `Last-Event-ID` cursor tracking.

use std::collections::VecDeque;

use gesang_api::AgentEvent;
use reqwest::{Method, Response, header};

use crate::{
    Client, ClientError,
    transport::{check_response, checked_id},
};

/// Live SSE event stream for an agent, tracking the latest received `Last-Event-ID`.
pub struct EventStream {
    response: Response,
    parser: SseLineParser,
    last_event_id: Option<u64>,
}

struct SseLineParser {
    buffer: Vec<u8>,
    pending: VecDeque<AgentEvent>,
    current_id: Option<String>,
    current_data: Vec<String>,
}

impl std::fmt::Debug for EventStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventStream")
            .field("last_event_id", &self.last_event_id)
            .finish_non_exhaustive()
    }
}

impl EventStream {
    /// Returns the most recent SSE event sequence ID received on this stream.
    #[must_use]
    pub fn last_event_id(&self) -> Option<u64> {
        self.last_event_id
    }

    /// Reads the next [`AgentEvent`] from the SSE stream, or `None` when the stream closes.
    pub async fn next(&mut self) -> Result<Option<AgentEvent>, ClientError> {
        loop {
            if let Some(event) = self.parser.pop_event() {
                self.last_event_id = Some(event.id);
                return Ok(Some(event));
            }
            let Some(chunk) = self
                .response
                .chunk()
                .await
                .map_err(|_| ClientError::ConnectionUnavailable)?
            else {
                self.parser.finish()?;
                if let Some(event) = self.parser.pop_event() {
                    self.last_event_id = Some(event.id);
                    return Ok(Some(event));
                }
                return Ok(None);
            };
            self.parser.push_chunk(&chunk)?;
        }
    }
}

impl SseLineParser {
    fn new() -> Self {
        Self {
            buffer: Vec::new(),
            pending: VecDeque::new(),
            current_id: None,
            current_data: Vec::new(),
        }
    }

    fn pop_event(&mut self) -> Option<AgentEvent> {
        self.pending.pop_front()
    }

    fn push_chunk(&mut self, chunk: &[u8]) -> Result<(), ClientError> {
        self.buffer.extend_from_slice(chunk);
        self.drain_lines()
    }

    fn finish(&mut self) -> Result<(), ClientError> {
        self.flush_line_buffer()
    }

    fn drain_lines(&mut self) -> Result<(), ClientError> {
        while let Some(pos) = self.buffer.iter().position(|&byte| byte == b'\n') {
            let mut raw_line = self.buffer.drain(..=pos).collect::<Vec<u8>>();
            raw_line.pop();
            if raw_line.last() == Some(&b'\r') {
                raw_line.pop();
            }
            let line = std::str::from_utf8(&raw_line).map_err(|_| ClientError::InvalidResponse)?;
            self.process_line(line)?;
        }
        Ok(())
    }

    fn flush_line_buffer(&mut self) -> Result<(), ClientError> {
        if !self.buffer.is_empty() {
            let mut raw_line = std::mem::take(&mut self.buffer);
            if raw_line.last() == Some(&b'\r') {
                raw_line.pop();
            }
            let line = std::str::from_utf8(&raw_line).map_err(|_| ClientError::InvalidResponse)?;
            self.process_line(line)?;
        }
        if !self.current_data.is_empty() {
            self.dispatch_event()?;
        }
        Ok(())
    }

    fn process_line(&mut self, line: &str) -> Result<(), ClientError> {
        if line.is_empty() {
            return self.dispatch_event();
        }
        if line.starts_with(':') {
            return Ok(());
        }
        let (field, value) = match line.split_once(':') {
            Some((field, rest)) => (field, rest.strip_prefix(' ').unwrap_or(rest)),
            None => (line, ""),
        };
        match field {
            "id" if !value.contains('\0') => {
                self.current_id = Some(value.to_owned());
            }
            "data" => {
                self.current_data.push(value.to_owned());
            }
            _ => {}
        }
        Ok(())
    }

    fn dispatch_event(&mut self) -> Result<(), ClientError> {
        let id_hint = self.current_id.take();
        if self.current_data.is_empty() {
            return Ok(());
        }
        let payload = self.current_data.join("\n");
        self.current_data.clear();
        let mut event: AgentEvent =
            serde_json::from_str(&payload).map_err(|_| ClientError::InvalidResponse)?;
        if let Some(id_str) = id_hint
            && let Ok(parsed) = id_str.trim().parse::<u64>()
        {
            event.id = parsed;
        }
        self.pending.push_back(event);
        Ok(())
    }
}

impl Client {
    /// Opens an SSE event stream for `agent_id`, optionally resuming from `last_event_id`.
    pub async fn events(
        &self,
        agent_id: &str,
        last_event_id: Option<u64>,
        goal_id: Option<&str>,
        conversation_id: Option<u64>,
    ) -> Result<EventStream, ClientError> {
        checked_id(agent_id, "agentId")?;
        let mut url = self.url(&["v1", "agents", agent_id, "events"])?;
        if goal_id.is_some() || conversation_id.is_some() {
            let mut pairs = url.query_pairs_mut();
            if let Some(goal_id) = goal_id {
                pairs.append_pair("goalId", goal_id);
            }
            if let Some(conversation_id) = conversation_id {
                pairs.append_pair("conversationId", &conversation_id.to_string());
            }
        }
        let mut request = self
            .request(Method::GET, url)
            .header(header::ACCEPT, "text/event-stream");
        if let Some(cursor) = last_event_id {
            request = request.header("Last-Event-ID", cursor.to_string());
        }
        let response = request
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let response = check_response(response).await?;
        Ok(EventStream {
            response,
            parser: SseLineParser::new(),
            last_event_id,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parser_handles_split_multibyte_utf8_and_crlf_chunks() {
        let mut parser = SseLineParser::new();
        let frame = b"id: 7\r\nevent: update\r\ndata: {\"id\":7,\"kind\":\"update\",\"changedPaths\":{\"note\":\"\xE4\xB8\xAD\xE6\x96\x87\xF0\x9F\x9A\x80\"}}\r\n\r\n";
        // Split right inside a 3-byte UTF-8 sequence.
        let split_at = frame
            .windows(2)
            .position(|pair| pair == [0xE4, 0xB8])
            .unwrap()
            + 1;
        parser.push_chunk(&frame[..split_at]).unwrap();
        assert!(parser.pop_event().is_none());
        parser.push_chunk(&frame[split_at..]).unwrap();
        let event = parser.pop_event().unwrap();
        assert_eq!(event.id, 7);
        assert_eq!(
            event.changed_paths.unwrap()["note"],
            serde_json::json!("\u{4e2d}\u{6587}\u{1f680}")
        );
    }
}

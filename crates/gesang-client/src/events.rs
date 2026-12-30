//! Server-Sent Events (SSE) client stream supporting `<bootId>:<seq>` cursors and `reset`.

use std::collections::VecDeque;

use gesang_api::{AgentEvent, AgentEventKind};
use reqwest::{Method, Response, header};
use serde_json::Value;

use crate::{
    Client, ClientError,
    transport::{check_response, checked_id},
};

/// Live SSE event stream for an agent, tracking the latest received `Last-Event-ID`.
pub struct EventStream {
    response: Response,
    parser: SseLineParser,
    last_event_id: Option<String>,
}

struct SseLineParser {
    buffer: Vec<u8>,
    pending: VecDeque<AgentEvent>,
    current_id: Option<String>,
    current_event: Option<String>,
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
    /// Returns the most recent opaque SSE event cursor (`<bootId>:<seq>` or numeric string).
    #[must_use]
    pub fn last_event_id(&self) -> Option<&str> {
        self.last_event_id.as_deref()
    }

    /// Reads the next [`AgentEvent`] from the SSE stream, or `None` when the stream closes.
    pub async fn next(&mut self) -> Result<Option<AgentEvent>, ClientError> {
        loop {
            if let Some(event) = self.parser.pop_event() {
                if event.kind == AgentEventKind::Reset {
                    self.last_event_id = None;
                } else if let Some(cursor) = event.event_id.clone() {
                    self.last_event_id = Some(cursor);
                } else if event.id > 0 {
                    self.last_event_id = Some(event.id.to_string());
                }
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
                    if event.kind == AgentEventKind::Reset {
                        self.last_event_id = None;
                    } else if let Some(cursor) = event.event_id.clone() {
                        self.last_event_id = Some(cursor);
                    } else if event.id > 0 {
                        self.last_event_id = Some(event.id.to_string());
                    }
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
            current_event: None,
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
            "event" => {
                self.current_event = Some(value.to_owned());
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
        let event_hint = self.current_event.take();
        if self.current_data.is_empty() {
            return Ok(());
        }
        let payload = self.current_data.join("\n");
        self.current_data.clear();

        let event = match event_hint.as_deref() {
            Some("goal.updated") => {
                let data: Value =
                    serde_json::from_str(&payload).map_err(|_| ClientError::InvalidResponse)?;
                AgentEvent {
                    id: 0,
                    event_id: id_hint,
                    kind: AgentEventKind::GoalUpdated,
                    goal_id: data
                        .get("goalId")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    conversation_id: data.get("conversationId").and_then(Value::as_u64),
                    revision: None,
                    state: None,
                    changed_paths: None,
                    retired_members: Vec::new(),
                    data: Some(data),
                }
            }
            Some("conversation.live") => {
                let data: Value =
                    serde_json::from_str(&payload).map_err(|_| ClientError::InvalidResponse)?;
                AgentEvent {
                    id: 0,
                    event_id: id_hint,
                    kind: AgentEventKind::ConversationLive,
                    goal_id: None,
                    conversation_id: data.get("conversationId").and_then(Value::as_u64),
                    revision: None,
                    state: None,
                    changed_paths: None,
                    retired_members: Vec::new(),
                    data: Some(data),
                }
            }
            Some("conversation.entry") => {
                let data: Value =
                    serde_json::from_str(&payload).map_err(|_| ClientError::InvalidResponse)?;
                AgentEvent {
                    id: 0,
                    event_id: id_hint,
                    kind: AgentEventKind::ConversationEntry,
                    goal_id: None,
                    conversation_id: data.get("conversationId").and_then(Value::as_u64),
                    revision: None,
                    state: None,
                    changed_paths: None,
                    retired_members: Vec::new(),
                    data: Some(data),
                }
            }
            Some("rsi.updated") => {
                let data: Value =
                    serde_json::from_str(&payload).map_err(|_| ClientError::InvalidResponse)?;
                AgentEvent {
                    id: 0,
                    event_id: id_hint,
                    kind: AgentEventKind::RsiUpdated,
                    goal_id: None,
                    conversation_id: None,
                    revision: None,
                    state: None,
                    changed_paths: None,
                    retired_members: Vec::new(),
                    data: Some(data),
                }
            }
            Some("reset") => {
                let data: Value =
                    serde_json::from_str(&payload).map_err(|_| ClientError::InvalidResponse)?;
                AgentEvent {
                    id: 0,
                    event_id: None,
                    kind: AgentEventKind::Reset,
                    goal_id: None,
                    conversation_id: None,
                    revision: None,
                    state: None,
                    changed_paths: None,
                    retired_members: Vec::new(),
                    data: Some(data),
                }
            }
            _ => {
                let mut event: AgentEvent =
                    serde_json::from_str(&payload).map_err(|_| ClientError::InvalidResponse)?;
                if let Some(id_str) = id_hint {
                    if let Ok(parsed) = id_str.trim().parse::<u64>() {
                        event.id = parsed;
                    } else {
                        event.event_id = Some(id_str);
                    }
                }
                event
            }
        };
        self.pending.push_back(event);
        Ok(())
    }
}

impl Client {
    /// Opens an SSE event stream for `agent_id`, optionally resuming from `last_event_id`.
    pub async fn events(
        &self,
        agent_id: &str,
        last_event_id: Option<&str>,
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
            request = request.header("Last-Event-ID", cursor);
        }
        let response = request
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let response = check_response(response).await?;
        Ok(EventStream {
            response,
            parser: SseLineParser::new(),
            last_event_id: last_event_id.map(ToOwned::to_owned),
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

    #[test]
    fn parser_handles_engine_thin_bridge_events_and_reset() {
        let mut parser = SseLineParser::new();
        parser
            .push_chunk(
                b": keepalive\n\n\
id: boot-a:3\n\
event: rsi.updated\n\
data: {\"version\":2}\n\n\
event: reset\n\
data: {\"reason\":\"cursor_expired\",\"bootId\":\"boot-b\"}\n\n",
            )
            .unwrap();
        let first = parser.pop_event().unwrap();
        assert_eq!(first.kind, AgentEventKind::RsiUpdated);
        assert_eq!(first.event_id.as_deref(), Some("boot-a:3"));
        let second = parser.pop_event().unwrap();
        assert_eq!(second.kind, AgentEventKind::Reset);
        assert_eq!(second.event_id, None);
    }
}

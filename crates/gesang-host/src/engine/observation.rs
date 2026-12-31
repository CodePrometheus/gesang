//! Live SSE event stream reader for `/engine/v1/events`.

use std::collections::VecDeque;

use gesang_api::{
    EngineConversationEntry, EngineConversationLive, EngineResetEvent, EngineRsiUpdated,
    EngineSseEvent, EngineSseFrame, GoalSnapshot,
};
use gesang_core::{Error, Result, Runtime, Store};
use reqwest::Response;
use tokio::sync::watch;

/// Active SSE stream from an engine instance's `/engine/v1/events` endpoint.
pub struct EngineEventStream {
    store: Store,
    runtime: Runtime,
    active: watch::Receiver<bool>,
    response: Response,
    parser: EngineSseParser,
}

impl std::fmt::Debug for EngineEventStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineEventStream")
            .field("runtime_id", &self.runtime.id)
            .finish_non_exhaustive()
    }
}

impl EngineEventStream {
    pub(super) fn new(
        store: Store,
        runtime: Runtime,
        active: watch::Receiver<bool>,
        response: Response,
    ) -> Self {
        Self {
            store,
            runtime,
            active,
            response,
            parser: EngineSseParser::new(),
        }
    }

    /// Reads the next typed SSE frame, ignoring keepalive comments and failing on stale writers.
    pub async fn next(&mut self) -> Result<Option<EngineSseFrame>> {
        loop {
            if let Some(frame) = self.parser.pop() {
                return Ok(Some(frame));
            }
            if !*self.active.borrow() {
                return Err(Error::StaleGeneration);
            }
            let chunk = tokio::select! {
                biased;
                _ = self.active.changed() => return Err(Error::StaleGeneration),
                chunk = self.response.chunk() => {
                    chunk.map_err(|_| Error::Uncertain("engine event stream interrupted".into()))?
                }
            };
            match chunk {
                Some(bytes) => {
                    self.parser.push_chunk(&bytes)?;
                }
                None => {
                    self.parser.finish()?;
                    return Ok(self.parser.pop());
                }
            }
            if self.parser.has_pending() {
                self.store.verify_execution(&self.runtime).await?;
            }
        }
    }
}

/// Incremental SSE parser for `/engine/v1/events` handling keepalives, `<bootId>:<seq>`, and `reset`.
pub(crate) struct EngineSseParser {
    buffer: Vec<u8>,
    pending: VecDeque<EngineSseFrame>,
    current_id: Option<String>,
    current_event: Option<String>,
    current_data: Vec<String>,
}

impl EngineSseParser {
    pub(crate) fn new() -> Self {
        Self {
            buffer: Vec::new(),
            pending: VecDeque::new(),
            current_id: None,
            current_event: None,
            current_data: Vec::new(),
        }
    }

    fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn pop(&mut self) -> Option<EngineSseFrame> {
        self.pending.pop_front()
    }

    pub(crate) fn push_chunk(&mut self, chunk: &[u8]) -> Result<()> {
        self.buffer.extend_from_slice(chunk);
        while let Some(pos) = self.buffer.iter().position(|&b| b == b'\n') {
            let mut raw = self.buffer.drain(..=pos).collect::<Vec<u8>>();
            raw.pop();
            if raw.last() == Some(&b'\r') {
                raw.pop();
            }
            let line = std::str::from_utf8(&raw)
                .map_err(|_| Error::Uncertain("engine SSE frame was not valid UTF-8".into()))?;
            self.process_line(line)?;
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self) -> Result<()> {
        if !self.buffer.is_empty() {
            let mut raw = std::mem::take(&mut self.buffer);
            if raw.last() == Some(&b'\r') {
                raw.pop();
            }
            let line = std::str::from_utf8(&raw)
                .map_err(|_| Error::Uncertain("engine SSE frame was not valid UTF-8".into()))?;
            self.process_line(line)?;
        }
        if !self.current_data.is_empty() {
            self.dispatch()?;
        }
        Ok(())
    }

    fn process_line(&mut self, line: &str) -> Result<()> {
        if line.is_empty() {
            return self.dispatch();
        }
        if line.starts_with(':') {
            return Ok(());
        }
        let (field, value) = match line.split_once(':') {
            Some((field, rest)) => (field, rest.strip_prefix(' ').unwrap_or(rest)),
            None => (line, ""),
        };
        match field {
            "id" if !value.contains('\0') => self.current_id = Some(value.to_owned()),
            "event" => self.current_event = Some(value.to_owned()),
            "data" => self.current_data.push(value.to_owned()),
            _ => {}
        }
        Ok(())
    }

    fn dispatch(&mut self) -> Result<()> {
        let id = self.current_id.take();
        let event_name = self.current_event.take();
        if self.current_data.is_empty() {
            return Ok(());
        }
        let payload = self.current_data.join("\n");
        self.current_data.clear();

        let event = match event_name.as_deref() {
            Some("goal.updated") => {
                let snapshot: GoalSnapshot = serde_json::from_str(&payload)
                    .map_err(|_| Error::Uncertain("invalid goal.updated SSE payload".into()))?;
                EngineSseEvent::GoalUpdated(Box::new(snapshot))
            }
            Some("conversation.live") => {
                let live: EngineConversationLive =
                    serde_json::from_str(&payload).map_err(|_| {
                        Error::Uncertain("invalid conversation.live SSE payload".into())
                    })?;
                EngineSseEvent::ConversationLive(live)
            }
            Some("conversation.entry") => {
                let entry: EngineConversationEntry =
                    serde_json::from_str(&payload).map_err(|_| {
                        Error::Uncertain("invalid conversation.entry SSE payload".into())
                    })?;
                EngineSseEvent::ConversationEntry(entry)
            }
            Some("rsi.updated") => {
                let updated: EngineRsiUpdated = serde_json::from_str(&payload)
                    .map_err(|_| Error::Uncertain("invalid rsi.updated SSE payload".into()))?;
                EngineSseEvent::RsiUpdated(updated)
            }
            Some("reset") => {
                let reset: EngineResetEvent = serde_json::from_str(&payload)
                    .map_err(|_| Error::Uncertain("invalid reset SSE payload".into()))?;
                EngineSseEvent::Reset(reset)
            }
            _ => return Ok(()),
        };
        let frame_id = match event {
            EngineSseEvent::Reset(_) => None,
            _ => id,
        };
        self.pending.push_back(EngineSseFrame {
            id: frame_id,
            event,
        });
        Ok(())
    }
}

pub(super) fn encode_path_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(char::from(byte));
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(&mut encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

pub(super) fn build_default_http_client(
    operation_timeout: std::time::Duration,
) -> Result<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(operation_timeout)
        .build()
        .map_err(|_| Error::Uncertain("failed to initialize engine HTTP client".into()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parser_handles_keepalive_monotonic_ids_and_reset_without_id() {
        let mut parser = EngineSseParser::new();
        parser
            .push_chunk(
                b": keepalive\n\n\
id: boot-1:1\n\
event: rsi.updated\n\
data: {\"version\":7,\"future\":true}\n\n\
event: reset\n\
data: {\"reason\":\"cursor_expired\",\"bootId\":\"boot-2\"}\n\n",
            )
            .unwrap();
        let first = parser.pop().unwrap();
        assert_eq!(first.id.as_deref(), Some("boot-1:1"));
        assert_eq!(
            first.event,
            EngineSseEvent::RsiUpdated(EngineRsiUpdated { version: 7 })
        );
        let second = parser.pop().unwrap();
        assert_eq!(second.id, None);
        assert_eq!(
            second.event,
            EngineSseEvent::Reset(EngineResetEvent {
                reason: "cursor_expired".into(),
                boot_id: "boot-2".into(),
            })
        );
        assert!(parser.pop().is_none());
    }
}

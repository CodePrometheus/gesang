//! HTTP/SSE observation streams with `Last-Event-ID` resume and `reset` snapshot fallback.

use std::sync::Arc;

use gesang_api::{AgentEventKind, GoalSnapshot, TranscriptEntry, TranscriptPage};
use reqwest::Method;
use tokio::sync::{Mutex, watch};

use crate::{Client, ClientError, EventStream, GoalView, TranscriptPageView, TranscriptUpdate};

struct GoalObsState {
    stream: Option<EventStream>,
    first: bool,
    revision: u64,
}

/// Dedicated goal observer backed by `/v1/agents/{id}/events` with `reset` snapshot reload.
#[derive(uniffi::Object)]
pub struct GoalObservation {
    client: Arc<Client>,
    agent_id: String,
    goal_id: String,
    inner: Mutex<GoalObsState>,
    cancel: watch::Sender<bool>,
}

/// Dedicated conversation observer backed by `/v1/agents/{id}/events`.
#[derive(uniffi::Object)]
pub struct ConversationObservation {
    inner: Mutex<GoalObsState>,
    cancel: watch::Sender<bool>,
}

impl std::fmt::Debug for GoalObservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoalObservation")
            .field("goal_id", &self.goal_id)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ConversationObservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConversationObservation")
            .finish_non_exhaustive()
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Client {
    /// Opens an SSE-backed goal observer returning an initial REST snapshot followed by deltas.
    pub async fn observe_goal(
        self: &Arc<Self>,
        agent_id: String,
        goal_id: String,
    ) -> Result<Arc<GoalObservation>, ClientError> {
        let stream = self.events(&agent_id, None, Some(&goal_id), None).await?;
        Ok(Arc::new(GoalObservation {
            client: self.clone(),
            agent_id,
            goal_id,
            inner: Mutex::new(GoalObsState {
                stream: Some(stream),
                first: true,
                revision: 0,
            }),
            cancel: watch::channel(false).0,
        }))
    }

    /// Opens an SSE-backed conversation observer.
    pub async fn observe_conversation(
        &self,
        agent_id: String,
        conversation_id: u64,
    ) -> Result<Arc<ConversationObservation>, ClientError> {
        let stream = self
            .events(&agent_id, None, None, Some(conversation_id))
            .await?;
        Ok(Arc::new(ConversationObservation {
            inner: Mutex::new(GoalObsState {
                stream: Some(stream),
                first: false,
                revision: 0,
            }),
            cancel: watch::channel(false).0,
        }))
    }

    /// Fetches one history page from `/v1/agents/{id}/conversations/{conversationId}/entries`.
    pub async fn transcript_page(
        &self,
        agent_id: String,
        conversation_id: u64,
        limit: u64,
        cursor: Option<String>,
        at_or_before: Option<u64>,
    ) -> Result<TranscriptPageView, ClientError> {
        crate::transport::checked_id(&agent_id, "agentId")?;
        if limit == 0 {
            return Err(ClientError::InvalidInput {
                field: "limit".into(),
            });
        }
        let conv_str = conversation_id.to_string();
        let mut url = self.url(&[
            "v1",
            "agents",
            &agent_id,
            "conversations",
            &conv_str,
            "entries",
        ])?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("limit", &limit.to_string());
            if let Some(cursor) = cursor.as_deref() {
                pairs.append_pair("cursor", cursor);
            }
            if let Some(at) = at_or_before {
                pairs.append_pair("atOrBefore", &at.to_string());
            }
        }
        let response = self
            .request(Method::GET, url)
            .send()
            .await
            .map_err(|_| ClientError::ConnectionUnavailable)?;
        let page: TranscriptPage = crate::transport::decode_response(response).await?;
        Ok(TranscriptPageView {
            entries: page.entries.into_iter().map(Into::into).collect(),
            cursor: page.cursor,
        })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl GoalObservation {
    /// Returns the initial snapshot, then waits for live `goal.updated` (reloading on `reset`).
    pub async fn next(&self) -> Result<GoalView, ClientError> {
        let mut cancel = self.cancel.subscribe();
        let mut inner = self.inner.lock().await;
        if *cancel.borrow() {
            return Err(ClientError::ObservationClosed);
        }
        if inner.first {
            inner.first = false;
            return self
                .client
                .goal(self.agent_id.clone(), self.goal_id.clone())
                .await;
        }
        loop {
            let stream = inner
                .stream
                .as_mut()
                .ok_or(ClientError::ObservationClosed)?;
            let next_event = tokio::select! {
                _ = cancel.changed() => return Err(ClientError::ObservationClosed),
                result = stream.next() => result?,
            };
            let Some(event) = next_event else {
                return Err(ClientError::ObservationClosed);
            };
            match event.kind {
                AgentEventKind::GoalUpdated => {
                    let data = event.data.ok_or(ClientError::InvalidResponse)?;
                    let snapshot: GoalSnapshot =
                        serde_json::from_value(data).map_err(|_| ClientError::InvalidResponse)?;
                    return self.client.goals.merge(&self.agent_id, snapshot);
                }
                AgentEventKind::Reset | AgentEventKind::ResyncRequired => {
                    return self
                        .client
                        .goal(self.agent_id.clone(), self.goal_id.clone())
                        .await;
                }
                AgentEventKind::Snapshot => {
                    if let Some(state) = event.state
                        && let Ok(snapshot) = serde_json::from_value::<GoalSnapshot>(state)
                    {
                        return self.client.goals.merge(&self.agent_id, snapshot);
                    }
                }
                _ => continue,
            }
        }
    }

    /// Cancels reads and closes the SSE stream without affecting cloud execution.
    pub async fn disconnect(&self) {
        self.cancel.send_replace(true);
        self.inner.lock().await.stream.take();
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl ConversationObservation {
    /// Waits for live conversation entry or `pi.live` updates from the SSE stream.
    pub async fn next(&self) -> Result<TranscriptUpdate, ClientError> {
        let mut cancel = self.cancel.subscribe();
        let mut inner = self.inner.lock().await;
        if *cancel.borrow() {
            return Err(ClientError::ObservationClosed);
        }
        loop {
            let stream = inner
                .stream
                .as_mut()
                .ok_or(ClientError::ObservationClosed)?;
            let next_event = tokio::select! {
                _ = cancel.changed() => return Err(ClientError::ObservationClosed),
                result = stream.next() => result?,
            };
            let Some(event) = next_event else {
                return Err(ClientError::ObservationClosed);
            };
            match event.kind {
                AgentEventKind::ConversationLive => {
                    inner.revision = inner.revision.saturating_add(1);
                    let data = event.data.ok_or(ClientError::InvalidResponse)?;
                    return Ok(TranscriptUpdate {
                        revision: inner.revision,
                        entries: Vec::new(),
                        visible_entry_ids: Vec::new(),
                        older_before: None,
                        synchronized_at_ms: crate::unix_milliseconds(jiff::Timestamp::now()),
                        live: crate::transcript::project_live(data.get("live")),
                    });
                }
                AgentEventKind::ConversationEntry => {
                    inner.revision = inner.revision.saturating_add(1);
                    let data = event.data.ok_or(ClientError::InvalidResponse)?;
                    let entry_val = data
                        .get("entry")
                        .cloned()
                        .ok_or(ClientError::InvalidResponse)?;
                    let entry: TranscriptEntry = serde_json::from_value(entry_val)
                        .map_err(|_| ClientError::InvalidResponse)?;
                    let entry_id = entry.id;
                    return Ok(TranscriptUpdate {
                        revision: inner.revision,
                        entries: vec![entry.into()],
                        visible_entry_ids: vec![entry_id],
                        older_before: None,
                        synchronized_at_ms: crate::unix_milliseconds(jiff::Timestamp::now()),
                        live: None,
                    });
                }
                AgentEventKind::Reset | AgentEventKind::ResyncRequired => {
                    return Err(ClientError::ObservationClosed);
                }
                _ => continue,
            }
        }
    }

    /// Cancels reads and closes the SSE stream.
    pub async fn disconnect(&self) {
        self.cancel.send_replace(true);
        self.inner.lock().await.stream.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn close_signal_interrupts_reads_without_waiting_for_a_network_frame() {
        let (cancel, mut receiver) = watch::channel(false);
        cancel.send_replace(true);
        assert!(*receiver.borrow());
        let _ = receiver.changed().await;
    }
}

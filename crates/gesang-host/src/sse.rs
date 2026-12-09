//! Server-Sent Events (SSE) hub with bounded `Last-Event-ID` replay and live engine bridging.

use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    num::NonZeroUsize,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};

use axum::response::{
    IntoResponse, Response,
    sse::{Event, KeepAlive, Sse},
};
use futures_core::Stream;
use gesang_api::{AgentEvent, AgentEventKind};
use gesang_core::Runtime;
use serde_json::Value;
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

use crate::{EngineAdapter, EngineObservation, routes::ApiFailure};

/// Stream of SSE frames backed by an MPSC channel.
pub(crate) struct SseReceiverStream {
    rx: mpsc::Receiver<Result<Event, Infallible>>,
}

impl Stream for SseReceiverStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

#[derive(Debug)]
struct AgentBuffer {
    next_id: u64,
    oldest_retained_id: u64,
    events: VecDeque<AgentEvent>,
    sender: broadcast::Sender<AgentEvent>,
}

impl AgentBuffer {
    fn new(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity.max(16));
        Self {
            next_id: 1,
            oldest_retained_id: 1,
            events: VecDeque::with_capacity(capacity),
            sender,
        }
    }

    fn push(&mut self, capacity: usize, mut event: AgentEvent) -> AgentEvent {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        event.id = id;
        if self.events.len() == capacity {
            self.events.pop_front();
            self.oldest_retained_id = self.events.front().map_or(self.next_id, |front| front.id);
        }
        self.events.push_back(event.clone());
        let _ = self.sender.send(event.clone());
        event
    }

    fn replay_since(
        &self,
        cursor: u64,
        goal_id: Option<&str>,
        conversation_id: Option<u64>,
    ) -> ReplayResult {
        let latest_id = self.next_id.saturating_sub(1);
        if cursor > latest_id {
            return ReplayResult::ResyncRequired;
        }
        if !self.events.is_empty() && cursor.saturating_add(1) < self.oldest_retained_id {
            return ReplayResult::ResyncRequired;
        }
        if self.events.is_empty() && cursor < latest_id {
            return ReplayResult::ResyncRequired;
        }
        let events = self
            .events
            .iter()
            .filter(|event| event.id > cursor && matches_filter(event, goal_id, conversation_id))
            .cloned()
            .collect();
        ReplayResult::Events(events)
    }
}

enum ReplayResult {
    Events(Vec<AgentEvent>),
    ResyncRequired,
}

fn matches_filter(event: &AgentEvent, goal_id: Option<&str>, conversation_id: Option<u64>) -> bool {
    if let Some(target_goal) = goal_id
        && event.goal_id.as_deref() != Some(target_goal)
    {
        return false;
    }
    if let Some(target_conv) = conversation_id
        && event.conversation_id != Some(target_conv)
    {
        return false;
    }
    true
}

/// Manages per-agent SSE event sequence numbers, bounded replay buffers, and live broadcasts.
#[derive(Clone, Debug)]
pub struct SseHub {
    capacity: usize,
    heartbeat_interval: Duration,
    buffers: Arc<Mutex<HashMap<Uuid, AgentBuffer>>>,
}

impl SseHub {
    /// Creates a new SSE hub with explicit replay capacity and keep-alive interval.
    #[must_use]
    pub fn new(replay_capacity: NonZeroUsize, heartbeat_interval: Duration) -> Self {
        Self {
            capacity: replay_capacity.get(),
            heartbeat_interval,
            buffers: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Records and broadcasts an event for `agent_id`, assigning the next monotonic sequence ID.
    pub fn publish(&self, agent_id: Uuid, event: AgentEvent) -> AgentEvent {
        let mut buffers = self
            .buffers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let buffer = buffers
            .entry(agent_id)
            .or_insert_with(|| AgentBuffer::new(self.capacity));
        buffer.push(self.capacity, event)
    }

    fn subscribe_with_replay(
        &self,
        agent_id: Uuid,
        last_event_id: Option<u64>,
        goal_id: Option<&str>,
        conversation_id: Option<u64>,
    ) -> (Vec<AgentEvent>, broadcast::Receiver<AgentEvent>) {
        let mut buffers = self
            .buffers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let buffer = buffers
            .entry(agent_id)
            .or_insert_with(|| AgentBuffer::new(self.capacity));
        let rx = buffer.sender.subscribe();
        let initial = match last_event_id {
            Some(cursor) => match buffer.replay_since(cursor, goal_id, conversation_id) {
                ReplayResult::Events(events) => events,
                ReplayResult::ResyncRequired => {
                    vec![local_resync_event(
                        buffer.next_id.saturating_sub(1),
                        goal_id,
                        conversation_id,
                    )]
                }
            },
            None => Vec::new(),
        };
        (initial, rx)
    }

    /// Opens an SSE stream for `agent_id`, replaying missed events and bridging live observations.
    pub(crate) async fn stream(
        &self,
        engine: Arc<EngineAdapter>,
        runtime: Option<Runtime>,
        agent_id: Uuid,
        last_event_id: Option<u64>,
        goal_id: Option<String>,
        conversation_id: Option<u64>,
    ) -> Result<Response, ApiFailure> {
        let mut goal_obs = match (goal_id.as_deref(), runtime.as_ref()) {
            (Some(id), Some(rt)) => Some(engine.observe_goal(rt, id).await?),
            (Some(_), None) => return Err(ApiFailure::unavailable()),
            (None, _) => None,
        };
        let mut conv_obs = match (conversation_id, runtime.as_ref()) {
            (Some(id), Some(rt)) => Some(engine.observe_conversation(rt, id).await?),
            (Some(_), None) => return Err(ApiFailure::unavailable()),
            (None, _) => None,
        };

        let (replay, mut broadcast_rx) = self.subscribe_with_replay(
            agent_id,
            last_event_id,
            goal_id.as_deref(),
            conversation_id,
        );

        let initial_goal_state = if let Some(obs) = goal_obs.as_ref() {
            match obs.state().await {
                Ok(state) => Some(state.clone()),
                Err(error) => {
                    if let Some(obs) = goal_obs.take() {
                        let _ = obs.close().await;
                    }
                    if let Some(obs) = conv_obs.take() {
                        let _ = obs.close().await;
                    }
                    return Err(error.into());
                }
            }
        } else {
            None
        };

        let initial_conv_state = if let Some(obs) = conv_obs.as_ref() {
            match obs.state().await {
                Ok(state) => Some(state.clone()),
                Err(error) => {
                    if let Some(obs) = goal_obs.take() {
                        let _ = obs.close().await;
                    }
                    if let Some(obs) = conv_obs.take() {
                        let _ = obs.close().await;
                    }
                    return Err(error.into());
                }
            }
        } else {
            None
        };

        let (tx, rx) = mpsc::channel(64);
        let hub = self.clone();

        tokio::spawn(async move {
            let mut last_sent_id = 0_u64;

            for event in replay {
                last_sent_id = last_sent_id.max(event.id);
                if send_sse(&tx, &event).await.is_err() {
                    close_observations(goal_obs, conv_obs).await;
                    return;
                }
            }

            if let Some(state) = initial_goal_state {
                let event = hub.publish(
                    agent_id,
                    AgentEvent {
                        id: 0,
                        kind: AgentEventKind::Snapshot,
                        goal_id: goal_id.clone(),
                        conversation_id: None,
                        revision: None,
                        state: Some(state),
                        changed_paths: None,
                        retired_members: Vec::new(),
                    },
                );
                last_sent_id = last_sent_id.max(event.id);
                if send_sse(&tx, &event).await.is_err() {
                    close_observations(goal_obs, conv_obs).await;
                    return;
                }
            }

            if let Some(state) = initial_conv_state {
                let event = hub.publish(
                    agent_id,
                    AgentEvent {
                        id: 0,
                        kind: AgentEventKind::Snapshot,
                        goal_id: None,
                        conversation_id,
                        revision: None,
                        state: Some(state),
                        changed_paths: None,
                        retired_members: Vec::new(),
                    },
                );
                last_sent_id = last_sent_id.max(event.id);
                if send_sse(&tx, &event).await.is_err() {
                    close_observations(goal_obs, conv_obs).await;
                    return;
                }
            }

            loop {
                tokio::select! {
                    biased;
                    _ = tx.closed() => break,
                    update = next_observation(goal_obs.as_mut()), if goal_obs.is_some() => {
                        match update {
                            Ok(update) => {
                                let changed_paths = serde_json::to_value(&update.changed_paths).unwrap_or(Value::Null);
                                let event = hub.publish(
                                    agent_id,
                                    AgentEvent {
                                        id: 0,
                                        kind: AgentEventKind::Update,
                                        goal_id: goal_id.clone(),
                                        conversation_id: None,
                                        revision: Some(update.revision),
                                        state: None,
                                        changed_paths: Some(changed_paths),
                                        retired_members: update.retired_members,
                                    },
                                );
                                last_sent_id = last_sent_id.max(event.id);
                                if send_sse(&tx, &event).await.is_err() {
                                    break;
                                }
                            }
                            Err(_) => {
                                let resync =
                                    local_resync_event(last_sent_id, goal_id.as_deref(), None);
                                let _ = send_sse(&tx, &resync).await;
                                break;
                            }
                        }
                    }
                    update = next_observation(conv_obs.as_mut()), if conv_obs.is_some() => {
                        match update {
                            Ok(update) => {
                                let changed_paths = serde_json::to_value(&update.changed_paths).unwrap_or(Value::Null);
                                let event = hub.publish(
                                    agent_id,
                                    AgentEvent {
                                        id: 0,
                                        kind: AgentEventKind::Update,
                                        goal_id: None,
                                        conversation_id,
                                        revision: Some(update.revision),
                                        state: None,
                                        changed_paths: Some(changed_paths),
                                        retired_members: update.retired_members,
                                    },
                                );
                                last_sent_id = last_sent_id.max(event.id);
                                if send_sse(&tx, &event).await.is_err() {
                                    break;
                                }
                            }
                            Err(_) => {
                                let resync = local_resync_event(last_sent_id, None, conversation_id);
                                let _ = send_sse(&tx, &resync).await;
                                break;
                            }
                        }
                    }
                    msg = broadcast_rx.recv() => {
                        match msg {
                            Ok(event) => {
                                if event.id > last_sent_id
                                    && matches_filter(&event, goal_id.as_deref(), conversation_id)
                                {
                                    last_sent_id = event.id;
                                    if send_sse(&tx, &event).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                let resync = local_resync_event(
                                    last_sent_id,
                                    goal_id.as_deref(),
                                    conversation_id,
                                );
                                let _ = send_sse(&tx, &resync).await;
                                break;
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }

            close_observations(goal_obs, conv_obs).await;
        });

        Ok(Sse::new(SseReceiverStream { rx })
            .keep_alive(
                KeepAlive::new()
                    .interval(self.heartbeat_interval)
                    .text("keepalive"),
            )
            .into_response())
    }
}

fn local_resync_event(id: u64, goal_id: Option<&str>, conversation_id: Option<u64>) -> AgentEvent {
    AgentEvent {
        id,
        kind: AgentEventKind::ResyncRequired,
        goal_id: goal_id.map(ToOwned::to_owned),
        conversation_id,
        revision: None,
        state: None,
        changed_paths: None,
        retired_members: Vec::new(),
    }
}

async fn next_observation(
    observation: Option<&mut EngineObservation>,
) -> gesang_core::Result<chopin_protocol::StateUpdate> {
    match observation {
        Some(obs) => obs.next().await,
        None => std::future::pending().await,
    }
}

async fn close_observations(
    goal_obs: Option<EngineObservation>,
    conv_obs: Option<EngineObservation>,
) {
    if let Some(obs) = goal_obs {
        let _ = obs.close().await;
    }
    if let Some(obs) = conv_obs {
        let _ = obs.close().await;
    }
}

async fn send_sse(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    event: &AgentEvent,
) -> Result<(), ()> {
    let name = match event.kind {
        AgentEventKind::Snapshot => "snapshot",
        AgentEventKind::Update => "update",
        AgentEventKind::ResyncRequired => "resync_required",
    };
    let frame = Event::default()
        .id(event.id.to_string())
        .event(name)
        .json_data(event)
        .map_err(|_| ())?;
    tx.send(Ok(frame)).await.map_err(|_| ())
}

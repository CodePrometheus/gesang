//! Server-Sent Events (SSE) hub with bounded replay, `/engine/v1/events` forwarding, and graceful shutdown.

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
use gesang_api::{AgentEvent, AgentEventKind, EngineSseEvent, EngineSseFrame};
use gesang_core::{Owner, Runtime};
use tokio::sync::{broadcast, mpsc, watch};
use uuid::Uuid;

use crate::{EngineAdapter, EngineEventStream, PushDispatcher, routes::ApiFailure};

/// Stream of SSE frames backed by an MPSC channel.
pub(crate) struct SseReceiverStream {
    pub(crate) rx: mpsc::Receiver<Result<Event, Infallible>>,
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

/// Manages per-agent SSE replay buffers, live `/engine/v1/events` forwarding, and shutdown cancellation.
#[derive(Clone, Debug)]
pub struct SseHub {
    capacity: usize,
    heartbeat_interval: Duration,
    buffers: Arc<Mutex<HashMap<Uuid, AgentBuffer>>>,
    device_cancels: Arc<Mutex<HashMap<Uuid, Vec<watch::Sender<bool>>>>>,
    _default_shutdown_tx: Option<Arc<watch::Sender<bool>>>,
    shutdown_rx: watch::Receiver<bool>,
    push_dispatcher: Option<PushDispatcher>,
}

impl SseHub {
    /// Creates a new SSE hub with explicit replay capacity and keep-alive interval.
    #[must_use]
    pub fn new(replay_capacity: NonZeroUsize, heartbeat_interval: Duration) -> Self {
        let (tx, shutdown_rx) = watch::channel(false);
        Self {
            capacity: replay_capacity.get(),
            heartbeat_interval,
            buffers: Arc::new(Mutex::new(HashMap::new())),
            device_cancels: Arc::new(Mutex::new(HashMap::new())),
            _default_shutdown_tx: Some(Arc::new(tx)),
            shutdown_rx,
            push_dispatcher: None,
        }
    }

    /// Immediately terminates all active SSE streams belonging to `device_id`.
    pub fn disconnect_device(&self, device_id: Uuid) {
        let senders = self
            .device_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&device_id);
        if let Some(senders) = senders {
            for tx in senders {
                let _ = tx.send(true);
            }
        }
    }

    fn register_device_stream(&self, device_id: Option<Uuid>) -> watch::Receiver<bool> {
        let (tx, rx) = watch::channel(false);
        if let Some(device_id) = device_id {
            let mut guard = self
                .device_cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = guard.entry(device_id).or_default();
            entry.retain(|sender| !sender.is_closed());
            entry.push(tx);
        }
        rx
    }

    /// Attaches a shutdown signal so all active SSE streams terminate cleanly on `SIGTERM`/`SIGINT`.
    #[must_use]
    pub fn with_shutdown(mut self, shutdown_rx: watch::Receiver<bool>) -> Self {
        self._default_shutdown_tx = None;
        self.shutdown_rx = shutdown_rx;
        self
    }

    /// Attaches an asynchronous push dispatcher triggered on attention/terminal `goal.updated` frames.
    #[must_use]
    pub fn with_push_dispatcher(mut self, dispatcher: PushDispatcher) -> Self {
        self.push_dispatcher = Some(dispatcher);
        self
    }

    /// Records and broadcasts a platform event for `agent_id`, assigning the next sequence ID.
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

    /// Opens an SSE stream for `agent_id`, forwarding `/engine/v1/events` when a runtime is available.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn stream(
        &self,
        engine: Arc<EngineAdapter>,
        owner: Owner,
        device_id: Option<Uuid>,
        runtime: Option<Runtime>,
        agent_id: Uuid,
        last_event_id: Option<String>,
        goal_id: Option<String>,
        conversation_id: Option<u64>,
    ) -> Result<Response, ApiFailure> {
        let engine_stream = match runtime.as_ref() {
            Some(rt) => Some(
                engine
                    .observe_events(
                        rt,
                        last_event_id.as_deref(),
                        goal_id.as_deref(),
                        conversation_id,
                    )
                    .await?,
            ),
            None => None,
        };

        let numeric_cursor = last_event_id
            .as_deref()
            .and_then(|raw| raw.trim().parse::<u64>().ok());
        let (replay, mut broadcast_rx) = self.subscribe_with_replay(
            agent_id,
            if engine_stream.is_some() {
                None
            } else {
                numeric_cursor
            },
            goal_id.as_deref(),
            conversation_id,
        );

        let (tx, rx) = mpsc::channel(64);
        let mut shutdown_rx = self.shutdown_rx.clone();
        let mut device_cancel_rx = self.register_device_stream(device_id);
        let has_device_cancel = device_id.is_some();
        let push_dispatcher = self.push_dispatcher.clone();

        tokio::spawn(async move {
            let mut last_sent_id = 0_u64;
            let mut engine_stream = engine_stream;

            if !*shutdown_rx.borrow() && !*device_cancel_rx.borrow() {
                for event in replay {
                    last_sent_id = last_sent_id.max(event.id);
                    if send_agent_event(&tx, &event).await.is_err() {
                        return;
                    }
                }
            }

            loop {
                if *shutdown_rx.borrow() || *device_cancel_rx.borrow() {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = tx.closed() => break,
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    changed = device_cancel_rx.changed(), if has_device_cancel => {
                        if changed.is_err() || *device_cancel_rx.borrow() {
                            break;
                        }
                    }
                    frame = next_engine_frame(engine_stream.as_mut()), if engine_stream.is_some() => {
                        match frame {
                            Ok(Some(frame)) => {
                                if let EngineSseEvent::GoalUpdated(snapshot) = &frame.event
                                    && let Some(dispatcher) = &push_dispatcher
                                {
                                    dispatcher.dispatch_goal_update(&owner, agent_id, snapshot);
                                }
                                if send_engine_frame(&tx, &frame).await.is_err() {
                                    break;
                                }
                            }
                            Ok(None) => {
                                let resync = local_resync_event(last_sent_id, goal_id.as_deref(), conversation_id);
                                let _ = send_agent_event(&tx, &resync).await;
                                break;
                            }
                            Err(_) => {
                                let resync = local_resync_event(last_sent_id, goal_id.as_deref(), conversation_id);
                                let _ = send_agent_event(&tx, &resync).await;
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
                                    if send_agent_event(&tx, &event).await.is_err() {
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
                                let _ = send_agent_event(&tx, &resync).await;
                                break;
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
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
        event_id: None,
        kind: AgentEventKind::ResyncRequired,
        goal_id: goal_id.map(ToOwned::to_owned),
        conversation_id,
        revision: None,
        state: None,
        changed_paths: None,
        retired_members: Vec::new(),
        data: None,
    }
}

async fn next_engine_frame(
    stream: Option<&mut EngineEventStream>,
) -> gesang_core::Result<Option<EngineSseFrame>> {
    match stream {
        Some(stream) => stream.next().await,
        None => std::future::pending().await,
    }
}

async fn send_agent_event(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    event: &AgentEvent,
) -> Result<(), ()> {
    let mut frame = Event::default().event(event.kind.event_name());
    if event.kind != AgentEventKind::Reset {
        let id = event
            .event_id
            .clone()
            .unwrap_or_else(|| event.id.to_string());
        frame = frame.id(id);
    }
    let frame = frame.json_data(event).map_err(|_| ())?;
    tx.send(Ok(frame)).await.map_err(|_| ())
}

async fn send_engine_frame(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    frame: &EngineSseFrame,
) -> Result<(), ()> {
    let mut sse = Event::default().event(frame.event.event_name());
    let data = match &frame.event {
        EngineSseEvent::GoalUpdated(snapshot) => {
            serde_json::to_value(snapshot.as_ref()).map_err(|_| ())?
        }
        EngineSseEvent::ConversationLive(live) => serde_json::to_value(live).map_err(|_| ())?,
        EngineSseEvent::ConversationEntry(entry) => serde_json::to_value(entry).map_err(|_| ())?,
        EngineSseEvent::RsiUpdated(updated) => serde_json::to_value(updated).map_err(|_| ())?,
        EngineSseEvent::Reset(reset) => serde_json::to_value(reset).map_err(|_| ())?,
    };
    if !matches!(frame.event, EngineSseEvent::Reset(_))
        && let Some(id) = &frame.id
    {
        sse = sse.id(id.clone());
    }
    let sse = sse.json_data(data).map_err(|_| ())?;
    tx.send(Ok(sse)).await.map_err(|_| ())
}

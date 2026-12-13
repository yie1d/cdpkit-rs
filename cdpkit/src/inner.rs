use crate::error::CdpError;
use crate::listeners::{EventListeners, EventPatterns, ListenerId};
use crate::types::Method;
use crate::{EventStream, RawEvent, RawEventStream};
use futures::stream::Stream;
use futures::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch, Notify};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, error, info, trace, warn};

type ResponseSender = oneshot::Sender<Result<Value, CdpError>>;

struct QueuedCommand {
    id: u64,
    message: Message,
    deadline: tokio::time::Instant,
}

struct RegisteredEventStream {
    _registration: ListenerRegistration,
    receiver: mpsc::UnboundedReceiver<Arc<RawEvent>>,
}

impl Stream for RegisteredEventStream {
    type Item = Arc<RawEvent>;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.receiver.poll_recv(cx)
    }
}

struct ListenerRegistration {
    id: ListenerId,
    control_tx: mpsc::UnboundedSender<ObservationControl>,
}

impl Drop for ListenerRegistration {
    fn drop(&mut self) {
        let _ = self
            .control_tx
            .send(ObservationControl::Unsubscribe(self.id));
    }
}

struct SubscriptionAck {
    registration: ListenerRegistration,
    receiver: mpsc::UnboundedReceiver<Arc<RawEvent>>,
}

impl SubscriptionAck {
    fn new(
        receiver: mpsc::UnboundedReceiver<Arc<RawEvent>>,
        id: ListenerId,
        control_tx: mpsc::UnboundedSender<ObservationControl>,
    ) -> Self {
        Self {
            registration: ListenerRegistration { id, control_tx },
            receiver,
        }
    }
}

enum ObservationControl {
    Subscribe {
        patterns: EventPatterns,
        session_id: Option<Arc<str>>,
        control_tx: mpsc::UnboundedSender<ObservationControl>,
        reply: oneshot::Sender<SubscriptionAck>,
    },
    Unsubscribe(ListenerId),
}

fn handle_observation_control(listeners: &mut EventListeners, control: ObservationControl) {
    match control {
        ObservationControl::Subscribe {
            patterns,
            session_id,
            control_tx,
            reply,
        } => {
            let (receiver, id) = listeners.add(patterns, session_id);
            let ack = SubscriptionAck::new(receiver, id, control_tx);
            if let Err(ack) = reply.send(ack) {
                drop(ack);
            }
        }
        ObservationControl::Unsubscribe(id) => listeners.remove(id),
    }
}

#[derive(Default)]
struct PendingRequests {
    entries: HashMap<u64, ResponseSender>,
}

struct PendingRequestRegistration {
    id: u64,
    pending: Weak<Mutex<PendingRequests>>,
}

impl Drop for PendingRequestRegistration {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.upgrade() {
            lock_pending(&pending).entries.remove(&self.id);
        }
    }
}

fn lock_pending(pending: &Mutex<PendingRequests>) -> MutexGuard<'_, PendingRequests> {
    pending.lock().unwrap_or_else(|error| {
        warn!("PendingRequests Mutex was poisoned, recovering");
        error.into_inner()
    })
}

/// Channel capacity for outgoing WebSocket messages
const WS_SEND_CAPACITY: usize = 256;

/// Default timeout for CDP commands
const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

const CLOSE_WRITE_TIMEOUT: Duration = Duration::from_secs(1);

const CLOSE_ACK_TIMEOUT: Duration = Duration::from_secs(1);

pub(crate) struct CDPInner {
    tx: mpsc::Sender<QueuedCommand>,
    observation_tx: mpsc::UnboundedSender<ObservationControl>,
    shared: Arc<SharedConnectionState>,
    next_id: AtomicU64,
}

impl Drop for CDPInner {
    fn drop(&mut self) {
        self.shared.request_shutdown();
    }
}

struct SharedConnectionState {
    pending: Arc<Mutex<PendingRequests>>,
    shutdown_requested: AtomicBool,
    shutdown_notify: Notify,
    finalized: AtomicBool,
    close_complete: watch::Sender<bool>,
    _close_complete_rx: watch::Receiver<bool>,
    command_timeout: Mutex<Duration>,
    close_reason: std::sync::Mutex<Option<crate::CloseReason>>,
}

struct ConnectionTask {
    shared: Arc<SharedConnectionState>,
    listeners: EventListeners,
}

enum ConnectionInput {
    Incoming(Option<Result<Message, tokio_tungstenite::tungstenite::Error>>),
    Outgoing(Option<QueuedCommand>),
    Observation(Option<ObservationControl>),
}

enum IncomingMessage {
    Response {
        id: u64,
        result: Result<Value, CdpError>,
    },
    Event {
        method: String,
        params: Value,
        session_id: Option<String>,
    },
}

fn parse_incoming_message(value: Value) -> Result<IncomingMessage, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "CDP message must be a JSON object".to_string())?;
    let id = object.get("id");
    let method = object.get("method");

    if id.is_some() && method.is_some() {
        return Err("CDP message cannot contain both `id` and `method`".to_string());
    }

    let session_id = match object.get("sessionId") {
        Some(Value::String(session_id)) => Some(session_id.clone()),
        Some(_) => return Err("CDP `sessionId` must be a string".to_string()),
        None => None,
    };

    if let Some(id) = id {
        let id = id
            .as_u64()
            .ok_or_else(|| "CDP response `id` must be an unsigned integer".to_string())?;
        let result = object.get("result");
        let error = object.get("error");
        return match (result, error) {
            (Some(result), None) => Ok(IncomingMessage::Response {
                id,
                result: Ok(result.clone()),
            }),
            (None, Some(error)) => {
                let error = error
                    .as_object()
                    .ok_or_else(|| "CDP response `error` must be an object".to_string())?;
                let code = error
                    .get("code")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| "CDP response `error.code` must be an integer".to_string())?;
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "CDP response `error.message` must be a string".to_string())?
                    .to_string();
                Ok(IncomingMessage::Response {
                    id,
                    result: Err(CdpError::Protocol {
                        code,
                        message,
                        data: error.get("data").cloned(),
                    }),
                })
            }
            (Some(_), Some(_)) => {
                Err("CDP response must contain exactly one of `result` or `error`".to_string())
            }
            (None, None) => {
                Err("CDP response must contain exactly one of `result` or `error`".to_string())
            }
        };
    }

    if let Some(method) = method {
        if object.contains_key("result") || object.contains_key("error") {
            return Err("CDP event cannot contain response fields `result` or `error`".to_string());
        }
        let method = method
            .as_str()
            .ok_or_else(|| "CDP event `method` must be a string".to_string())?;
        return Ok(IncomingMessage::Event {
            method: method.to_string(),
            params: object.get("params").cloned().unwrap_or(Value::Null),
            session_id,
        });
    }

    Err("CDP message must contain either `id` or `method`".to_string())
}

impl CDPInner {
    pub async fn connect(url: &str, connect_timeout: Duration) -> Result<Arc<Self>, CdpError> {
        info!("Connecting to CDP");

        let handshake = async {
            #[cfg(feature = "wss")]
            if url
                .split_once("://")
                .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("wss"))
            {
                let roots = rustls::RootCertStore {
                    roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
                };
                let config = rustls::ClientConfig::builder_with_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .with_safe_default_protocol_versions()
                .map_err(|error| CdpError::UnsupportedConfiguration(error.to_string()))?
                .with_root_certificates(roots)
                .with_no_client_auth();
                let connector = tokio_tungstenite::Connector::Rustls(Arc::new(config));
                return tokio_tungstenite::connect_async_tls_with_config(
                    url,
                    None,
                    false,
                    Some(connector),
                )
                .await
                .map_err(CdpError::from);
            }
            connect_async(url).await.map_err(CdpError::from)
        };
        let (ws, _) = tokio::time::timeout(connect_timeout, handshake)
            .await
            .map_err(|_| CdpError::HandshakeTimeout)??;

        info!("Connected to CDP successfully");

        let (tx, rx) = mpsc::channel(WS_SEND_CAPACITY);
        let (observation_tx, observation_rx) = mpsc::unbounded_channel();

        let (close_complete, close_complete_rx) = watch::channel(false);

        let shared = Arc::new(SharedConnectionState {
            pending: Arc::new(Mutex::new(PendingRequests::default())),
            shutdown_requested: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            finalized: AtomicBool::new(false),
            close_complete,
            _close_complete_rx: close_complete_rx,
            command_timeout: Mutex::new(DEFAULT_COMMAND_TIMEOUT),
            close_reason: std::sync::Mutex::new(None),
        });
        let inner = Arc::new(Self {
            tx,
            observation_tx,
            shared: Arc::clone(&shared),
            next_id: AtomicU64::new(1),
        });

        let connection_task = ConnectionTask {
            shared,
            listeners: EventListeners::new(),
        };
        tokio::spawn(async move {
            connection_task.run(ws, rx, observation_rx).await;
        });

        Ok(inner)
    }

    pub fn close(&self) {
        self.shared.request_shutdown();
    }

    pub fn is_closed(&self) -> bool {
        self.shared.shutdown_requested.load(Ordering::Acquire)
    }

    pub fn set_command_timeout(&self, timeout: Duration) -> Result<(), CdpError> {
        if tokio::time::Instant::now().checked_add(timeout).is_none() {
            return Err(CdpError::UnsupportedConfiguration(
                "command timeout is too large to represent as a runtime deadline".to_string(),
            ));
        }
        *self
            .shared
            .command_timeout
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = timeout;
        Ok(())
    }

    pub fn close_reason(&self) -> Option<crate::CloseReason> {
        self.shared
            .close_reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub async fn closed(&self) {
        let mut close_complete = self.shared.close_complete.subscribe();
        if *close_complete.borrow() {
            return;
        }
        let _ = close_complete.changed().await;
    }

    fn command_timeout(&self) -> Duration {
        *self
            .shared
            .command_timeout
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub async fn send_command<C: Method>(
        &self,
        cmd: C,
        session_id: Option<&str>,
    ) -> Result<C::Response, CdpError> {
        let mut msg = serde_json::json!({
            "method": C::METHOD,
            "params": cmd,
        });

        if let Some(sid) = session_id {
            msg["sessionId"] = serde_json::json!(sid);
        }

        let response = self.send_message(msg, C::METHOD).await?;

        let response = if response.is_null() || response.as_object().is_some_and(|o| o.is_empty()) {
            Value::Null
        } else {
            response
        };
        serde_json::from_value(response).map_err(Into::into)
    }

    pub async fn send_raw(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, CdpError> {
        let mut msg = serde_json::json!({
            "method": method,
            "params": params,
        });

        if let Some(sid) = session_id {
            msg["sessionId"] = serde_json::json!(sid);
        }

        self.send_message(msg, method).await
    }

    async fn send_message(&self, mut msg: Value, method: &str) -> Result<Value, CdpError> {
        let deadline = tokio::time::Instant::now() + self.command_timeout();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        msg["id"] = serde_json::json!(id);

        let (tx, rx) = oneshot::channel();

        let _registration = {
            let mut pending = lock_pending(&self.shared.pending);
            if self.shared.shutdown_requested.load(Ordering::Acquire) {
                return Err(CdpError::ConnectionClosed);
            }
            pending.entries.insert(id, tx);
            PendingRequestRegistration {
                id,
                pending: Arc::downgrade(&self.shared.pending),
            }
        };

        debug!(id = id, method = method, "Sending command");
        trace!("Command payload: {}", msg);

        let command = QueuedCommand {
            id,
            message: Message::Text(msg.to_string().into()),
            deadline,
        };
        match tokio::time::timeout_at(deadline, self.tx.send(command)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Err(CdpError::ConnectionClosed),
            Err(_) => return Err(CdpError::Timeout),
        }

        let response = match tokio::time::timeout_at(deadline, rx).await {
            Ok(Ok(result)) => result?,
            Ok(Err(_)) => return Err(CdpError::ChannelClosed),
            Err(_) => return Err(CdpError::Timeout),
        };

        debug!(id = id, method = method, "Received response");
        trace!("Response payload: {}", response);

        Ok(response)
    }

    pub async fn event_stream<T>(
        &self,
        event_name: &str,
        session_id: Option<String>,
    ) -> Result<EventStream<T>, CdpError>
    where
        T: DeserializeOwned + Send + 'static,
    {
        let stream = self.observe([event_name], session_id).await?;
        Ok(EventStream::new(Box::pin(stream.map(|event| {
            serde_json::from_value((*event.params).clone()).map_err(Into::into)
        }))))
    }

    pub async fn observe<I, S>(
        &self,
        patterns: I,
        session_id: Option<String>,
    ) -> Result<RawEventStream, CdpError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let patterns = EventPatterns::parse(patterns)?;
        if self.shared.shutdown_requested.load(Ordering::Acquire) {
            return Err(CdpError::ConnectionClosed);
        }
        let (reply, response) = oneshot::channel();
        self.observation_tx
            .send(ObservationControl::Subscribe {
                patterns,
                session_id: session_id.map(Arc::from),
                control_tx: self.observation_tx.clone(),
                reply,
            })
            .map_err(|_| CdpError::ConnectionClosed)?;
        let ack = response.await.map_err(|_| CdpError::ConnectionClosed)?;
        let registered = RegisteredEventStream {
            _registration: ack.registration,
            receiver: ack.receiver,
        };
        Ok(RawEventStream::new(Box::pin(
            registered.map(|event| (*event).clone()),
        )))
    }
}

impl ConnectionTask {
    async fn run<S>(
        mut self,
        mut ws: S,
        mut rx: mpsc::Receiver<QueuedCommand>,
        mut observation_rx: mpsc::UnboundedReceiver<ObservationControl>,
    ) where
        S: futures::Sink<Message, Error = tokio_tungstenite::tungstenite::Error>
            + Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>>
            + Unpin,
    {
        // Bound the amount of synchronously-ready work this task can process before
        // giving other tasks a chance to produce or consume connection work.
        const COOPERATIVE_INPUT_BUDGET: usize = 32;

        debug!("Starting message loop");
        let mut remaining_input_budget = COOPERATIVE_INPUT_BUDGET;
        let exit_reason = 'connection: loop {
            if self.shared.shutdown_requested.load(Ordering::Acquire) {
                break graceful_shutdown(&mut ws).await;
            }
            if remaining_input_budget == 0 {
                tokio::task::yield_now().await;
                remaining_input_budget = COOPERATIVE_INPUT_BUDGET;
                continue;
            }

            let shared = Arc::clone(&self.shared);
            let shutdown = shared.shutdown_notify.notified();
            tokio::pin!(shutdown);
            let input = tokio::select! {
                biased;
                _ = &mut shutdown => {
                    break graceful_shutdown(&mut ws).await;
                }
                input = async {
                    tokio::select! {
                        msg = ws.next() => ConnectionInput::Incoming(msg),
                        msg = rx.recv() => ConnectionInput::Outgoing(msg),
                        control = observation_rx.recv() => ConnectionInput::Observation(control),
                    }
                } => input,
            };
            remaining_input_budget -= 1;

            match input {
                ConnectionInput::Incoming(msg) => match msg {
                    Some(Ok(Message::Text(text))) => {
                        trace!("Received message: {}", text);
                        match serde_json::from_str::<Value>(&text) {
                            Ok(value) => {
                                if let Err(detail) = self.handle_message(value) {
                                    warn!(error = %detail, "Received invalid CDP message");
                                    self.shared.fail_all_invalid_protocol(&detail);
                                    break crate::CloseReason::Error(format!(
                                        "invalid CDP protocol message: {detail}"
                                    ));
                                }
                            }
                            Err(error) => {
                                let detail = error.to_string();
                                warn!(error = %detail, "Failed to parse CDP message as JSON");
                                self.shared.fail_all_invalid_protocol(&detail);
                                break crate::CloseReason::Error(format!(
                                    "invalid CDP protocol message: {detail}"
                                ));
                            }
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        info!("WebSocket closed: {:?}", frame);
                        break crate::CloseReason::Remote;
                    }
                    None => {
                        warn!("WebSocket stream ended");
                        break crate::CloseReason::Remote;
                    }
                    Some(Err(e)) => {
                        error!("WebSocket error: {}", e);
                        break crate::CloseReason::Error(e.to_string());
                    }
                    _ => {}
                },
                ConnectionInput::Outgoing(msg) => match msg {
                    Some(command) => {
                        if !self.shared.command_is_live(command.id) {
                            continue;
                        }
                        if tokio::time::Instant::now() >= command.deadline {
                            self.shared.fail_command(command.id, CdpError::Timeout);
                            continue;
                        }
                        if self.shared.shutdown_requested.load(Ordering::Acquire) {
                            break graceful_shutdown(&mut ws).await;
                        }

                        let QueuedCommand {
                            id,
                            message,
                            deadline,
                        } = command;
                        tokio::select! {
                            biased;
                            _ = &mut shutdown => {
                                debug!("Shutdown interrupted an active WebSocket write");
                                break 'connection crate::CloseReason::Normal;
                            }
                            result = tokio::time::timeout_at(deadline, ws.send(message)) => {
                                match result {
                                    Ok(Ok(())) => {}
                                    Ok(Err(error)) => {
                                        error!("Failed to send message: {}", error);
                                        break 'connection crate::CloseReason::Error(error.to_string());
                                    }
                                    Err(_) => {
                                        self.shared.fail_command(id, CdpError::Timeout);
                                        break 'connection crate::CloseReason::Error(
                                            "command write deadline exceeded".into()
                                        );
                                    }
                                }
                            }
                        }
                    }
                    None => {
                        debug!("All senders dropped, shutting down");
                        break graceful_shutdown(&mut ws).await;
                    }
                },
                ConnectionInput::Observation(control) => match control {
                    Some(control) => handle_observation_control(&mut self.listeners, control),
                    None => {
                        debug!("All observation senders dropped, shutting down");
                        break graceful_shutdown(&mut ws).await;
                    }
                },
            }
        };

        debug!("Message loop ended, cleaning up");
        self.shared.finalize(exit_reason);
    }

    fn handle_message(&mut self, value: Value) -> Result<(), String> {
        match parse_incoming_message(value)? {
            IncomingMessage::Response { id, result } => {
                let response_sender = {
                    let mut pending = lock_pending(&self.shared.pending);
                    pending.entries.remove(&id)
                };
                if let Some(tx) = response_sender {
                    match &result {
                        Ok(_) => trace!(id = id, "Command succeeded"),
                        Err(CdpError::Protocol { code, message, .. }) => {
                            warn!(id = id, code = code, message = %message, "Command failed");
                        }
                        Err(_) => unreachable!("parsed response errors are protocol errors"),
                    }
                    let _ = tx.send(result);
                } else {
                    warn!(id = id, "Received response for unknown command ID");
                }
            }
            IncomingMessage::Event {
                method,
                params,
                session_id,
            } => {
                trace!(event = method, "Dispatching event");
                self.listeners
                    .dispatch(RawEvent::new(method, session_id, params));
            }
        }
        Ok(())
    }
}

async fn graceful_shutdown<S>(ws: &mut S) -> crate::CloseReason
where
    S: futures::Sink<Message, Error = tokio_tungstenite::tungstenite::Error>
        + Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>>
        + Unpin,
{
    match tokio::time::timeout(CLOSE_WRITE_TIMEOUT, ws.send(Message::Close(None))).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            debug!("Failed to write WebSocket Close frame: {}", error);
            return crate::CloseReason::Normal;
        }
        Err(_) => {
            debug!("Timed out writing WebSocket Close frame");
            return crate::CloseReason::Normal;
        }
    }

    let deadline = tokio::time::Instant::now() + CLOSE_ACK_TIMEOUT;
    loop {
        match tokio::time::timeout_at(deadline, ws.next()).await {
            Ok(Some(Ok(Message::Close(_)))) | Ok(None) => return crate::CloseReason::Normal,
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(error))) => {
                debug!(
                    "WebSocket closed while waiting for Close acknowledgement: {}",
                    error
                );
                return crate::CloseReason::Normal;
            }
            Err(_) => {
                debug!("Timed out waiting for WebSocket Close acknowledgement");
                return crate::CloseReason::Normal;
            }
        }
    }
}

impl SharedConnectionState {
    fn command_is_live(&self, id: u64) -> bool {
        lock_pending(&self.pending)
            .entries
            .get(&id)
            .is_some_and(|sender| !sender.is_closed())
    }

    fn fail_command(&self, id: u64, error: CdpError) {
        let sender = lock_pending(&self.pending).entries.remove(&id);
        if let Some(sender) = sender {
            let _ = sender.send(Err(error));
        }
    }

    fn fail_all_invalid_protocol(&self, detail: &str) {
        let pending = {
            let mut pending = lock_pending(&self.pending);
            std::mem::take(&mut pending.entries)
        };
        for (_, sender) in pending {
            let _ = sender.send(Err(CdpError::InvalidProtocolMessage(detail.to_string())));
        }
    }

    fn request_shutdown(&self) {
        if !self.shutdown_requested.swap(true, Ordering::AcqRel) {
            // Retain a permit if shutdown races with registration of the sole waiter.
            self.shutdown_notify.notify_one();
        }
    }

    fn finalize(&self, reason: crate::CloseReason) {
        if self.finalized.swap(true, Ordering::AcqRel) {
            return;
        }

        self.shutdown_requested.store(true, Ordering::Release);

        let pending = {
            let mut pending = lock_pending(&self.pending);
            std::mem::take(&mut pending.entries)
        };
        for (_, tx) in pending {
            let _ = tx.send(Err(CdpError::ConnectionClosed));
        }

        *self.close_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
        let _ = self.close_complete.send(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{Sink, SinkExt, StreamExt};
    use std::sync::atomic::AtomicUsize;
    use std::task::{Context, Poll};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn dropping_buffered_subscription_ack_requests_unsubscribe() {
        let mut listeners = EventListeners::new();
        let (receiver, id) = listeners.add(EventPatterns::parse(["Test.event"]).unwrap(), None);
        let (control_tx, mut control_rx) = mpsc::unbounded_channel();
        let ack = SubscriptionAck::new(receiver, id, control_tx);
        let (reply, response) = oneshot::channel();

        assert!(reply.send(ack).is_ok());
        drop(response);

        let control = tokio::time::timeout(Duration::from_millis(100), control_rx.recv())
            .await
            .expect("dropping a buffered ACK did not request listener cleanup")
            .expect("observation control channel closed");
        assert!(matches!(control, ObservationControl::Unsubscribe(actual) if actual == id));
    }

    #[tokio::test]
    async fn observation_control_removes_listener_after_buffered_ack_is_cancelled() {
        let mut listeners = EventListeners::new();
        let (control_tx, mut control_rx) = mpsc::unbounded_channel();
        let (reply, response) = oneshot::channel();

        handle_observation_control(
            &mut listeners,
            ObservationControl::Subscribe {
                patterns: EventPatterns::parse(["Test.event"]).unwrap(),
                session_id: None,
                control_tx,
                reply,
            },
        );
        assert_eq!(listeners.len(), 1);

        drop(response);
        let unsubscribe = tokio::time::timeout(Duration::from_millis(100), control_rx.recv())
            .await
            .expect("buffered ACK cancellation did not request cleanup")
            .expect("observation control channel closed");
        handle_observation_control(&mut listeners, unsubscribe);

        assert_eq!(listeners.len(), 0);
    }

    struct PendingWebSocket;

    struct SignalingPendingWebSocket {
        write_started: Option<oneshot::Sender<()>>,
    }

    struct RecordingWebSocket {
        sent: Arc<Mutex<Vec<Message>>>,
    }

    struct AlwaysReadableWebSocket {
        sent: Arc<Mutex<Vec<Message>>>,
        remaining_reads: usize,
        reads: Arc<AtomicUsize>,
        reads_before_send: Arc<AtomicUsize>,
    }

    impl Stream for PendingWebSocket {
        type Item = Result<Message, tokio_tungstenite::tungstenite::Error>;

        fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Pending
        }
    }

    impl Sink<Message> for PendingWebSocket {
        type Error = tokio_tungstenite::tungstenite::Error;

        fn poll_ready(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Pending
        }

        fn start_send(self: Pin<&mut Self>, _item: Message) -> Result<(), Self::Error> {
            unreachable!("the fake transport never becomes writable")
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Pending
        }

        fn poll_close(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Pending
        }
    }

    impl Stream for SignalingPendingWebSocket {
        type Item = Result<Message, tokio_tungstenite::tungstenite::Error>;

        fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Pending
        }
    }

    impl Sink<Message> for SignalingPendingWebSocket {
        type Error = tokio_tungstenite::tungstenite::Error;

        fn poll_ready(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            if let Some(write_started) = self.write_started.take() {
                let _ = write_started.send(());
            }
            Poll::Pending
        }

        fn start_send(self: Pin<&mut Self>, _item: Message) -> Result<(), Self::Error> {
            unreachable!("the fake transport never becomes writable")
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Pending
        }

        fn poll_close(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Pending
        }
    }

    impl Stream for RecordingWebSocket {
        type Item = Result<Message, tokio_tungstenite::tungstenite::Error>;

        fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Pending
        }
    }

    impl Sink<Message> for RecordingWebSocket {
        type Error = tokio_tungstenite::tungstenite::Error;

        fn poll_ready(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
            self.sent
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(item);
            Ok(())
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }

    impl Stream for AlwaysReadableWebSocket {
        type Item = Result<Message, tokio_tungstenite::tungstenite::Error>;

        fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            if self.remaining_reads == 0 {
                return Poll::Pending;
            }
            self.remaining_reads -= 1;
            self.reads.fetch_add(1, Ordering::Relaxed);
            Poll::Ready(Some(Ok(Message::Text(
                r#"{"method":"Test.event","params":{}}"#.into(),
            ))))
        }
    }

    impl Sink<Message> for AlwaysReadableWebSocket {
        type Error = tokio_tungstenite::tungstenite::Error;

        fn poll_ready(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
            self.reads_before_send
                .store(self.reads.load(Ordering::Relaxed), Ordering::Relaxed);
            self.sent
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(item);
            Ok(())
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }

    async fn wait_for_pending_len(inner: &CDPInner, expected: usize) {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if lock_pending(&inner.shared.pending).entries.len() == expected {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("pending requests did not reach length {expected}"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn continuously_readable_transport_does_not_starve_queued_commands() {
        let (close_complete, close_complete_rx) = watch::channel(false);
        let shared = Arc::new(SharedConnectionState {
            pending: Arc::new(Mutex::new(PendingRequests::default())),
            shutdown_requested: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            finalized: AtomicBool::new(false),
            close_complete,
            _close_complete_rx: close_complete_rx,
            command_timeout: Mutex::new(DEFAULT_COMMAND_TIMEOUT),
            close_reason: Mutex::new(None),
        });
        let (response_tx, _response_rx) = oneshot::channel();
        lock_pending(&shared.pending).entries.insert(1, response_tx);

        let (command_tx, command_rx) = mpsc::channel(1);
        command_tx
            .send(QueuedCommand {
                id: 1,
                message: Message::Text("queued-command".into()),
                deadline: tokio::time::Instant::now() + Duration::from_secs(1),
            })
            .await
            .unwrap();

        let sent = Arc::new(Mutex::new(Vec::new()));
        let reads = Arc::new(AtomicUsize::new(0));
        let reads_before_send = Arc::new(AtomicUsize::new(usize::MAX));
        let (_observation_tx, observation_rx) = mpsc::unbounded_channel();
        let task = tokio::spawn({
            let shared = Arc::clone(&shared);
            let sent = Arc::clone(&sent);
            let reads = Arc::clone(&reads);
            let reads_before_send = Arc::clone(&reads_before_send);
            async move {
                ConnectionTask {
                    shared,
                    listeners: EventListeners::new(),
                }
                .run(
                    AlwaysReadableWebSocket {
                        sent,
                        remaining_reads: 10_000,
                        reads,
                        reads_before_send,
                    },
                    command_rx,
                    observation_rx,
                )
                .await;
            }
        });

        let command_was_sent = tokio::time::timeout(Duration::from_millis(250), async {
            loop {
                if !sent
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .is_empty()
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .is_ok();

        shared.request_shutdown();
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("connection task did not stop")
            .unwrap();
        assert!(
            command_was_sent,
            "continuously readable transport starved the command queue"
        );
        assert!(
            reads_before_send.load(Ordering::Relaxed) < 64,
            "command queue was serviced only after {} inbound messages",
            reads_before_send.load(Ordering::Relaxed)
        );
    }

    struct LateInputWebSocket {
        remaining_noise: usize,
        reads: Arc<AtomicUsize>,
        queued_inbound: std::collections::VecDeque<Message>,
        write_seen: Option<oneshot::Sender<(u64, usize)>>,
    }

    impl Stream for LateInputWebSocket {
        type Item = Result<Message, tokio_tungstenite::tungstenite::Error>;

        fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            if let Some(message) = self.queued_inbound.pop_front() {
                self.reads.fetch_add(1, Ordering::SeqCst);
                return Poll::Ready(Some(Ok(message)));
            }
            if self.remaining_noise == 0 {
                return Poll::Pending;
            }

            self.remaining_noise -= 1;
            self.reads.fetch_add(1, Ordering::SeqCst);
            Poll::Ready(Some(Ok(Message::Text(
                r#"{"method":"Runtime.noise","params":{}}"#.into(),
            ))))
        }
    }

    impl Sink<Message> for LateInputWebSocket {
        type Error = tokio_tungstenite::tungstenite::Error;

        fn poll_ready(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn start_send(mut self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
            match item {
                Message::Text(text) => {
                    let command: Value = serde_json::from_str(&text).unwrap();
                    let id = command.get("id").and_then(Value::as_u64).unwrap();
                    let reads_at_write = self.reads.load(Ordering::SeqCst);
                    self.write_seen
                        .take()
                        .expect("test transport received more than one command")
                        .send((id, reads_at_write))
                        .expect("write milestone receiver dropped");

                    for message in [
                        serde_json::json!({
                            "id": id,
                            "result": {"phase": "response"}
                        }),
                        serde_json::json!({
                            "method": "Target.targetCreated",
                            "params": {"phase": "browser"}
                        }),
                        serde_json::json!({
                            "method": "Target.targetInfoChanged",
                            "sessionId": "session-B",
                            "params": {"phase": "session-b"}
                        }),
                        serde_json::json!({
                            "method": "Target.detachedFromTarget",
                            "sessionId": "session-A",
                            "params": {"phase": "session-a"}
                        }),
                    ] {
                        self.queued_inbound
                            .push_back(Message::Text(message.to_string().into()));
                    }
                }
                Message::Close(frame) => {
                    self.queued_inbound.push_back(Message::Close(frame));
                }
                other => panic!("unexpected outbound test message: {other:?}"),
            }
            Ok(())
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn continuously_ready_inbound_yields_to_late_observers_command_and_consumers() {
        const NOISE_READS: usize = 4096;
        const PRODUCER_START_AFTER: usize = 8;
        const BROWSER_OBSERVERS: usize = 8;
        const RESPONSE_AND_EVENTS: usize = 4;

        struct LateProgress {
            producer_started_at: usize,
            browser_ack_reads: Vec<usize>,
            session_ack_reads: usize,
            response_reads: usize,
            browser_delivery_reads: usize,
            session_delivery_reads: usize,
        }

        let (close_complete, close_complete_rx) = watch::channel(false);
        let shared = Arc::new(SharedConnectionState {
            pending: Arc::new(Mutex::new(PendingRequests::default())),
            shutdown_requested: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            finalized: AtomicBool::new(false),
            close_complete,
            _close_complete_rx: close_complete_rx,
            command_timeout: Mutex::new(Duration::from_secs(2)),
            close_reason: Mutex::new(None),
        });
        let (command_tx, command_rx) = mpsc::channel(1);
        let (observation_tx, observation_rx) = mpsc::unbounded_channel();
        let inner = Arc::new(CDPInner {
            tx: command_tx,
            observation_tx,
            shared: Arc::clone(&shared),
            next_id: AtomicU64::new(1),
        });
        let reads = Arc::new(AtomicUsize::new(0));
        let (write_seen, write_seen_rx) = oneshot::channel();

        let connection = tokio::spawn({
            let shared = Arc::clone(&shared);
            let reads = Arc::clone(&reads);
            async move {
                ConnectionTask {
                    shared,
                    listeners: EventListeners::new(),
                }
                .run(
                    LateInputWebSocket {
                        remaining_noise: NOISE_READS,
                        reads,
                        queued_inbound: std::collections::VecDeque::new(),
                        write_seen: Some(write_seen),
                    },
                    command_rx,
                    observation_rx,
                )
                .await;
            }
        });

        let late_work = tokio::spawn({
            let inner = Arc::clone(&inner);
            let reads = Arc::clone(&reads);
            async move {
                while reads.load(Ordering::SeqCst) < PRODUCER_START_AFTER {
                    tokio::task::yield_now().await;
                }
                let producer_started_at = reads.load(Ordering::SeqCst);

                let mut browser_streams = Vec::with_capacity(BROWSER_OBSERVERS);
                let mut browser_ack_reads = Vec::with_capacity(BROWSER_OBSERVERS);
                for _ in 0..BROWSER_OBSERVERS {
                    browser_streams.push(inner.observe(["Target.*"], None).await.unwrap());
                    browser_ack_reads.push(reads.load(Ordering::SeqCst));
                }
                let mut session_stream = inner
                    .observe(["Target.*"], Some("session-A".to_owned()))
                    .await
                    .unwrap();
                let session_ack_reads = reads.load(Ordering::SeqCst);

                let response = inner
                    .send_raw("Target.testLateCommand", serde_json::json!({}), None)
                    .await
                    .unwrap();
                assert_eq!(response["phase"], "response");
                let response_reads = reads.load(Ordering::SeqCst);

                for stream in &mut browser_streams {
                    let mut phases = Vec::new();
                    for _ in 0..3 {
                        let event = stream.next().await.expect("browser observer ended");
                        phases.push(event.params["phase"].as_str().unwrap().to_owned());
                    }
                    assert_eq!(phases, ["browser", "session-b", "session-a"]);
                }
                let browser_delivery_reads = reads.load(Ordering::SeqCst);

                let session_event = session_stream.next().await.expect("session observer ended");
                assert_eq!(session_event.params["phase"], "session-a");
                assert_eq!(session_event.session_id.as_deref(), Some("session-A"));
                let session_delivery_reads = reads.load(Ordering::SeqCst);

                LateProgress {
                    producer_started_at,
                    browser_ack_reads,
                    session_ack_reads,
                    response_reads,
                    browser_delivery_reads,
                    session_delivery_reads,
                }
            }
        });

        let (command_id, command_write_reads) =
            tokio::time::timeout(Duration::from_secs(2), write_seen_rx)
                .await
                .expect("late command was never written")
                .expect("connection task dropped the write milestone");
        assert_eq!(command_id, 1);
        let progress = tokio::time::timeout(Duration::from_secs(2), late_work)
            .await
            .expect("late observer/command task deadlocked")
            .expect("late observer/command task panicked");

        inner.close();
        tokio::time::timeout(Duration::from_secs(2), connection)
            .await
            .expect("connection task did not stop")
            .unwrap();

        assert!(
            progress.producer_started_at >= PRODUCER_START_AFTER,
            "late producer ran before the connection task entered its inbound burst"
        );
        let total_ready_inbound = NOISE_READS + RESPONSE_AND_EVENTS;
        let made_cooperative_progress = progress.producer_started_at < NOISE_READS
            && progress
                .browser_ack_reads
                .iter()
                .all(|reads| *reads < NOISE_READS)
            && progress.session_ack_reads < NOISE_READS
            && command_write_reads < NOISE_READS
            && progress.response_reads < total_ready_inbound
            && progress.browser_delivery_reads < total_ready_inbound
            && progress.session_delivery_reads < total_ready_inbound;
        assert!(
            made_cooperative_progress,
            "continuously ready inbound monopolized the current-thread runtime: \
             noise_reads={NOISE_READS}, producer_started_at={}, browser_registration_acks={:?}, \
             session_registration_ack={}, websocket_command_write={}, command_response={}, \
             browser_event_delivery={}, session_event_delivery={}",
            progress.producer_started_at,
            progress.browser_ack_reads,
            progress.session_ack_reads,
            command_write_reads,
            progress.response_reads,
            progress.browser_delivery_reads,
            progress.session_delivery_reads,
        );
    }

    #[tokio::test]
    async fn close_write_has_one_second_ceiling() {
        let started = tokio::time::Instant::now();
        let reason = graceful_shutdown(&mut PendingWebSocket).await;

        assert_eq!(reason, crate::CloseReason::Normal);
        assert!(started.elapsed() >= CLOSE_WRITE_TIMEOUT);
        assert!(started.elapsed() < Duration::from_millis(1500));
    }

    #[tokio::test]
    async fn shutdown_request_before_notify_registration_is_retained() {
        let (close_complete, close_complete_rx) = watch::channel(false);
        let shared = SharedConnectionState {
            pending: Arc::new(Mutex::new(PendingRequests::default())),
            shutdown_requested: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            finalized: AtomicBool::new(false),
            close_complete,
            _close_complete_rx: close_complete_rx,
            command_timeout: Mutex::new(DEFAULT_COMMAND_TIMEOUT),
            close_reason: Mutex::new(None),
        };

        assert!(!shared.shutdown_requested.load(Ordering::Acquire));
        shared.request_shutdown();

        tokio::time::timeout(
            Duration::from_millis(100),
            shared.shutdown_notify.notified(),
        )
        .await
        .expect("shutdown request was lost before Notify registration");
    }

    #[tokio::test]
    async fn dropping_last_public_handle_interrupts_active_write() {
        let (close_complete, close_complete_rx) = watch::channel(false);
        let shared = Arc::new(SharedConnectionState {
            pending: Arc::new(Mutex::new(PendingRequests::default())),
            shutdown_requested: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            finalized: AtomicBool::new(false),
            close_complete,
            _close_complete_rx: close_complete_rx,
            command_timeout: Mutex::new(DEFAULT_COMMAND_TIMEOUT),
            close_reason: Mutex::new(None),
        });
        let (tx, rx) = mpsc::channel(1);
        let (observation_tx, observation_rx) = mpsc::unbounded_channel();
        let inner = Arc::new(CDPInner {
            tx,
            observation_tx,
            shared: Arc::clone(&shared),
            next_id: AtomicU64::new(2),
        });
        let (response_tx, response_rx) = oneshot::channel();
        lock_pending(&shared.pending).entries.insert(1, response_tx);
        inner
            .tx
            .send(QueuedCommand {
                id: 1,
                message: Message::Text("{}".into()),
                deadline: tokio::time::Instant::now() + Duration::from_secs(30),
            })
            .await
            .unwrap();
        let cdp = crate::CDP { inner };

        let (write_started_tx, write_started_rx) = oneshot::channel();
        let connection_task = ConnectionTask {
            shared: Arc::clone(&shared),
            listeners: EventListeners::new(),
        };
        let connection = tokio::spawn(async move {
            connection_task
                .run(
                    SignalingPendingWebSocket {
                        write_started: Some(write_started_tx),
                    },
                    rx,
                    observation_rx,
                )
                .await;
        });
        write_started_rx.await.unwrap();

        drop(response_rx);
        assert_eq!(Arc::strong_count(&cdp.inner), 1);
        drop(cdp);
        assert!(shared.shutdown_requested.load(Ordering::Acquire));

        tokio::time::timeout(Duration::from_millis(200), connection)
            .await
            .expect("last handle drop did not interrupt the active write")
            .unwrap();
        assert_eq!(
            *shared
                .close_reason
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
            Some(crate::CloseReason::Normal)
        );
        assert!(lock_pending(&shared.pending).entries.is_empty());
    }

    #[tokio::test]
    async fn shutdown_interrupts_active_write_with_saturated_queue() {
        let (close_complete, close_complete_rx) = watch::channel(false);
        let shared = Arc::new(SharedConnectionState {
            pending: Arc::new(Mutex::new(PendingRequests::default())),
            shutdown_requested: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            finalized: AtomicBool::new(false),
            close_complete,
            _close_complete_rx: close_complete_rx,
            command_timeout: Mutex::new(DEFAULT_COMMAND_TIMEOUT),
            close_reason: Mutex::new(None),
        });
        let connection_task = ConnectionTask {
            shared: Arc::clone(&shared),
            listeners: EventListeners::new(),
        };
        let (_observation_tx, observation_rx) = mpsc::unbounded_channel();
        let (first_tx, _first_rx) = oneshot::channel();
        let (second_tx, _second_rx) = oneshot::channel();
        {
            let mut pending = lock_pending(&shared.pending);
            pending.entries.insert(1, first_tx);
            pending.entries.insert(2, second_tx);
        }
        let (tx, rx) = mpsc::channel(1);
        tx.try_send(QueuedCommand {
            id: 1,
            message: Message::Text("first".into()),
            deadline: tokio::time::Instant::now() + Duration::from_secs(30),
        })
        .unwrap();

        let connection = tokio::spawn(async move {
            connection_task
                .run(PendingWebSocket, rx, observation_rx)
                .await;
        });

        while tx.capacity() == 0 {
            tokio::task::yield_now().await;
        }
        tx.try_send(QueuedCommand {
            id: 2,
            message: Message::Text("queued".into()),
            deadline: tokio::time::Instant::now() + Duration::from_secs(30),
        })
        .unwrap();
        assert!(matches!(
            tx.try_send(QueuedCommand {
                id: 3,
                message: Message::Text("queue-full".into()),
                deadline: tokio::time::Instant::now() + Duration::from_secs(30),
            }),
            Err(mpsc::error::TrySendError::Full(_))
        ));

        let close_shared = Arc::clone(&shared);
        let close_caller = tokio::spawn(async move {
            close_shared.request_shutdown();
            futures::future::pending::<()>().await;
        });
        while !shared.shutdown_requested.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
        close_caller.abort();

        tokio::time::timeout(Duration::from_millis(200), connection)
            .await
            .expect("shutdown did not interrupt the pending write")
            .unwrap();
        assert_eq!(
            *shared
                .close_reason
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
            Some(crate::CloseReason::Normal)
        );
    }

    #[test]
    fn finalize_is_exactly_once() {
        let (close_complete, close_complete_rx) = watch::channel(false);
        let shared = SharedConnectionState {
            pending: Arc::new(Mutex::new(PendingRequests::default())),
            shutdown_requested: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            finalized: AtomicBool::new(false),
            close_complete,
            _close_complete_rx: close_complete_rx,
            command_timeout: Mutex::new(DEFAULT_COMMAND_TIMEOUT),
            close_reason: Mutex::new(None),
        };

        shared.finalize(crate::CloseReason::Normal);
        shared.finalize(crate::CloseReason::Error("second finalize".into()));

        assert_eq!(
            *shared
                .close_reason
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
            Some(crate::CloseReason::Normal)
        );
        assert!(*shared._close_complete_rx.borrow());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_command_removes_pending_request() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (command_received_tx, command_received_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let message = ws.next().await.unwrap().unwrap();
            assert!(matches!(message, Message::Text(_)));
            command_received_tx.send(()).unwrap();
            release_rx.await.unwrap();
            ws.close(None).await.unwrap();
        });

        let inner = CDPInner::connect(
            &format!("ws://127.0.0.1:{}", addr.port()),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        let command_inner = Arc::clone(&inner);
        let command = tokio::spawn(async move {
            command_inner
                .send_raw("Test.neverResponds", serde_json::json!({}), None)
                .await
        });

        command_received_rx.await.unwrap();
        wait_for_pending_len(&inner, 1).await;

        command.abort();
        let join_error = command.await.unwrap_err();
        assert!(join_error.is_cancelled());
        wait_for_pending_len(&inner, 0).await;
        assert!(!inner.is_closed());

        release_tx.send(()).unwrap();
        server.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn outer_timeout_removes_pending_request() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (command_received_tx, command_received_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let message = ws.next().await.unwrap().unwrap();
            assert!(matches!(message, Message::Text(_)));
            command_received_tx.send(()).unwrap();
            release_rx.await.unwrap();
            ws.close(None).await.unwrap();
        });

        let inner = CDPInner::connect(
            &format!("ws://127.0.0.1:{}", addr.port()),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        inner.set_command_timeout(Duration::from_secs(5)).unwrap();
        let command_inner = Arc::clone(&inner);
        let command = tokio::spawn(async move {
            tokio::time::timeout(
                Duration::from_millis(500),
                command_inner.send_raw("Test.neverResponds", serde_json::json!({}), None),
            )
            .await
        });

        command_received_rx.await.unwrap();
        wait_for_pending_len(&inner, 1).await;

        assert!(command.await.unwrap().is_err());
        wait_for_pending_len(&inner, 0).await;
        assert!(!inner.is_closed());

        release_tx.send(()).unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn command_deadline_covers_queue_admission() {
        let (close_complete, close_complete_rx) = watch::channel(false);
        let shared = Arc::new(SharedConnectionState {
            pending: Arc::new(Mutex::new(PendingRequests::default())),
            shutdown_requested: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            finalized: AtomicBool::new(false),
            close_complete,
            _close_complete_rx: close_complete_rx,
            command_timeout: Mutex::new(Duration::from_millis(50)),
            close_reason: Mutex::new(None),
        });
        let (tx, _rx) = mpsc::channel(1);
        let (observation_tx, _observation_rx) = mpsc::unbounded_channel();
        let inner = Arc::new(CDPInner {
            tx,
            observation_tx,
            shared,
            next_id: AtomicU64::new(1),
        });

        let first_inner = Arc::clone(&inner);
        let first = tokio::spawn(async move {
            first_inner
                .send_raw("Test.first", serde_json::json!({}), None)
                .await
        });
        while inner.tx.capacity() != 0 {
            tokio::task::yield_now().await;
        }

        let error = tokio::time::timeout(
            Duration::from_millis(200),
            inner.send_raw("Test.second", serde_json::json!({}), None),
        )
        .await
        .expect("queue admission ignored the command deadline")
        .unwrap_err();

        assert!(matches!(error, CdpError::Timeout));
        first.abort();
        wait_for_pending_len(&inner, 0).await;
    }

    #[tokio::test]
    async fn cancelled_and_expired_queued_commands_are_not_written() {
        let (close_complete, close_complete_rx) = watch::channel(false);
        let shared = Arc::new(SharedConnectionState {
            pending: Arc::new(Mutex::new(PendingRequests::default())),
            shutdown_requested: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            finalized: AtomicBool::new(false),
            close_complete,
            _close_complete_rx: close_complete_rx,
            command_timeout: Mutex::new(DEFAULT_COMMAND_TIMEOUT),
            close_reason: Mutex::new(None),
        });
        let (expired_tx, expired_rx) = oneshot::channel();
        lock_pending(&shared.pending).entries.insert(2, expired_tx);

        let sent = Arc::new(Mutex::new(Vec::new()));
        let websocket = RecordingWebSocket {
            sent: Arc::clone(&sent),
        };
        let (tx, rx) = mpsc::channel(2);
        tx.send(QueuedCommand {
            id: 1,
            message: Message::Text("cancelled-side-effect".into()),
            deadline: tokio::time::Instant::now() + Duration::from_secs(30),
        })
        .await
        .unwrap();
        tx.send(QueuedCommand {
            id: 2,
            message: Message::Text("expired-side-effect".into()),
            deadline: tokio::time::Instant::now() - Duration::from_millis(1),
        })
        .await
        .unwrap();
        drop(tx);

        let connection_task = ConnectionTask {
            shared: Arc::clone(&shared),
            listeners: EventListeners::new(),
        };
        let (_observation_tx, observation_rx) = mpsc::unbounded_channel();
        tokio::time::timeout(
            Duration::from_millis(1500),
            connection_task.run(websocket, rx, observation_rx),
        )
        .await
        .expect("connection task did not finish after draining the queue");

        {
            let sent = sent.lock().unwrap_or_else(|error| error.into_inner());
            assert!(
                sent.iter()
                    .all(|message| !matches!(message, Message::Text(_))),
                "cancelled or expired side-effect command reached the sink: {:?}",
                *sent
            );
        }
        assert!(matches!(expired_rx.await.unwrap(), Err(CdpError::Timeout)));
    }

    #[tokio::test]
    async fn command_deadline_during_write_is_connection_fatal() {
        let (close_complete, close_complete_rx) = watch::channel(false);
        let shared = Arc::new(SharedConnectionState {
            pending: Arc::new(Mutex::new(PendingRequests::default())),
            shutdown_requested: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            finalized: AtomicBool::new(false),
            close_complete,
            _close_complete_rx: close_complete_rx,
            command_timeout: Mutex::new(DEFAULT_COMMAND_TIMEOUT),
            close_reason: Mutex::new(None),
        });
        let (timed_out_tx, timed_out_rx) = oneshot::channel();
        let (other_tx, other_rx) = oneshot::channel();
        {
            let mut pending = lock_pending(&shared.pending);
            pending.entries.insert(1, timed_out_tx);
            pending.entries.insert(2, other_tx);
        }
        let (tx, rx) = mpsc::channel(1);
        tx.send(QueuedCommand {
            id: 1,
            message: Message::Text("stuck-write".into()),
            deadline: tokio::time::Instant::now() + Duration::from_millis(50),
        })
        .await
        .unwrap();

        let connection_task = ConnectionTask {
            shared: Arc::clone(&shared),
            listeners: EventListeners::new(),
        };
        let (_observation_tx, observation_rx) = mpsc::unbounded_channel();
        tokio::time::timeout(
            Duration::from_millis(200),
            connection_task.run(PendingWebSocket, rx, observation_rx),
        )
        .await
        .expect("write deadline did not stop the connection task");

        assert!(matches!(
            timed_out_rx.await.unwrap(),
            Err(CdpError::Timeout)
        ));
        assert!(matches!(
            other_rx.await.unwrap(),
            Err(CdpError::ConnectionClosed)
        ));
        assert_eq!(
            *shared
                .close_reason
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
            Some(crate::CloseReason::Error(
                "command write deadline exceeded".into()
            ))
        );
        assert!(lock_pending(&shared.pending).entries.is_empty());
    }

    #[tokio::test]
    async fn late_response_after_timeout_is_ignored() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();

            let first = ws.next().await.unwrap().unwrap();
            let first: Value = match first {
                Message::Text(text) => serde_json::from_str(&text).unwrap(),
                other => panic!("expected first command, got {other:?}"),
            };
            tokio::time::sleep(Duration::from_millis(100)).await;
            ws.send(Message::Text(
                serde_json::json!({"id": first["id"], "result": {"late": true}})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();

            let second = ws.next().await.unwrap().unwrap();
            let second: Value = match second {
                Message::Text(text) => serde_json::from_str(&text).unwrap(),
                other => panic!("expected second command, got {other:?}"),
            };
            ws.send(Message::Text(
                serde_json::json!({"id": second["id"], "result": {"current": true}})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        });

        let inner = CDPInner::connect(
            &format!("ws://127.0.0.1:{}", addr.port()),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        inner
            .set_command_timeout(Duration::from_millis(50))
            .unwrap();
        assert!(matches!(
            inner
                .send_raw("Test.late", serde_json::json!({}), None)
                .await,
            Err(CdpError::Timeout)
        ));
        wait_for_pending_len(&inner, 0).await;

        inner
            .set_command_timeout(Duration::from_millis(500))
            .unwrap();
        let response = inner
            .send_raw("Test.current", serde_json::json!({}), None)
            .await
            .unwrap();
        assert_eq!(response, serde_json::json!({"current": true}));
        wait_for_pending_len(&inner, 0).await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn command_timeout_preserves_the_full_duration() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            while ws.next().await.is_some() {}
        });
        let inner = CDPInner::connect(
            &format!("ws://127.0.0.1:{}", addr.port()),
            Duration::from_secs(2),
        )
        .await
        .unwrap();

        let precise = Duration::from_nanos(1);
        inner.set_command_timeout(precise).unwrap();
        assert_eq!(inner.command_timeout(), precise);

        assert!(matches!(
            inner.set_command_timeout(Duration::MAX),
            Err(CdpError::UnsupportedConfiguration(_))
        ));
        assert_eq!(inner.command_timeout(), precise);

        inner.close();
        inner.closed().await;
        server.await.unwrap();
    }
}

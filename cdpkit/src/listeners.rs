use crate::EventBuffer;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock, Weak};
use tokio::sync::mpsc::{self, Receiver, Sender, UnboundedReceiver, UnboundedSender};
use tracing::warn;

#[derive(Clone, Copy, PartialEq, Eq)]
struct ListenerId(u64);

pub(crate) struct ListenerRegistration {
    event_name: String,
    id: ListenerId,
    listeners: Weak<RwLock<EventListeners>>,
}

impl Drop for ListenerRegistration {
    fn drop(&mut self) {
        if let Some(listeners) = self.listeners.upgrade() {
            listeners
                .write()
                .unwrap_or_else(|error| {
                    warn!("EventListeners RwLock was poisoned, recovering");
                    error.into_inner()
                })
                .remove(&self.event_name, self.id);
        }
    }
}

pub(crate) enum EventReceiver {
    Unbounded(UnboundedReceiver<Arc<Value>>),
    Bounded {
        receiver: Receiver<Arc<Value>>,
        overflowed: Arc<AtomicBool>,
        capacity: usize,
    },
}

impl EventReceiver {
    pub(crate) async fn recv(&mut self) -> Option<Arc<Value>> {
        match self {
            Self::Unbounded(receiver) => receiver.recv().await,
            Self::Bounded { receiver, .. } => receiver.recv().await,
        }
    }

    pub(crate) fn overflowed(&self) -> bool {
        match self {
            Self::Unbounded(_) => false,
            Self::Bounded { overflowed, .. } => overflowed.load(Ordering::Acquire),
        }
    }

    pub(crate) fn capacity(&self) -> Option<usize> {
        match self {
            Self::Unbounded(_) => None,
            Self::Bounded { capacity, .. } => Some(*capacity),
        }
    }

    #[cfg(test)]
    fn try_recv(&mut self) -> Result<Arc<Value>, mpsc::error::TryRecvError> {
        match self {
            Self::Unbounded(receiver) => receiver.try_recv(),
            Self::Bounded { receiver, .. } => receiver.try_recv(),
        }
    }
}

enum ListenerSender {
    Unbounded(UnboundedSender<Arc<Value>>),
    Bounded {
        sender: Sender<Arc<Value>>,
        overflowed: Arc<AtomicBool>,
    },
}

struct Listener {
    id: ListenerId,
    session_id: Option<String>,
    sender: ListenerSender,
}

pub(crate) struct EventListeners {
    listeners: HashMap<String, Vec<Listener>>,
    next_id: u64,
}

impl EventListeners {
    pub fn new() -> Self {
        Self {
            listeners: HashMap::new(),
            next_id: 1,
        }
    }

    pub(crate) fn register(
        listeners: &Arc<RwLock<Self>>,
        event_name: &str,
        session_id: Option<String>,
        buffer: EventBuffer,
    ) -> (EventReceiver, ListenerRegistration) {
        let (receiver, id) = listeners
            .write()
            .unwrap_or_else(|error| {
                warn!("EventListeners RwLock was poisoned, recovering");
                error.into_inner()
            })
            .add_listener(event_name, session_id, buffer);
        let registration = ListenerRegistration {
            event_name: event_name.to_string(),
            id,
            listeners: Arc::downgrade(listeners),
        };

        (receiver, registration)
    }

    fn add_listener(
        &mut self,
        event_name: &str,
        session_id: Option<String>,
        buffer: EventBuffer,
    ) -> (EventReceiver, ListenerId) {
        let id = ListenerId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("event listener ID space exhausted");
        let (sender, receiver) = match buffer {
            EventBuffer::Unbounded => {
                let (sender, receiver) = mpsc::unbounded_channel();
                (
                    ListenerSender::Unbounded(sender),
                    EventReceiver::Unbounded(receiver),
                )
            }
            EventBuffer::Bounded(capacity) => {
                let (sender, receiver) = mpsc::channel(capacity.get());
                let overflowed = Arc::new(AtomicBool::new(false));
                (
                    ListenerSender::Bounded {
                        sender,
                        overflowed: Arc::clone(&overflowed),
                    },
                    EventReceiver::Bounded {
                        receiver,
                        overflowed,
                        capacity: capacity.get(),
                    },
                )
            }
        };

        self.listeners
            .entry(event_name.to_string())
            .or_default()
            .push(Listener {
                id,
                session_id,
                sender,
            });

        (receiver, id)
    }

    pub fn dispatch(&mut self, event_name: &str, session_id: Option<&str>, event: Arc<Value>) {
        let remove_event = if let Some(listeners) = self.listeners.get_mut(event_name) {
            listeners.retain(|listener| {
                let matches = match (&listener.session_id, session_id) {
                    (None, _) => true,
                    (Some(expected), Some(actual)) => expected == actual,
                    (Some(_), None) => false,
                };

                if !matches {
                    return true;
                }

                match &listener.sender {
                    ListenerSender::Unbounded(sender) => sender.send(event.clone()).is_ok(),
                    ListenerSender::Bounded { sender, overflowed } => {
                        match sender.try_send(event.clone()) {
                            Ok(()) => true,
                            Err(mpsc::error::TrySendError::Full(_)) => {
                                overflowed.store(true, Ordering::Release);
                                false
                            }
                            Err(mpsc::error::TrySendError::Closed(_)) => false,
                        }
                    }
                }
            });
            listeners.is_empty()
        } else {
            false
        };

        if remove_event {
            self.listeners.remove(event_name);
        }
    }

    fn remove(&mut self, event_name: &str, id: ListenerId) {
        let remove_event = if let Some(listeners) = self.listeners.get_mut(event_name) {
            listeners.retain(|listener| listener.id != id);
            listeners.is_empty()
        } else {
            false
        };

        if remove_event {
            self.listeners.remove(event_name);
        }
    }

    pub fn clear(&mut self) {
        self.listeners.clear();
    }

    #[cfg(test)]
    pub(crate) fn listener_count(&self, event_name: &str) -> usize {
        self.listeners.get(event_name).map_or(0, Vec::len)
    }

    #[cfg(test)]
    pub(crate) fn contains_event(&self, event_name: &str) -> bool {
        self.listeners.contains_key(event_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EventBuffer;
    use serde_json::json;
    use std::num::NonZeroUsize;

    #[test]
    fn event_buffer_defaults_to_unbounded() {
        assert_eq!(EventBuffer::default(), EventBuffer::Unbounded);
    }

    #[test]
    fn unbounded_listener_retains_burst() {
        let mut listeners = EventListeners::new();
        let (mut receiver, _) = listeners.add_listener("Test.event", None, EventBuffer::Unbounded);

        for value in 0..1024 {
            listeners.dispatch("Test.event", None, Arc::new(json!(value)));
        }

        for value in 0..1024 {
            assert_eq!(*receiver.try_recv().unwrap(), json!(value));
        }
        assert!(listeners.contains_event("Test.event"));
    }

    #[test]
    fn bounded_overflow_isolated_from_unbounded_listener() {
        let mut listeners = EventListeners::new();
        let (mut bounded, _) = listeners.add_listener(
            "Test.event",
            None,
            EventBuffer::Bounded(NonZeroUsize::new(1).unwrap()),
        );
        let (mut unbounded, _) = listeners.add_listener("Test.event", None, EventBuffer::Unbounded);

        listeners.dispatch("Test.event", None, Arc::new(json!(1)));
        listeners.dispatch("Test.event", None, Arc::new(json!(2)));

        assert_eq!(*bounded.try_recv().unwrap(), json!(1));
        assert!(bounded.overflowed());
        assert_eq!(*unbounded.try_recv().unwrap(), json!(1));
        assert_eq!(*unbounded.try_recv().unwrap(), json!(2));
        assert_eq!(listeners.listener_count("Test.event"), 1);
    }

    fn bounded(capacity: usize) -> EventBuffer {
        EventBuffer::Bounded(NonZeroUsize::new(capacity).unwrap())
    }

    #[test]
    fn dispatch_to_multiple_listeners() {
        let mut listeners = EventListeners::new();
        let (mut first, _) = listeners.add_listener("Test.event", None, bounded(2));
        let (mut second, _) = listeners.add_listener("Test.event", None, bounded(2));

        listeners.dispatch("Test.event", None, Arc::new(json!({"key": "value"})));

        assert_eq!(*first.try_recv().unwrap(), json!({"key": "value"}));
        assert_eq!(*second.try_recv().unwrap(), json!({"key": "value"}));
    }

    #[test]
    fn closed_listener_removed() {
        let mut listeners = EventListeners::new();
        let (mut active, _) = listeners.add_listener("Test.event", None, bounded(2));
        let (closed, _) = listeners.add_listener("Test.event", None, bounded(2));
        drop(closed);

        listeners.dispatch("Test.event", None, Arc::new(json!({"data": 1})));
        listeners.dispatch("Test.event", None, Arc::new(json!({"data": 2})));

        assert_eq!(*active.try_recv().unwrap(), json!({"data": 1}));
        assert_eq!(*active.try_recv().unwrap(), json!({"data": 2}));
        assert_eq!(listeners.listener_count("Test.event"), 1);
    }

    #[test]
    fn dispatch_to_nonexistent_event_is_noop() {
        let mut listeners = EventListeners::new();
        listeners.dispatch("NoSuchEvent", None, Arc::new(json!({})));
    }

    #[test]
    fn session_filter_only_matching() {
        let mut listeners = EventListeners::new();
        let (mut first, _) =
            listeners.add_listener("Test.event", Some("session-A".into()), bounded(2));
        let (mut second, _) =
            listeners.add_listener("Test.event", Some("session-B".into()), bounded(2));

        listeners.dispatch(
            "Test.event",
            Some("session-A"),
            Arc::new(json!({"target": "A"})),
        );

        assert_eq!(*first.try_recv().unwrap(), json!({"target": "A"}));
        assert!(second.try_recv().is_err());
    }

    #[test]
    fn none_session_listener_receives_all() {
        let mut listeners = EventListeners::new();
        let (mut receiver, _) = listeners.add_listener("Test.event", None, bounded(2));

        listeners.dispatch(
            "Test.event",
            Some("any-session"),
            Arc::new(json!({"value": 1})),
        );

        assert_eq!(*receiver.try_recv().unwrap(), json!({"value": 1}));
    }

    #[test]
    fn bounded_close_stream_removes_listener_on_overflow() {
        let mut listeners = EventListeners::new();
        let (mut receiver, _) = listeners.add_listener("Test.event", None, bounded(1));
        listeners.dispatch("Test.event", None, Arc::new(json!(1)));
        listeners.dispatch("Test.event", None, Arc::new(json!(2)));

        assert_eq!(*receiver.try_recv().unwrap(), json!(1));
        assert!(receiver.overflowed());
        assert!(!listeners.contains_event("Test.event"));
    }

    #[test]
    fn unregister_same_event_registrations_are_removed_individually() {
        let listeners = Arc::new(RwLock::new(EventListeners::new()));
        let (_first_receiver, first) =
            EventListeners::register(&listeners, "Test.event", None, bounded(1));
        let (_second_receiver, second) =
            EventListeners::register(&listeners, "Test.event", None, bounded(1));

        drop(first);
        assert_eq!(
            listeners
                .read()
                .unwrap_or_else(|error| error.into_inner())
                .listener_count("Test.event"),
            1
        );

        drop(second);
        assert!(!listeners
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .contains_event("Test.event"));
    }

    #[test]
    fn unregister_dropped_last_registration_removes_event_key() {
        let listeners = Arc::new(RwLock::new(EventListeners::new()));
        let (_receiver, registration) =
            EventListeners::register(&listeners, "Test.event", None, bounded(1));

        drop(registration);

        assert!(!listeners
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .contains_event("Test.event"));
    }

    #[test]
    fn unregister_session_listener_does_not_remove_another_session() {
        let listeners = Arc::new(RwLock::new(EventListeners::new()));
        let (_first_receiver, first) = EventListeners::register(
            &listeners,
            "Test.event",
            Some("session-A".into()),
            bounded(1),
        );
        let (_second_receiver, _second) = EventListeners::register(
            &listeners,
            "Test.event",
            Some("session-B".into()),
            bounded(1),
        );

        drop(first);

        let listeners = listeners.read().unwrap_or_else(|error| error.into_inner());
        let remaining = &listeners.listeners["Test.event"];
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].session_id.as_deref(), Some("session-B"));
    }

    #[test]
    fn unregister_after_overflow_is_idempotent() {
        let listeners = Arc::new(RwLock::new(EventListeners::new()));
        let (_receiver, registration) =
            EventListeners::register(&listeners, "Test.event", None, bounded(1));

        {
            let mut listeners = listeners.write().unwrap_or_else(|error| error.into_inner());
            listeners.dispatch("Test.event", None, Arc::new(json!(1)));
            listeners.dispatch("Test.event", None, Arc::new(json!(2)));
            assert!(!listeners.contains_event("Test.event"));
        }

        drop(registration);
        assert!(!listeners
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .contains_event("Test.event"));
    }

    #[test]
    fn unregister_after_connection_clear_is_idempotent() {
        let listeners = Arc::new(RwLock::new(EventListeners::new()));
        let (_receiver, registration) =
            EventListeners::register(&listeners, "Test.event", None, bounded(1));

        listeners
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
        drop(registration);
        listeners
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .clear();

        assert!(!listeners
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .contains_event("Test.event"));
    }
}

use crate::{CdpError, RawEvent};
use std::sync::Arc;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

#[derive(Debug, Clone, PartialEq, Eq)]
enum EventPattern {
    All,
    Exact(Arc<str>),
    Prefix(Arc<str>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EventPatterns(Vec<EventPattern>);

impl EventPatterns {
    pub(crate) fn parse<I, S>(patterns: I) -> Result<Self, CdpError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut compiled = Vec::new();
        for pattern in patterns {
            let pattern = pattern.as_ref();
            let wildcard_count = pattern.bytes().filter(|byte| *byte == b'*').count();
            let compiled_pattern = match wildcard_count {
                0 if !pattern.is_empty()
                    && !pattern
                        .bytes()
                        .any(|byte| matches!(byte, b'?' | b'[' | b']')) =>
                {
                    EventPattern::Exact(Arc::from(pattern))
                }
                1 if pattern == "*" => EventPattern::All,
                1 if pattern.ends_with('*')
                    && pattern.len() > 1
                    && !pattern[..pattern.len() - 1]
                        .bytes()
                        .any(|byte| matches!(byte, b'?' | b'[' | b']')) =>
                {
                    EventPattern::Prefix(Arc::from(&pattern[..pattern.len() - 1]))
                }
                _ => return Err(CdpError::InvalidEventPattern(pattern.to_string())),
            };
            if !compiled.contains(&compiled_pattern) {
                compiled.push(compiled_pattern);
            }
        }

        if compiled.is_empty() {
            return Err(CdpError::InvalidEventPattern(
                "at least one event pattern is required".to_string(),
            ));
        }
        Ok(Self(compiled))
    }

    fn matches(&self, method: &str) -> bool {
        self.0.iter().any(|pattern| match pattern {
            EventPattern::All => true,
            EventPattern::Exact(exact) => exact.as_ref() == method,
            EventPattern::Prefix(prefix) => method.starts_with(prefix.as_ref()),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ListenerId(u64);

struct Listener {
    id: ListenerId,
    patterns: EventPatterns,
    session_id: Option<Arc<str>>,
    sender: UnboundedSender<Arc<RawEvent>>,
}

pub(crate) struct EventListeners {
    listeners: Vec<Listener>,
    next_id: u64,
}

impl EventListeners {
    pub(crate) fn new() -> Self {
        Self {
            listeners: Vec::new(),
            next_id: 1,
        }
    }

    pub(crate) fn add(
        &mut self,
        patterns: EventPatterns,
        session_id: Option<Arc<str>>,
    ) -> (UnboundedReceiver<Arc<RawEvent>>, ListenerId) {
        let id = ListenerId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("event listener ID space exhausted");
        let (sender, receiver) = mpsc::unbounded_channel();
        self.listeners.push(Listener {
            id,
            patterns,
            session_id,
            sender,
        });
        (receiver, id)
    }

    pub(crate) fn dispatch(&mut self, event: RawEvent) {
        let event = Arc::new(event);
        self.listeners.retain(|listener| {
            let scope_matches = match (&listener.session_id, &event.session_id) {
                (None, _) => true,
                (Some(expected), Some(actual)) => expected == actual,
                (Some(_), None) => false,
            };
            if !scope_matches || !listener.patterns.matches(&event.method) {
                return true;
            }
            listener.sender.send(Arc::clone(&event)).is_ok()
        });
    }

    pub(crate) fn remove(&mut self, id: ListenerId) {
        self.listeners.retain(|listener| listener.id != id);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.listeners.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn patterns_accept_exact_prefix_and_all() {
        let patterns =
            EventPatterns::parse(["Network.requestWillBeSent", "Network.response*", "*"]).unwrap();
        assert!(patterns.matches("Network.requestWillBeSent"));
        assert!(patterns.matches("Network.responseReceived"));
        assert!(patterns.matches("Page.loadEventFired"));
    }

    #[test]
    fn patterns_reject_invalid_wildcards_and_empty_sets() {
        for patterns in [
            vec![],
            vec![""],
            vec!["Network.*.ExtraInfo"],
            vec!["Network**"],
            vec!["*Network"],
            vec!["Network.request?"],
        ] {
            assert!(EventPatterns::parse(patterns).is_err());
        }
    }

    #[test]
    fn fans_out_and_overlapping_patterns_deliver_once() {
        let mut listeners = EventListeners::new();
        let (mut first, _) = listeners.add(
            EventPatterns::parse(["Network.*", "Network.request*"]).unwrap(),
            None,
        );
        let (mut second, _) = listeners.add(
            EventPatterns::parse(["Network.requestWillBeSent"]).unwrap(),
            None,
        );
        listeners.dispatch(RawEvent::new(
            "Network.requestWillBeSent",
            Some("session-A"),
            json!({"requestId": "1"}),
        ));

        assert_eq!(
            first.try_recv().unwrap().method.as_ref(),
            "Network.requestWillBeSent"
        );
        assert!(first.try_recv().is_err());
        assert_eq!(
            second.try_recv().unwrap().method.as_ref(),
            "Network.requestWillBeSent"
        );
    }

    #[test]
    fn session_scope_is_exact_while_connection_scope_receives_all_sessions() {
        let mut listeners = EventListeners::new();
        let (mut connection, _) = listeners.add(EventPatterns::parse(["Test.*"]).unwrap(), None);
        let (mut session_a, _) = listeners.add(
            EventPatterns::parse(["Test.*"]).unwrap(),
            Some(Arc::from("session-A")),
        );
        listeners.dispatch(RawEvent::new(
            "Test.event",
            Some("session-B"),
            json!({"value": 1}),
        ));

        assert_eq!(
            connection.try_recv().unwrap().session_id.as_deref(),
            Some("session-B")
        );
        assert!(session_a.try_recv().is_err());
    }

    #[test]
    fn unbounded_listener_retains_burst_and_removal_is_isolated() {
        let mut listeners = EventListeners::new();
        let patterns = EventPatterns::parse(["Test.event"]).unwrap();
        let (mut first, first_id) = listeners.add(patterns.clone(), None);
        let (mut second, _) = listeners.add(patterns, None);
        listeners.remove(first_id);

        for value in 0..1024 {
            listeners.dispatch(RawEvent::new("Test.event", None::<&str>, json!(value)));
        }
        assert!(first.try_recv().is_err());
        for value in 0..1024 {
            assert_eq!(*second.try_recv().unwrap().params, json!(value));
        }
    }
}

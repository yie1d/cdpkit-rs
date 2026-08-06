use cdpkit::{target, CdpError, CloseReason, EventBuffer, Method, Sender, CDP};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message;

async fn start_mock_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                let (mut write, mut read) = ws.split();

                use futures::SinkExt;
                while let Some(Ok(msg)) = read.next().await {
                    if let Message::Text(text) = msg {
                        if let Ok(val) = serde_json::from_str::<Value>(&text) {
                            if let Some(id) = val.get("id").and_then(|v| v.as_u64()) {
                                let method =
                                    val.get("method").and_then(|v| v.as_str()).unwrap_or("");

                                let result = match method {
                                    "Test.echo" => {
                                        val.get("params").cloned().unwrap_or(Value::Null)
                                    }
                                    "Test.error" => {
                                        let resp = json!({
                                            "id": id,
                                            "error": {
                                                "code": -32000,
                                                "message": "test error",
                                                "data": {"reason": "details"}
                                            }
                                        });
                                        let _ = write
                                            .send(Message::Text(resp.to_string().into()))
                                            .await;
                                        continue;
                                    }
                                    _ => json!({}),
                                };

                                let resp = json!({"id": id, "result": result});
                                let _ = write.send(Message::Text(resp.to_string().into())).await;
                            }
                        }
                    } else if let Message::Close(_) = msg {
                        break;
                    }
                }
            });
        }
    });

    (addr, handle)
}

async fn start_controlled_client_close_server() -> (
    SocketAddr,
    oneshot::Receiver<()>,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (close_seen_tx, close_seen_rx) = oneshot::channel();
    let (finish_tx, mut finish_rx) = oneshot::channel();

    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, mut read) = ws.split();

        use futures::SinkExt;

        let mut close_seen_tx = Some(close_seen_tx);
        while let Some(Ok(msg)) = read.next().await {
            match msg {
                Message::Text(text) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&text) {
                        if let Some(id) = val.get("id").and_then(|v| v.as_u64()) {
                            let resp = json!({"id": id, "result": {}});
                            let _ = write.send(Message::Text(resp.to_string().into())).await;
                        }
                    }
                }
                Message::Close(frame) => {
                    if let Some(tx) = close_seen_tx.take() {
                        let _ = tx.send(());
                    }
                    let _ = (&mut finish_rx).await;
                    let _ = write.send(Message::Close(frame)).await;
                    break;
                }
                _ => {}
            }
        }
    });

    (addr, close_seen_rx, finish_tx, handle)
}

async fn start_close_ack_withholding_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (_write, mut read) = ws.split();

        while let Some(Ok(message)) = read.next().await {
            if matches!(message, Message::Close(_)) {
                tokio::time::sleep(Duration::from_secs(3)).await;
                break;
            }
        }
    });

    (addr, handle)
}

async fn start_shutdown_observing_server(
) -> (String, oneshot::Receiver<()>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (peer_closed_tx, peer_closed_rx) = oneshot::channel();

    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();

        use futures::SinkExt;
        while let Some(message) = ws.next().await {
            match message {
                Ok(Message::Close(frame)) => {
                    let _ = ws.send(Message::Close(frame)).await;
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }

        let _ = peer_closed_tx.send(());
    });

    (
        format!("ws://127.0.0.1:{}", addr.port()),
        peer_closed_rx,
        handle,
    )
}

async fn start_controlled_remote_close_server(
) -> (SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (trigger_tx, trigger_rx) = oneshot::channel();

    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, _read) = ws.split();

        use futures::SinkExt;

        let _ = trigger_rx.await;
        let _ = write.send(Message::Close(None)).await;
    });

    (addr, trigger_tx, handle)
}

async fn start_recording_server() -> (
    SocketAddr,
    oneshot::Receiver<Value>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (message_tx, message_rx) = oneshot::channel();

    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, mut read) = ws.split();

        use futures::SinkExt;

        let mut message_tx = Some(message_tx);
        while let Some(Ok(msg)) = read.next().await {
            match msg {
                Message::Text(text) => {
                    let value: Value = serde_json::from_str(&text).unwrap();
                    if let Some(tx) = message_tx.take() {
                        let _ = tx.send(value.clone());
                    }
                    let id = value.get("id").and_then(|v| v.as_u64()).unwrap();
                    let resp = json!({"id": id, "result": {}});
                    let _ = write.send(Message::Text(resp.to_string().into())).await;
                }
                Message::Close(frame) => {
                    let _ = write.send(Message::Close(frame)).await;
                    break;
                }
                _ => {}
            }
        }
    });

    (addr, message_rx, handle)
}

async fn start_malformed_response_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let _ = ws.next().await.unwrap().unwrap();
        use futures::SinkExt;
        ws.send(Message::Text("{not-json".into())).await.unwrap();
    });
    (addr, handle)
}

async fn start_invalid_envelope_server(
    response: Value,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let request = ws.next().await.unwrap().unwrap();
        let request: Value = match request {
            Message::Text(text) => serde_json::from_str(&text).unwrap(),
            other => panic!("expected command text, got {other:?}"),
        };
        let id = request.get("id").and_then(Value::as_u64).unwrap();
        let response = match response {
            Value::Object(mut object) => {
                if object.remove("$requestId").is_some() {
                    object.insert("id".into(), json!(id));
                }
                Value::Object(object)
            }
            response => response,
        };
        use futures::SinkExt;
        ws.send(Message::Text(response.to_string().into()))
            .await
            .unwrap();
    });
    (addr, handle)
}

async fn assert_invalid_envelope(response: Value) {
    let (addr, server) = start_invalid_envelope_server(response).await;
    let cdp = CDP::connect_ws(&format!("ws://127.0.0.1:{}", addr.port()))
        .await
        .unwrap();
    cdp.set_command_timeout(Duration::from_secs(5)).unwrap();

    let error = tokio::time::timeout(
        Duration::from_millis(500),
        cdp.send_raw("Test.invalidEnvelope", json!({})),
    )
    .await
    .expect("invalid envelope left the command pending")
    .unwrap_err();

    assert!(matches!(error, CdpError::InvalidProtocolMessage(_)));
    cdp.closed().await;
    server.await.unwrap();
}

#[derive(Debug, Clone, Serialize)]
struct TestEcho {
    value: String,
}

impl Method for TestEcho {
    type Response = TestEchoResponse;
    const METHOD: &'static str = "Test.echo";
}

impl TestEcho {
    async fn send(self, target: &(impl Sender + Sync)) -> Result<TestEchoResponse, CdpError> {
        target.send_cmd(self).await
    }
}

#[derive(Debug, Deserialize, PartialEq)]
struct TestEchoResponse {
    value: String,
}

#[derive(Debug, Serialize)]
struct TestError {}

impl Method for TestError {
    type Response = Value;
    const METHOD: &'static str = "Test.error";
}

impl TestError {
    async fn send(self, target: &(impl Sender + Sync)) -> Result<Value, CdpError> {
        target.send_cmd(self).await
    }
}

#[tokio::test]
async fn connect_and_send_command() {
    let (addr, _server) = start_mock_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());

    let cdp = CDP::connect_ws(&url).await.unwrap();
    let resp = TestEcho {
        value: "hello".into(),
    }
    .send(&cdp)
    .await
    .unwrap();

    assert_eq!(
        resp,
        TestEchoResponse {
            value: "hello".into()
        }
    );
}

#[tokio::test]
async fn send_raw_command() {
    let (addr, _server) = start_mock_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());

    let cdp = CDP::connect_ws(&url).await.unwrap();
    let resp = cdp
        .send_raw("Test.echo", json!({"value": "raw"}))
        .await
        .unwrap();

    assert_eq!(resp.get("value").and_then(|v| v.as_str()), Some("raw"));
}

#[tokio::test]
async fn protocol_error_returned() {
    let (addr, _server) = start_mock_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());

    let cdp = CDP::connect_ws(&url).await.unwrap();
    let err = TestError {}.send(&cdp).await.unwrap_err();

    match err {
        CdpError::Protocol {
            code,
            message,
            data,
        } => {
            assert_eq!(code, -32000);
            assert_eq!(message, "test error");
            assert_eq!(data, Some(json!({"reason": "details"})));
        }
        other => panic!("Expected Protocol error, got: {:?}", other),
    }
}

#[tokio::test]
async fn malformed_response_fails_pending_command_without_waiting_for_timeout() {
    let (addr, server) = start_malformed_response_server().await;
    let cdp = CDP::connect_ws(&format!("ws://127.0.0.1:{}", addr.port()))
        .await
        .unwrap();
    cdp.set_command_timeout(Duration::from_secs(5)).unwrap();

    let error = tokio::time::timeout(
        Duration::from_millis(500),
        cdp.send_raw("Test.malformed", json!({})),
    )
    .await
    .expect("malformed response was converted into a command timeout")
    .unwrap_err();

    assert!(matches!(error, CdpError::InvalidProtocolMessage(_)));
    cdp.closed().await;
    server.await.unwrap();
}

#[tokio::test]
async fn structurally_invalid_messages_fail_pending_commands_immediately() {
    for response in [
        json!({"$requestId": true}),
        json!({
            "$requestId": true,
            "result": {},
            "error": {"code": -1, "message": "bad"}
        }),
        json!({
            "$requestId": true,
            "error": {"code": "bad", "message": 7}
        }),
        json!({"method": 7, "params": {}}),
        json!({"method": "Test.event", "result": {}}),
        json!({"method": "Test.event", "sessionId": 7, "params": {}}),
        json!({}),
    ] {
        assert_invalid_envelope(response).await;
    }
}

#[tokio::test]
async fn secure_websocket_urls_are_rejected_before_network_io() {
    let error = match CDP::connect_ws("wss://127.0.0.1:9/devtools/browser/test").await {
        Ok(_) => panic!("wss:// unexpectedly connected"),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        CdpError::UnsupportedWebSocketScheme(ref scheme) if scheme == "wss"
    ));
    assert!(error.is_connection_failed());
}

#[tokio::test]
async fn close_marks_connection_closed() {
    let (addr, _server) = start_mock_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());

    let cdp = CDP::connect_ws(&url).await.unwrap();
    assert!(!cdp.is_closed());

    cdp.close();
    assert!(cdp.is_closed());

    let err = TestEcho {
        value: "fail".into(),
    }
    .send(&cdp)
    .await
    .unwrap_err();
    assert!(matches!(err, CdpError::ConnectionClosed));
}

#[tokio::test]
async fn close_is_synchronous_and_idempotent() {
    let (addr, close_seen_rx, finish_tx, server) = start_controlled_client_close_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();

    fn assert_synchronous(_: ()) {}

    let first_close: () = cdp.close();
    let second_close: () = cdp.close();
    assert_synchronous(first_close);
    assert_synchronous(second_close);
    assert!(cdp.is_closed());

    close_seen_rx.await.unwrap();
    finish_tx.send(()).unwrap();
    cdp.closed().await;
    server.await.unwrap();
}

#[tokio::test]
async fn close_completes_when_peer_withholds_ack() {
    let (addr, server) = start_close_ack_withholding_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();

    let started = tokio::time::Instant::now();
    cdp.close();
    tokio::time::timeout(Duration::from_millis(1500), cdp.closed())
        .await
        .expect("shutdown exceeded the Close acknowledgement ceiling");

    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(cdp.close_reason(), Some(CloseReason::Normal));
    server.abort();
}

#[tokio::test]
async fn dropping_last_cdp_handle_stops_connection() {
    let (url, peer_closed, server) = start_shutdown_observing_server().await;
    let cdp = CDP::connect_ws(&url).await.unwrap();

    drop(cdp);

    tokio::time::timeout(Duration::from_secs(2), peer_closed)
        .await
        .expect("last handle did not close the transport")
        .unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn dropping_one_clone_keeps_connection_alive() {
    let (url, mut peer_closed, server) = start_shutdown_observing_server().await;
    let cdp = CDP::connect_ws(&url).await.unwrap();
    let remaining = cdp.clone();

    drop(cdp);

    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut peer_closed)
            .await
            .is_err(),
        "dropping one clone closed the transport"
    );

    drop(remaining);
    tokio::time::timeout(Duration::from_secs(2), peer_closed)
        .await
        .expect("last clone did not close the transport")
        .unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn owned_session_retains_connection_until_dropped() {
    let (url, mut peer_closed, server) = start_shutdown_observing_server().await;
    let cdp = CDP::connect_ws(&url).await.unwrap();
    let owned_session = cdp.owned_session("owned-123");

    drop(cdp);

    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut peer_closed)
            .await
            .is_err(),
        "dropping CDP closed the transport retained by OwnedSession"
    );

    drop(owned_session);
    tokio::time::timeout(Duration::from_secs(2), peer_closed)
        .await
        .expect("dropping the final OwnedSession did not close the transport")
        .unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn clone_shares_connection() {
    let (addr, _server) = start_mock_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());

    let cdp = CDP::connect_ws(&url).await.unwrap();
    let cdp2 = cdp.clone();

    let resp = TestEcho {
        value: "cloned".into(),
    }
    .send(&cdp2)
    .await
    .unwrap();
    assert_eq!(
        resp,
        TestEchoResponse {
            value: "cloned".into()
        }
    );

    cdp.close();
    assert!(cdp2.is_closed());
}

#[tokio::test]
async fn event_stream_receives_events() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, mut read) = ws.split();

        use futures::SinkExt;
        // Wait for any message then push an event
        if let Some(Ok(Message::Text(text))) = read.next().await {
            let val: Value = serde_json::from_str(&text).unwrap();
            let id = val.get("id").and_then(|v| v.as_u64()).unwrap();

            let event = json!({
                "method": "Test.event",
                "params": {"data": "event_payload"}
            });
            let _ = write.send(Message::Text(event.to_string().into())).await;

            // Respond to the command
            let resp = json!({"id": id, "result": {}});
            let _ = write.send(Message::Text(resp.to_string().into())).await;
        }
    });

    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();

    #[derive(Debug, Deserialize)]
    struct TestEvent {
        data: String,
    }

    let mut events = cdp.event_stream::<TestEvent>(
        "Test.event",
        EventBuffer::Bounded(NonZeroUsize::new(8).unwrap()),
    );

    // Send a command to trigger the server to push an event
    let _ = cdp.send_raw("Trigger.event", json!({})).await;

    let event = tokio::time::timeout(Duration::from_secs(2), events.next())
        .await
        .expect("timeout waiting for event")
        .expect("stream ended")
        .expect("event error");

    assert_eq!(event.data, "event_payload");
}

#[tokio::test]
async fn event_stream_uses_explicit_result_bearing_buffer() {
    let (addr, _server) = start_mock_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();
    let events = cdp.event_stream::<Value>("Test.event", EventBuffer::Unbounded);

    fn assert_result_stream(_: &impl futures::Stream<Item = Result<Value, CdpError>>) {}
    assert_result_stream(&events);
}

#[tokio::test]
async fn connection_drop_drains_pending() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, mut read) = ws.split();

        use futures::SinkExt;
        // Accept connection, read one message, then close without responding
        let _ = read.next().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = write.send(Message::Close(None)).await;
    });

    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();

    let err = tokio::time::timeout(
        Duration::from_secs(3),
        TestEcho {
            value: "pending".into(),
        }
        .send(&cdp),
    )
    .await
    .expect("should not timeout")
    .unwrap_err();

    assert!(matches!(err, CdpError::ConnectionClosed));
}

#[tokio::test]
async fn session_wrapper_sends_with_session_id() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, mut read) = ws.split();

        use futures::SinkExt;
        while let Some(Ok(msg)) = read.next().await {
            if let Message::Text(text) = msg {
                if let Ok(val) = serde_json::from_str::<Value>(&text) {
                    let id = val.get("id").and_then(|v| v.as_u64()).unwrap();
                    let session_id = val.get("sessionId").and_then(|v| v.as_str()).unwrap_or("");
                    let resp = json!({"id": id, "result": {"session": session_id}});
                    let _ = write.send(Message::Text(resp.to_string().into())).await;
                }
            }
        }
    });

    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();
    let session = cdp.session("my-session-123");

    let resp = session.send_raw("Test.echo", json!({})).await.unwrap();

    assert_eq!(
        resp.get("session").and_then(|v| v.as_str()),
        Some("my-session-123")
    );
}

#[tokio::test]
async fn concurrent_commands() {
    let (addr, _server) = start_mock_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();

    let mut handles = Vec::new();
    for i in 0..10 {
        let cdp = cdp.clone();
        handles.push(tokio::spawn(async move {
            let resp = TestEcho {
                value: format!("msg-{}", i),
            }
            .send(&cdp)
            .await
            .unwrap();
            resp
        }));
    }

    let mut results: Vec<String> = Vec::new();
    for h in handles {
        let resp = h.await.unwrap();
        results.push(resp.value);
    }
    results.sort();

    let mut expected: Vec<String> = (0..10).map(|i| format!("msg-{}", i)).collect();
    expected.sort();
    assert_eq!(results, expected);
}

#[tokio::test]
async fn event_stream_keeps_running_after_decode_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, mut read) = ws.split();

        use futures::SinkExt;
        if let Some(Ok(Message::Text(text))) = read.next().await {
            let val: Value = serde_json::from_str(&text).unwrap();
            let id = val.get("id").and_then(|v| v.as_u64()).unwrap();

            // Send a malformed event (missing required field)
            let bad_event = json!({"method": "Test.event", "params": {"wrong_field": 123}});
            let _ = write
                .send(Message::Text(bad_event.to_string().into()))
                .await;

            // Send a valid event
            let good_event = json!({"method": "Test.event", "params": {"data": "valid"}});
            let _ = write
                .send(Message::Text(good_event.to_string().into()))
                .await;

            // Respond to the command
            let resp = json!({"id": id, "result": {}});
            let _ = write.send(Message::Text(resp.to_string().into())).await;
        }
    });

    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();

    #[derive(Debug, Deserialize)]
    struct TestEvent {
        data: String,
    }

    let mut events = cdp.event_stream::<TestEvent>(
        "Test.event",
        EventBuffer::Bounded(NonZeroUsize::new(2).unwrap()),
    );

    let _ = cdp.send_raw("Trigger", json!({})).await;

    let error = tokio::time::timeout(Duration::from_secs(2), events.next())
        .await
        .expect("timeout")
        .expect("stream ended")
        .expect_err("decode error should be visible");
    assert!(matches!(error, CdpError::Serialization(_)));

    let event = tokio::time::timeout(Duration::from_secs(2), events.next())
        .await
        .expect("timeout")
        .expect("stream ended")
        .expect("valid event should follow the decode error");
    assert_eq!(event.data, "valid");
}

#[tokio::test]
async fn unbounded_event_stream_retains_burst() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, mut read) = ws.split();

        use futures::SinkExt;
        if let Some(Ok(Message::Text(text))) = read.next().await {
            let val: Value = serde_json::from_str(&text).unwrap();
            let id = val.get("id").and_then(|v| v.as_u64()).unwrap();

            for payload in ["first", "second", "third"] {
                let event = json!({"method": "Test.event", "params": {"data": payload}});
                let _ = write.send(Message::Text(event.to_string().into())).await;
            }

            let resp = json!({"id": id, "result": {}});
            let _ = write.send(Message::Text(resp.to_string().into())).await;
        }
    });

    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();

    #[derive(Debug, Deserialize)]
    struct TestEvent {
        data: String,
    }

    let mut events = cdp.event_stream::<TestEvent>("Test.event", EventBuffer::Unbounded);

    let _ = cdp.send_raw("Trigger", json!({})).await;

    for expected in ["first", "second", "third"] {
        let event = tokio::time::timeout(Duration::from_secs(2), events.next())
            .await
            .expect("timeout")
            .expect("stream ended")
            .expect("event error");
        assert_eq!(event.data, expected);
    }
}

#[tokio::test]
async fn bounded_event_stream_close_stream_on_overflow() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, mut read) = ws.split();

        use futures::SinkExt;
        if let Some(Ok(Message::Text(text))) = read.next().await {
            let val: Value = serde_json::from_str(&text).unwrap();
            let id = val.get("id").and_then(|v| v.as_u64()).unwrap();

            for payload in ["first", "overflow"] {
                let event = json!({"method": "Test.event", "params": {"data": payload}});
                let _ = write.send(Message::Text(event.to_string().into())).await;
            }

            let resp = json!({"id": id, "result": {}});
            let _ = write.send(Message::Text(resp.to_string().into())).await;
        }
    });

    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();

    #[derive(Debug, Deserialize)]
    struct TestEvent {
        data: String,
    }

    let mut events = cdp.event_stream::<TestEvent>(
        "Test.event",
        EventBuffer::Bounded(NonZeroUsize::new(1).unwrap()),
    );

    let _ = cdp.send_raw("Trigger", json!({})).await;

    let first = tokio::time::timeout(Duration::from_secs(2), events.next())
        .await
        .expect("timeout")
        .expect("stream ended")
        .expect("event error");
    assert_eq!(first.data, "first");

    let overflow = tokio::time::timeout(Duration::from_secs(2), events.next())
        .await
        .expect("timeout")
        .expect("stream ended before overflow error")
        .expect_err("overflow should be surfaced as an error");
    assert!(matches!(
        overflow,
        CdpError::EventStreamOverflow {
            ref event,
            capacity: 1,
        } if event == "Test.event"
    ));

    let end = tokio::time::timeout(Duration::from_secs(2), events.next())
        .await
        .expect("timeout");
    assert!(end.is_none(), "stream should end after the overflow error");
}

#[tokio::test]
async fn attach_to_target_rejects_flatten_false_before_sending() {
    let (addr, first_message_rx, _server) = start_recording_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();

    let err = target::methods::AttachToTarget::new("target-1".to_string())
        .with_flatten(false)
        .send(&cdp)
        .await
        .unwrap_err();

    assert!(matches!(err, CdpError::UnsupportedConfiguration(_)));
    assert!(
        tokio::time::timeout(Duration::from_millis(200), first_message_rx)
            .await
            .is_err(),
        "unsupported flatten=false should fail before any wire message is sent"
    );
}

#[tokio::test]
async fn set_auto_attach_rejects_flatten_false_before_sending() {
    let (addr, first_message_rx, _server) = start_recording_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();

    let err = target::methods::SetAutoAttach::new(true, false)
        .with_flatten(false)
        .send(&cdp)
        .await
        .unwrap_err();

    assert!(matches!(err, CdpError::UnsupportedConfiguration(_)));
    assert!(
        tokio::time::timeout(Duration::from_millis(200), first_message_rx)
            .await
            .is_err(),
        "unsupported flatten=false should fail before any wire message is sent"
    );
}

#[tokio::test]
async fn discover_ws_url_integration() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    // Mock HTTP server that returns /json/version
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 1024];
        let _ = stream.read(&mut buf).await.unwrap();

        let ws_url = format!("ws://127.0.0.1:{}/devtools/browser/fake-id", port);
        let body = json!({"webSocketDebuggerUrl": ws_url}).to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    });

    // Mock WebSocket server on the same port won't work, so just test that
    // connect() correctly parses the HTTP response and attempts WebSocket connection.
    // The WebSocket connection will fail, but we verify the HTTP parsing works.
    let result = CDP::connect(&format!("localhost:{}", port)).await;

    // Should fail at WebSocket stage (not HTTP parsing stage)
    match result {
        Err(CdpError::WebSocket(_)) => {} // expected: HTTP worked, WS handshake failed
        Err(CdpError::HandshakeTimeout) => {} // Also acceptable: WS handshake timed out
        Err(CdpError::Io(_)) => {}        // Also acceptable: connection refused on WS attempt
        Ok(_) => panic!("Should not succeed without a real WebSocket server"),
        Err(e) => panic!("Unexpected error type: {:?}", e),
    }
}

#[tokio::test]
async fn discovery_rejects_ambiguous_or_unsupported_inputs() {
    for input in [
        "localhost",
        "ws://localhost:9222/devtools/browser/example",
        "wss://localhost:9222/devtools/browser/example",
        "https://localhost:9222",
        "localhost:9222/json/version",
        "ftp://localhost:9222",
    ] {
        let err = match CDP::connect(input).await {
            Ok(_) => panic!("expected discovery input {input} to be rejected"),
            Err(err) => err,
        };
        assert!(
            matches!(err, CdpError::InvalidDiscoveryInput(_)),
            "expected InvalidDiscoveryInput for {input}, got {err:?}"
        );
    }
}

#[tokio::test]
async fn discovery_requests_exact_json_version_endpoint() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (request_tx, request_rx) = oneshot::channel();

    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 1024];
        let n = stream.read(&mut buf).await.unwrap();
        request_tx
            .send(String::from_utf8_lossy(&buf[..n]).to_string())
            .unwrap();

        let body = json!({"webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/browser/fake-id")}).to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    });

    let err = match CDP::connect(&format!("http://127.0.0.1:{port}")).await {
        Ok(_) => panic!("expected connect() to fail at the WebSocket stage"),
        Err(err) => err,
    };
    assert!(
        matches!(
            err,
            CdpError::Io(_) | CdpError::WebSocket(_) | CdpError::HandshakeTimeout
        ),
        "HTTP discovery should succeed before the WebSocket stage, got {err:?}"
    );

    let request = request_rx.await.unwrap();
    assert!(
        request.starts_with("GET /json/version HTTP/1.1\r\n"),
        "discovery should request /json/version exactly, got: {request:?}"
    );
}

#[tokio::test]
async fn owned_session_across_spawn() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, mut read) = ws.split();

        use futures::SinkExt;
        while let Some(Ok(msg)) = read.next().await {
            if let Message::Text(text) = msg {
                if let Ok(val) = serde_json::from_str::<Value>(&text) {
                    let id = val.get("id").and_then(|v| v.as_u64()).unwrap();
                    let session_id = val.get("sessionId").and_then(|v| v.as_str()).unwrap_or("");
                    let resp = json!({"id": id, "result": {"session": session_id}});
                    let _ = write.send(Message::Text(resp.to_string().into())).await;
                }
            }
        }
    });

    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();
    let owned = cdp.owned_session("owned-123");

    let handle = tokio::spawn(async move { owned.send_raw("Test.echo", json!({})).await.unwrap() });

    let resp = handle.await.unwrap();
    assert_eq!(
        resp.get("session").and_then(|v| v.as_str()),
        Some("owned-123")
    );
}

#[tokio::test]
async fn session_event_stream_filters_by_session_id() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut write, mut read) = ws.split();

        use futures::SinkExt;
        if let Some(Ok(Message::Text(text))) = read.next().await {
            let val: Value = serde_json::from_str(&text).unwrap();
            let id = val.get("id").and_then(|v| v.as_u64()).unwrap();

            let event_a = json!({
                "method": "Test.event",
                "sessionId": "session-A",
                "params": {"data": "for-A"}
            });
            let _ = write.send(Message::Text(event_a.to_string().into())).await;

            let event_b = json!({
                "method": "Test.event",
                "sessionId": "session-B",
                "params": {"data": "for-B"}
            });
            let _ = write.send(Message::Text(event_b.to_string().into())).await;

            let event_a2 = json!({
                "method": "Test.event",
                "sessionId": "session-A",
                "params": {"data": "for-A-again"}
            });
            let _ = write.send(Message::Text(event_a2.to_string().into())).await;

            let resp = json!({"id": id, "result": {}});
            let _ = write.send(Message::Text(resp.to_string().into())).await;
        }
    });

    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();
    let session_a = cdp.session("session-A");

    #[derive(Debug, Deserialize)]
    struct SessionEvent {
        data: String,
    }

    let mut events = session_a.event_stream::<SessionEvent>(
        "Test.event",
        EventBuffer::Bounded(NonZeroUsize::new(8).unwrap()),
    );

    let _ = cdp.send_raw("Trigger", json!({})).await;

    let event1 = tokio::time::timeout(Duration::from_secs(2), events.next())
        .await
        .expect("timeout")
        .expect("stream ended")
        .expect("event error");
    assert_eq!(event1.data, "for-A");

    let event2 = tokio::time::timeout(Duration::from_secs(2), events.next())
        .await
        .expect("timeout")
        .expect("stream ended")
        .expect("event error");
    assert_eq!(event2.data, "for-A-again");
}

#[tokio::test]
async fn connect_timeout_triggers() {
    // Bind a TCP listener but never perform WebSocket upgrade — the client
    // should time out waiting for the handshake to complete.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // Accept TCP but do nothing (no WS upgrade, no data)
    tokio::spawn(async move {
        let (_stream, _) = listener.accept().await.unwrap();
        // Hold the connection open without sending anything
        tokio::time::sleep(Duration::from_secs(60)).await;
    });

    let url = format!("ws://127.0.0.1:{}", addr.port());
    let result = CDP::connect_ws_with_timeout(&url, Duration::from_millis(500)).await;

    match result {
        Err(CdpError::HandshakeTimeout) => {} // expected: WS handshake timed out
        Ok(_) => panic!("Expected connection to time out, but it succeeded"),
        Err(e) => panic!("Expected HandshakeTimeout, got: {:?}", e),
    }
}

#[tokio::test]
async fn command_timeout_triggers() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // Server accepts connection but never responds to commands
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (_write, mut read) = ws.split();
        // Read messages but never respond
        while let Some(Ok(_)) = read.next().await {}
    });

    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();

    // Set a very short timeout
    cdp.set_command_timeout(Duration::from_millis(100)).unwrap();

    let err = TestEcho {
        value: "timeout-test".into(),
    }
    .send(&cdp)
    .await
    .unwrap_err();

    assert!(matches!(err, CdpError::Timeout));
}

#[tokio::test]
async fn closed_pending_while_connection_active() {
    let (addr, _server) = start_mock_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());

    let cdp = CDP::connect_ws(&url).await.unwrap();

    // closed() should NOT resolve while the connection is active
    let result = tokio::time::timeout(Duration::from_millis(200), cdp.closed()).await;
    assert!(
        result.is_err(),
        "closed() should not resolve while connection is active"
    );
}

#[tokio::test]
async fn closed_waits_for_message_loop_exit_after_close_request() {
    let (addr, close_seen_rx, finish_tx, _server) = start_controlled_client_close_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());

    let cdp = CDP::connect_ws(&url).await.unwrap();
    let cdp2 = cdp.clone();

    let handle = tokio::spawn(async move { cdp2.closed().await });

    cdp.close();
    close_seen_rx.await.unwrap();

    assert!(
        !handle.is_finished(),
        "closed() should wait for the message loop to exit, not just for close() to be called"
    );

    finish_tx.send(()).unwrap();
    handle.await.unwrap();
}

#[tokio::test]
async fn closed_resolves_after_message_loop_exits() {
    let (addr, close_seen_rx, finish_tx, _server) = start_controlled_client_close_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());

    let cdp = CDP::connect_ws(&url).await.unwrap();
    let cdp2 = cdp.clone();

    let handle = tokio::spawn(async move { cdp2.closed().await });

    cdp.close();
    close_seen_rx.await.unwrap();
    finish_tx.send(()).unwrap();

    let result = tokio::time::timeout(Duration::from_secs(2), handle).await;
    assert!(
        result.is_ok(),
        "closed() should resolve after the message loop exits"
    );
    result.unwrap().unwrap();
}

#[tokio::test]
async fn closed_returns_for_waiter_created_after_shutdown_completed() {
    let (addr, close_seen_rx, finish_tx, server) = start_controlled_client_close_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());

    let cdp = CDP::connect_ws(&url).await.unwrap();
    let mut events = cdp.event_stream::<Value>(
        "Test.event",
        EventBuffer::Bounded(NonZeroUsize::new(1).unwrap()),
    );
    cdp.close();
    close_seen_rx.await.unwrap();
    finish_tx.send(()).unwrap();
    server.await.unwrap();

    assert!(tokio::time::timeout(Duration::from_secs(2), events.next())
        .await
        .unwrap()
        .is_none());
    assert!(cdp.is_closed());
    assert!(cdp.close_reason().is_some());

    let result = tokio::time::timeout(Duration::from_millis(200), cdp.closed()).await;
    assert!(
        result.is_ok(),
        "closed() should return immediately on already-closed connection"
    );
}

#[tokio::test]
async fn closed_notifies_multiple_waiters() {
    let (addr, close_seen_rx, finish_tx, _server) = start_controlled_client_close_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());

    let cdp = CDP::connect_ws(&url).await.unwrap();

    let mut handles = Vec::new();
    for _ in 0..5 {
        let cdp_clone = cdp.clone();
        handles.push(tokio::spawn(async move {
            cdp_clone.closed().await;
        }));
    }

    cdp.close();
    close_seen_rx.await.unwrap();
    finish_tx.send(()).unwrap();

    for (i, handle) in handles.into_iter().enumerate() {
        let result = tokio::time::timeout(Duration::from_secs(2), handle).await;
        assert!(
            result.is_ok(),
            "Waiter {} was not notified after close()",
            i
        );
        result.unwrap().unwrap();
    }
}

#[tokio::test]
async fn close_reason_normal_after_client_close() {
    let (addr, close_seen_rx, finish_tx, _server) = start_controlled_client_close_server().await;
    let url = format!("ws://127.0.0.1:{}", addr.port());

    let cdp = CDP::connect_ws(&url).await.unwrap();

    assert!(cdp.close_reason().is_none());

    cdp.close();
    close_seen_rx.await.unwrap();
    assert!(
        cdp.close_reason().is_none(),
        "close_reason should stay pending until shutdown finishes"
    );
    finish_tx.send(()).unwrap();
    cdp.closed().await;

    let reason = cdp
        .close_reason()
        .expect("close_reason should be Some after close");
    assert!(
        matches!(reason, CloseReason::Normal),
        "Expected CloseReason::Normal, got: {:?}",
        reason
    );
}

#[tokio::test]
async fn close_reason_remote_after_server_close() {
    let (addr, trigger_tx, _server) = start_controlled_remote_close_server().await;

    let url = format!("ws://127.0.0.1:{}", addr.port());
    let cdp = CDP::connect_ws(&url).await.unwrap();

    assert!(cdp.close_reason().is_none());
    trigger_tx.send(()).unwrap();
    cdp.closed().await;

    assert!(cdp.is_closed(), "Connection should be marked closed");

    let reason = cdp
        .close_reason()
        .expect("close_reason should be Some after remote close");
    assert!(
        matches!(reason, CloseReason::Remote),
        "Expected CloseReason::Remote, got: {:?}",
        reason
    );
}

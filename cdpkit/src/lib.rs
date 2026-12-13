//! CDP domains are re-exported at the crate root; the generated container is private.
//!
//! ```
//! use cdpkit::accessibility;
//! ```
//!
//! ```compile_fail
//! use cdpkit::protocol;
//! ```

mod error;
mod inner;
mod listeners;
mod types;

// Generated CDP protocol definitions
#[allow(clippy::all)]
#[allow(deprecated)]
#[allow(private_interfaces)]
mod protocol;

pub use error::CdpError;
pub use types::Method;

// Re-export all CDP domains
pub use protocol::*;

use inner::CDPInner;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

/// Reason why the CDP connection was closed.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseReason {
    /// Graceful close initiated by the client
    Normal,
    /// Remote end closed the connection
    Remote,
    /// Connection lost due to an error
    Error(String),
}

/// Default timeout for the WebSocket handshake during connection (30 seconds).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// An inbound CDP event before protocol-specific deserialization.
#[derive(Debug, Clone)]
pub struct RawEvent {
    pub method: Arc<str>,
    pub session_id: Option<Arc<str>>,
    pub params: Arc<serde_json::Value>,
}

impl RawEvent {
    pub(crate) fn new(
        method: impl Into<Arc<str>>,
        session_id: Option<impl Into<Arc<str>>>,
        params: serde_json::Value,
    ) -> Self {
        Self {
            method: method.into(),
            session_id: session_id.map(Into::into),
            params: Arc::new(params),
        }
    }
}

/// A typed CDP event stream.
pub struct EventStream<T> {
    inner: Pin<Box<dyn futures::Stream<Item = Result<T, CdpError>> + Send>>,
}

impl<T> EventStream<T> {
    pub(crate) fn new(
        inner: Pin<Box<dyn futures::Stream<Item = Result<T, CdpError>> + Send>>,
    ) -> Self {
        Self { inner }
    }
}

impl<T> futures::Stream for EventStream<T> {
    type Item = Result<T, CdpError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

/// A stream of raw inbound CDP events.
pub struct RawEventStream {
    inner: Pin<Box<dyn futures::Stream<Item = RawEvent> + Send>>,
}

impl RawEventStream {
    pub(crate) fn new(inner: Pin<Box<dyn futures::Stream<Item = RawEvent> + Send>>) -> Self {
        Self { inner }
    }
}

impl futures::Stream for RawEventStream {
    type Item = RawEvent;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

/// Sealed trait module — prevents external implementations of [`Sender`].
#[allow(private_interfaces)]
mod sealed {
    use crate::inner::CDPInner;
    use crate::{CdpError, EventStream};
    use serde::de::DeserializeOwned;
    use std::sync::Arc;

    pub trait Sealed {
        fn session_id(&self) -> Option<&str>;
        fn inner(&self) -> &Arc<CDPInner>;
    }

    impl Sealed for crate::CDP {
        fn session_id(&self) -> Option<&str> {
            None
        }
        fn inner(&self) -> &Arc<CDPInner> {
            &self.inner
        }
    }

    impl Sealed for crate::Session {
        fn session_id(&self) -> Option<&str> {
            Some(&self.session_id)
        }
        fn inner(&self) -> &Arc<CDPInner> {
            &self.inner
        }
    }

    pub trait GeneratedEventBridge: Sealed {
        fn event_stream<'a, T>(
            &'a self,
            event_name: &'a str,
        ) -> impl std::future::Future<Output = Result<EventStream<T>, CdpError>> + Send + 'a
        where
            T: DeserializeOwned + Send + 'static,
            Self: Sync,
        {
            async move {
                Sealed::inner(self)
                    .event_stream(event_name, Sealed::session_id(self).map(str::to_owned))
                    .await
            }
        }
    }

    impl GeneratedEventBridge for crate::CDP {}
    impl GeneratedEventBridge for crate::Session {}
}

/// Trait for types that can send CDP commands and subscribe to events.
///
/// Implemented by:
/// - [`CDP`] — sends at browser level (no session)
/// - [`Session`] — sends within a specific owned session handle
pub trait Sender: sealed::Sealed + sealed::GeneratedEventBridge {
    /// Send a typed CDP command.
    fn send_cmd<C: Method>(
        &self,
        cmd: C,
    ) -> impl std::future::Future<Output = Result<C::Response, CdpError>> + Send
    where
        Self: Sync,
    {
        async move {
            cmd.validate()?;
            sealed::Sealed::inner(self)
                .send_command(cmd, sealed::Sealed::session_id(self))
                .await
        }
    }

    /// Send a raw CDP command by method name and JSON params.
    fn send_raw(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> impl std::future::Future<Output = Result<serde_json::Value, CdpError>> + Send
    where
        Self: Sync,
    {
        async move {
            sealed::Sealed::inner(self)
                .send_raw(method, params, sealed::Sealed::session_id(self))
                .await
        }
    }
}

impl Sender for CDP {}
impl Sender for Session {}

struct DiscoveryEndpoint {
    connect_addr: String,
    host_header: String,
}

fn parse_discovery_endpoint(input: &str) -> Result<DiscoveryEndpoint, CdpError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(CdpError::InvalidDiscoveryInput(
            "expected host:port or http://host:port".to_string(),
        ));
    }

    let authority = if let Some(authority) = trimmed.strip_prefix("http://") {
        authority
    } else if trimmed.starts_with("https://") {
        return Err(CdpError::InvalidDiscoveryInput(
            "https:// discovery is not supported; use http://host:port or host:port".to_string(),
        ));
    } else if trimmed.contains("://") {
        return Err(CdpError::InvalidDiscoveryInput(
            "unsupported discovery scheme; use http://host:port or host:port".to_string(),
        ));
    } else {
        trimmed
    };

    if authority.contains('/') || authority.contains('?') || authority.contains('#') {
        return Err(CdpError::InvalidDiscoveryInput(
            "discovery only accepts a host:port authority and always queries /json/version"
                .to_string(),
        ));
    }

    let (host, port) = if authority.starts_with('[') {
        let end = authority.find("]:").ok_or_else(|| {
            CdpError::InvalidDiscoveryInput(
                "IPv6 discovery targets must be written as [host]:port".to_string(),
            )
        })?;
        (&authority[..=end], &authority[end + 2..])
    } else {
        authority.split_once(':').ok_or_else(|| {
            CdpError::InvalidDiscoveryInput(
                "discovery requires an explicit host:port; the port is not inferred".to_string(),
            )
        })?
    };

    if host.is_empty() {
        return Err(CdpError::InvalidDiscoveryInput(
            "discovery host cannot be empty".to_string(),
        ));
    }

    let port: u16 = port.parse().map_err(|_| {
        CdpError::InvalidDiscoveryInput("discovery port must be a valid u16".to_string())
    })?;

    Ok(DiscoveryEndpoint {
        connect_addr: format!("{host}:{port}"),
        host_header: format!("{host}:{port}"),
    })
}

/// Chrome DevTools Protocol client (browser-level connection).
pub struct CDP {
    pub(crate) inner: Arc<CDPInner>,
}

impl Clone for CDP {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// An owned CDP session bound to a specific target.
#[derive(Clone)]
pub struct Session {
    inner: Arc<CDPInner>,
    session_id: String,
}

impl Session {
    /// Get the session ID.
    pub fn id(&self) -> &str {
        &self.session_id
    }

    /// Observe raw events whose top-level `sessionId` exactly matches this session.
    ///
    /// All event streams created from a [`Session`], including generated
    /// `Event::subscribe(&session)` streams and raw `Session::observe(...)` streams, use this same
    /// top-level filter. They do not interpret target lifecycle events or end automatically when
    /// the target detaches. In particular, `Target.detachedFromTarget` may be delivered at
    /// connection scope with the detached session ID inside `params`; observe it through
    /// [`CDP::observe`] or generated `Event::subscribe(&cdp)` when lifecycle tracking is required.
    pub async fn observe<I, S>(&self, patterns: I) -> Result<RawEventStream, CdpError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.inner
            .observe(patterns, Some(self.session_id.clone()))
            .await
    }
}

impl CDP {
    /// Observe raw events delivered anywhere on this CDP connection.
    pub async fn observe<I, S>(&self, patterns: I) -> Result<RawEventStream, CdpError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.inner.observe(patterns, None).await
    }

    /// Connect to Chrome through HTTP discovery (most common usage).
    ///
    /// Accepts only `host:port` or `http://host:port`, then discovers the WebSocket URL
    /// from `/json/version`. Use [`CDP::connect_ws`] for complete WebSocket URLs.
    /// Discovery accepts Chrome responses with one valid `Content-Length` header;
    /// transfer-encoded and ambiguously framed responses are rejected.
    /// Uses a default WebSocket handshake timeout of 30 seconds.
    ///
    /// # Example
    /// ```no_run
    /// # use cdpkit::CDP;
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let cdp = CDP::connect("localhost:9222").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connect(host: &str) -> Result<Self, CdpError> {
        Self::connect_with_timeout(host, DEFAULT_CONNECT_TIMEOUT).await
    }

    /// Connect through HTTP discovery with a custom WebSocket handshake timeout.
    ///
    /// Accepts only `host:port` or `http://host:port`. Use
    /// [`CDP::connect_ws_with_timeout`] for complete WebSocket URLs.
    /// The `timeout` controls how long to wait for the WebSocket handshake to complete.
    /// The HTTP discovery phase (`/json/version`) has its own independent 10s timeout.
    ///
    /// # Example
    /// ```no_run
    /// # use cdpkit::CDP;
    /// # use std::time::Duration;
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let cdp = CDP::connect_with_timeout("localhost:9222", Duration::from_secs(10)).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connect_with_timeout(host: &str, timeout: Duration) -> Result<Self, CdpError> {
        let ws_url = discover_ws_url(host).await?;
        Self::connect_ws_with_timeout(&ws_url, timeout).await
    }

    /// Connect directly using a complete browser-level WebSocket URL.
    /// The optional `wss` feature supports TLS using the bundled WebPKI roots.
    /// Keep provider URLs private when they contain credentials.
    ///
    /// Uses a default WebSocket handshake timeout of 30 seconds.
    pub async fn connect_ws(url: &str) -> Result<Self, CdpError> {
        Self::connect_ws_with_timeout(url, DEFAULT_CONNECT_TIMEOUT).await
    }

    /// Connect directly using a complete WebSocket URL with a custom handshake timeout.
    /// Secure `wss://` endpoints require the `wss` feature and are rejected before
    /// network I/O when it is disabled.
    ///
    /// The `timeout` controls how long to wait for the WebSocket handshake to complete.
    /// If the handshake does not finish within the given duration, returns
    /// [`CdpError::HandshakeTimeout`].
    ///
    /// # Example
    /// ```no_run
    /// # use cdpkit::CDP;
    /// # use std::time::Duration;
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let cdp = CDP::connect_ws_with_timeout("ws://127.0.0.1:9222/devtools/browser/xxx", Duration::from_secs(5)).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connect_ws_with_timeout(url: &str, timeout: Duration) -> Result<Self, CdpError> {
        if let Some((scheme, _)) = url.split_once("://") {
            let supported = scheme.eq_ignore_ascii_case("ws")
                || (cfg!(feature = "wss") && scheme.eq_ignore_ascii_case("wss"));
            if !supported {
                return Err(CdpError::UnsupportedWebSocketScheme(
                    scheme.to_ascii_lowercase(),
                ));
            }
        }
        let inner = CDPInner::connect(url, timeout).await?;
        Ok(Self { inner })
    }

    /// Get the CDP protocol version this library was built with.
    pub fn version() -> &'static str {
        CDP_VERSION
    }

    /// Request CDP connection shutdown without waiting for completion.
    ///
    /// Use [`closed`](Self::closed) to wait until transport shutdown and
    /// listener cleanup have completed.
    pub fn close(&self) {
        self.inner.close();
    }

    /// Check whether connection shutdown has been requested or completed.
    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    /// Create an owned session bound to a specific target.
    pub fn session(&self, session_id: impl Into<String>) -> Session {
        Session {
            inner: Arc::clone(&self.inner),
            session_id: session_id.into(),
        }
    }

    /// Set the command timeout duration exactly (default: 30 seconds).
    ///
    /// Returns an error when the duration cannot be represented as a runtime deadline.
    pub fn set_command_timeout(&self, timeout: Duration) -> Result<(), CdpError> {
        self.inner.set_command_timeout(timeout)
    }

    /// Get the reason why the connection was closed, if it has been closed.
    pub fn close_reason(&self) -> Option<CloseReason> {
        self.inner.close_reason()
    }

    /// Resolves when the connection is closed.
    /// Returns immediately once shutdown cleanup has already completed.
    /// Useful for spawning a monitoring task:
    ///
    /// ```rust,no_run
    /// # use cdpkit::CDP;
    /// # async fn example(cdp: CDP) {
    /// tokio::spawn(async move {
    ///     cdp.closed().await;
    ///     // cleanup...
    /// });
    /// # }
    /// ```
    pub async fn closed(&self) {
        self.inner.closed().await;
    }
}

/// Discover WebSocket URL from Chrome's remote debugging endpoint
async fn discover_ws_url(host: &str) -> Result<String, CdpError> {
    const DISCOVER_TIMEOUT: Duration = Duration::from_secs(10);

    tokio::time::timeout(DISCOVER_TIMEOUT, discover_ws_url_inner(host))
        .await
        .map_err(|_| CdpError::DiscoveryTimeout)?
}

async fn discover_ws_url_inner(host: &str) -> Result<String, CdpError> {
    use serde_json::Value;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    const MAX_HEADER_LENGTH: usize = 65_536;

    let endpoint = parse_discovery_endpoint(host)?;

    let stream = TcpStream::connect(&endpoint.connect_addr)
        .await
        .map_err(|e| CdpError::Io(e.to_string()))?;

    let (mut reader, mut writer) = stream.into_split();

    let request = format!(
        "GET /json/version HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        endpoint.host_header
    );
    writer
        .write_all(request.as_bytes())
        .await
        .map_err(|e| CdpError::Io(e.to_string()))?;

    let mut response = Vec::with_capacity(4096);
    let head = loop {
        if let Some(head) = parse_discovery_response_head(&response)? {
            break head;
        }
        if response.len() >= MAX_HEADER_LENGTH {
            return Err(CdpError::InvalidDiscoveryResponse(
                "HTTP response headers exceed 65536 bytes".to_string(),
            ));
        }
        let mut chunk = [0_u8; 4096];
        let limit = chunk.len().min(MAX_HEADER_LENGTH - response.len());
        let read = reader
            .read(&mut chunk[..limit])
            .await
            .map_err(|error| CdpError::Io(error.to_string()))?;
        if read == 0 {
            return Err(CdpError::InvalidDiscoveryResponse(
                "HTTP response ended before its headers were complete".to_string(),
            ));
        }
        response.extend_from_slice(&chunk[..read]);
    };

    let mut body = response[head.header_len..].to_vec();
    if body.len() < head.content_length {
        let existing = body.len();
        body.resize(head.content_length, 0);
        reader
            .read_exact(&mut body[existing..])
            .await
            .map_err(|error| CdpError::Io(error.to_string()))?;
    } else {
        body.truncate(head.content_length);
    }

    let json: Value = serde_json::from_slice(&body)
        .map_err(|e| CdpError::InvalidDiscoveryResponse(format!("Failed to parse JSON: {}", e)))?;

    json.get("webSocketDebuggerUrl")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| {
            CdpError::InvalidDiscoveryResponse(
                "No webSocketDebuggerUrl found in response".to_string(),
            )
        })
}

const MAX_DISCOVERY_CONTENT_LENGTH: usize = 1_048_576;
const MAX_DISCOVERY_HEADERS: usize = 100;

struct DiscoveryResponseHead {
    header_len: usize,
    content_length: usize,
}

fn parse_discovery_response_head(
    response_bytes: &[u8],
) -> Result<Option<DiscoveryResponseHead>, CdpError> {
    let mut headers = [httparse::EMPTY_HEADER; MAX_DISCOVERY_HEADERS];
    let mut response = httparse::Response::new(&mut headers);
    let header_len = match response.parse(response_bytes).map_err(|error| {
        CdpError::InvalidDiscoveryResponse(format!("Invalid HTTP response head: {error}"))
    })? {
        httparse::Status::Partial => return Ok(None),
        httparse::Status::Complete(length) => length,
    };

    let status = response.code.ok_or_else(|| {
        CdpError::InvalidDiscoveryResponse("HTTP response is missing a status code".to_string())
    })?;
    if status != 200 {
        return Err(CdpError::HttpStatus(status));
    }

    let mut content_length = None;
    for header in response.headers {
        if header.name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(CdpError::InvalidDiscoveryResponse(
                "Transfer-Encoding is not supported by Chrome discovery".to_string(),
            ));
        }
        if header.name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(CdpError::InvalidDiscoveryResponse(
                    "Multiple Content-Length headers are not allowed".to_string(),
                ));
            }
            let value = std::str::from_utf8(header.value).map_err(|_| {
                CdpError::InvalidDiscoveryResponse("Content-Length is not valid ASCII".to_string())
            })?;
            let value = value.trim();
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(CdpError::InvalidDiscoveryResponse(
                    "Content-Length must contain only decimal digits".to_string(),
                ));
            }
            content_length = Some(value.parse::<usize>().map_err(|error| {
                CdpError::InvalidDiscoveryResponse(format!("Invalid Content-Length: {error}"))
            })?);
        }
    }

    let content_length = content_length.ok_or_else(|| {
        CdpError::InvalidDiscoveryResponse(
            "Chrome discovery requires one Content-Length header".to_string(),
        )
    })?;
    if content_length == 0 {
        return Err(CdpError::InvalidDiscoveryResponse(
            "Chrome discovery returned an empty response body".to_string(),
        ));
    }
    if content_length > MAX_DISCOVERY_CONTENT_LENGTH {
        return Err(CdpError::InvalidDiscoveryResponse(format!(
            "Response too large ({content_length} bytes)"
        )));
    }

    Ok(Some(DiscoveryResponseHead {
        header_len,
        content_length,
    }))
}

#[cfg(test)]
mod discovery_response_tests {
    use super::*;

    #[test]
    fn response_head_requires_a_well_formed_200_status() {
        for response in [
            b"HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}".as_slice(),
            b"HTTP/1.1 OK\r\nContent-Length: 2\r\n\r\n{}".as_slice(),
            b"NOT-HTTP 200 OK\r\nContent-Length: 2\r\n\r\n{}".as_slice(),
        ] {
            assert!(matches!(
                parse_discovery_response_head(response),
                Err(CdpError::InvalidDiscoveryResponse(_))
            ));
        }
    }

    #[test]
    fn response_head_rejects_ambiguous_or_unsupported_body_framing() {
        for response in [
            b"HTTP/1.1 200 OK\r\n\r\n{}".as_slice(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}".as_slice(),
            b"HTTP/1.1 200 OK\r\nContent-Length: nope\r\n\r\n{}".as_slice(),
            b"HTTP/1.1 200 OK\r\nContent-Length: +2\r\n\r\n{}".as_slice(),
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n".as_slice(),
        ] {
            assert!(matches!(
                parse_discovery_response_head(response),
                Err(CdpError::InvalidDiscoveryResponse(_))
            ));
        }
    }

    #[test]
    fn response_head_is_incremental_and_reports_body_offset() {
        assert!(
            parse_discovery_response_head(b"HTTP/1.1 200 OK\r\nContent-Len")
                .unwrap()
                .is_none()
        );

        let response = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
        let head = parse_discovery_response_head(response)
            .unwrap()
            .expect("complete response head");
        assert_eq!(&response[head.header_len..], b"{}");
        assert_eq!(head.content_length, 2);
    }
}

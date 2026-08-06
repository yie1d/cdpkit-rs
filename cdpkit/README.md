# cdpkit

**[English](https://github.com/yie1d/cdpkit-rs/blob/main/README.md)** | [中文文档](https://github.com/yie1d/cdpkit-rs/blob/main/docs/README.zh.md)

Type-safe Rust [Chrome DevTools Protocol (CDP)](https://chromedevtools.github.io/devtools-protocol/) client with async/await support.

Pure CDP protocol implementation. Not another browser automation library.

## Features

- 🔒 **Type-safe** - All CDP commands and events are strongly typed with compile-time validation
- 🚀 **Async-first** - Built on tokio with full async/await support
- 📡 **Stream-based events** - Handle CDP events using Rust streams with multiplexing and filtering
- 🎯 **Pure protocol client** - Direct CDP access without abstraction layers, full control
- 🔄 **Auto-generated bindings** - Generated reproducibly from a committed official CDP snapshot
- 🪶 **Lightweight** - Minimal dependencies, focused on protocol communication
- 🔌 **Flexible connection** - Connect to running browser instances without process management
- 🧩 **Dynamic commands** - Send arbitrary CDP commands by name when typed bindings aren't needed

## Prerequisites

Start Chrome with remote debugging enabled:

```bash
# macOS
/Applications/Google\ Chrome.app/Contents/MacOS/Google\ Chrome --remote-debugging-port=9222 --user-data-dir=/tmp/cdp-profile

# Linux
google-chrome --remote-debugging-port=9222 --user-data-dir=/tmp/cdp-profile

# Windows
"C:\Program Files\Google\Chrome\Application\chrome.exe" --remote-debugging-port=9222 --user-data-dir=%TEMP%\cdp-profile

# Headless mode (no UI)
chrome --headless --remote-debugging-port=9222 --user-data-dir=/tmp/cdp-profile
```

> **Important:** If Chrome is already running, `--remote-debugging-port` will be ignored (Chrome merges into the existing instance). Use `--user-data-dir` to force a separate instance, or close all Chrome windows/processes first.

> **Using your existing logged-in Chrome?** Chrome 136+ supports a toggle that lets you connect to your real profile without launching a new instance. See **[Connecting to Your Existing Chrome](https://github.com/yie1d/cdpkit-rs/blob/main/docs/connect-existing-chrome.md)**.

## Quick Start

```rust
use cdpkit::{CDP, EventBuffer, page, target};
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Connect to Chrome
    let cdp = CDP::connect("localhost:9222").await?;

    // Create a new page (browser-level command → pass &cdp)
    let result = target::methods::CreateTarget::new("https://example.com")
        .send(&cdp)
        .await?;

    // Attach to the page
    let attach = target::methods::AttachToTarget::new(result.target_id)
        // flatten mode is the default (required for session events)
        .send(&cdp)
        .await?;

    // Create a session for page-level commands
    let session = cdp.session(attach.session_id);

    // Subscribe before enabling the domain or triggering an event-producing action
    let mut events = page::events::LoadEventFired::subscribe(
        &session,
        EventBuffer::Unbounded,
    );
    page::methods::Enable::new().send(&session).await?;

    page::methods::Navigate::new("https://rust-lang.org")
        .send(&session)
        .await?;

    if let Some(event) = events.next().await.transpose()? {
        println!("Page loaded at {}", event.timestamp);
    }

    Ok(())
}
```

## Installation

```toml
[dependencies]
cdpkit = "0.6"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
futures = "0.3"
```

## Key Concepts

- **CDP** — A browser-level connection. Use it for browser commands such as creating and closing targets.
- **Session** — A page-level handle bound to one attached target. Use it for page, DOM, runtime, and network commands.
- **OwnedSession** — An owned session handle suitable for `tokio::spawn` and other `Send + 'static` work.
- **Sender trait** — Both `CDP` and session handles implement `Sender`. Pass `&cdp` for browser commands and `&session` for page commands.
- **Enable** — Enable a CDP domain before expecting it to deliver events.
- **Event ordering** — Subscribe before enabling the domain or triggering any other action that can produce an event, otherwise that event can be missed.
- **flatten mode** — `AttachToTarget` / `SetAutoAttach` default to `flatten: true` (required for session events to work). Calling `with_flatten(false)` now fails explicitly with `CdpError::UnsupportedConfiguration(...)`.
- **Event buffering** — Every event stream explicitly chooses `EventBuffer::Unbounded` or `EventBuffer::Bounded(NonZeroUsize)` and yields `Result<T, CdpError>`. A bounded overflow drains buffered items, yields one overflow error, then ends.
- **Connection inputs** — `CDP::connect(...)` accepts only `host:port` or `http://host:port` and always requests `/json/version`. Discovery requires one valid `Content-Length` and rejects ambiguous framing. Use `CDP::connect_ws(...)` for a complete `ws://` URL; `wss://` is not supported.
- **Connection errors** — `CdpError` distinguishes connection, discovery, and malformed CDP messages. Command errors preserve upstream `code`, `message`, and optional `data`.
- **Protocol snapshot** — `CDP_PROTOCOL_REVISION` identifies the exact immutable devtools-protocol commit used to generate this release.
- **CloseReason** — `CDP::close_reason()` returns why the connection ended (`Normal` / `Remote` / `Error`). The connection is also closed automatically when all `CDP` handles are dropped.
- **Shutdown wait** — `CDP::closed().await` resolves when the background message loop has actually finished shutting the WebSocket down.

## Documentation

- **[Examples](examples/)** - Working code examples
- **[API Reference](https://docs.rs/cdpkit)** - Full API documentation
- **[Connect to Existing Chrome](https://github.com/yie1d/cdpkit-rs/blob/main/docs/connect-existing-chrome.md)** - Use your logged-in Chrome profile (Chrome 136+)

## Why cdpkit?

### Direct Protocol Access

```rust
// Send CDP commands with all parameters
let session = cdp.session(session_id);
page::methods::Navigate::new("https://example.com")
    .with_referrer("https://google.com")
    .with_transition_type(page::types::TransitionType::Link)
    .send(&session)
    .await?;

// Send arbitrary commands dynamically
let result = session.send_raw(
    "Page.navigate",
    serde_json::json!({"url": "https://example.com"}),
).await?;
println!("Frame ID: {}", result["frameId"]);
```

### Powerful Event Handling

Every generated `Event::subscribe(target, buffer)` is result-bearing. Use `Unbounded` for lossless local delivery, or `Bounded` when a finite operation should fail explicitly rather than grow without limit.

```rust
use cdpkit::EventBuffer;
use futures::StreamExt;
use std::num::NonZeroUsize;

// Subscribe to typed events (session-filtered)
let buffer = EventBuffer::Unbounded;
let mut load_events = page::events::LoadEventFired::subscribe(&session, buffer);
let mut nav_events = page::events::FrameNavigated::subscribe(&session, buffer);

// Handle multiple event streams
loop {
    tokio::select! {
        Some(Ok(event)) = load_events.next() => {
            println!("Page loaded at {}", event.timestamp);
        }
        Some(Ok(event)) = nav_events.next() => {
            println!("Navigated to {:?}", event.frame.url);
        }
        else => break,
    }
}

let mut request_events = network::events::RequestWillBeSent::subscribe(
    &session,
    EventBuffer::Bounded(NonZeroUsize::new(256).unwrap()),
);

while let Some(event) = request_events.next().await {
    match event {
        Ok(event) => println!("Request: {}", event.request.url),
        Err(err) => eprintln!("Failed to decode event: {err}"),
    }
}
```

### Compile-Time Type Safety

```rust
// ✅ Type-checked: required parameters
let cmd = page::methods::Navigate::new("https://example.com");

// ✅ Type-checked: return values
let result = cmd.send(&session).await?;
let frame_id: String = result.frame_id;  // Type is known

// ❌ Compile error: missing parameter
let cmd = page::methods::Navigate::new();  // Error: missing url

// ❌ Compile error: type mismatch
let cmd = page::methods::Navigate::new(123);  // Error: expected String
```

### Use Cases

cdpkit is ideal for:

- **Automated testing** - Precise control over browser behavior
- **Web scraping** - Monitor network requests and responses
- **Performance analysis** - Access detailed performance metrics
- **Debugging tools** - Build custom developer tools
- **Browser extensions** - Low-level CDP access

## License

Licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

## References
- [cdp-use](https://github.com/browser-use/cdp-use)
- [chromiumoxide](https://github.com/mattsse/chromiumoxide)

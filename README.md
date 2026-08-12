# cdpkit

**[English](README.md)** | [中文文档](docs/README.zh.md)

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

> **Using your existing logged-in Chrome?** Chrome 136+ supports a toggle that lets you connect to your real profile without launching a new instance. See **[Connecting to Your Existing Chrome](docs/connect-existing-chrome.md)**.

## Key Concepts

- **CDP** — A browser-level connection. Use it for browser commands (create/close targets).
- **Session** — An owned, cloneable page-level handle bound to a specific tab. It is `Send + Sync + 'static` and can be moved into `tokio::spawn`.
- **Sender trait** — Both `CDP` and `Session` implement `Sender`. Pass `&cdp` for browser commands, `&session` for page commands.
- **Enable** — Whether a domain needs enabling is defined by CDP. Many Network and Page events require the corresponding `Enable` command, while other browser events are produced independently. cdpkit does not manage domain state for you.
- **flatten mode** — `AttachToTarget` / `SetAutoAttach` default to `flatten: true` (required for session events to work). Calling `with_flatten(false)` now fails explicitly with `CdpError::UnsupportedConfiguration(...)` instead of silently creating an unsupported non-flatten session.
- **Event coverage** — `subscribe(...).await` and `observe(...).await` return only after the connection task has installed the subscription. Events delivered before that boundary are not replayed. Domain enablement remains an explicit, independent CDP command.
- **Event channel** — Every subscriber has an independent unbounded queue. Matching events fan out to every subscriber without blocking the connection read loop or being stolen by another consumer; slow consumers must manage their own memory exposure.
- **Session lifecycle** — Every event stream created from a `Session`, including generated `Event::subscribe(&session)` and raw `Session::observe(...)`, filters only on the top-level `sessionId`. These streams do not interpret target lifecycle or end automatically when a target detaches. Observe connection-level lifecycle events such as `Target.detachedFromTarget` separately through `CDP::observe` or generated `Event::subscribe(&cdp)`.
- **Connection inputs** — `CDP::connect(...)` accepts only `host:port` or `http://host:port` and always requests `/json/version`. Discovery requires one valid `Content-Length` header and rejects transfer-encoded or ambiguous responses. Use `CDP::connect_ws(...)` for a complete `ws://` DevTools URL; `wss://` is not supported.
- **Connection errors** — `CdpError` has specific variants for connection, discovery, and malformed CDP messages. CDP command errors retain the upstream `code`, `message`, and optional `data` value.
- **CloseReason** — `CDP::close_reason()` returns why the connection ended (`Normal` / `Remote` / `Error`). The connection is also closed automatically when all `CDP` handles are dropped.
- **Shutdown wait** — `CDP::closed().await` resolves when the background message loop has actually finished shutting the WebSocket down.

## Quick Start

```rust
use cdpkit::{CDP, page, target};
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
    let mut events = page::events::LoadEventFired::subscribe(&session).await?;
    page::methods::Enable::new().send(&session).await?;

    page::methods::Navigate::new("https://rust-lang.org")
        .send(&session)
        .await?;

    // Wait for the event
    if let Some(event) = events.next().await.transpose()? {
        println!("Page loaded at {}", event.timestamp);
    }

    Ok(())
}
```

## Installation

```toml
[dependencies]
cdpkit = "0.7"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
futures = "0.3"
```

## Documentation

- **[Examples](cdpkit/examples/)** - Working code examples
- **[Connect to Existing Chrome](docs/connect-existing-chrome.md)** - Use your logged-in Chrome profile (Chrome 136+)

## Code Generation

cdpkit uses auto-generated bindings from the official Chrome DevTools Protocol specification. The `cdpkit_codegen` tool handles this process.

### Regenerate CDP Bindings

To regenerate from the fixed protocol snapshot committed in this repository:

```bash
# Run the code generator
cargo run -p cdpkit_codegen

# The generated code will be written to cdpkit/src/protocol.rs
```

To intentionally refresh the snapshot, first choose an immutable upstream commit and update `PROTOCOL_REVISION` in `cdpkit_codegen/src/snapshot.rs`. Then run `cargo run -p cdpkit_codegen -- --update`, update `cdpkit_codegen/protocol/README.md`, review both JSON inputs and the generated diff, and commit them together. Normal generation and CI are offline and byte-for-byte stable. Published bindings expose this exact commit as `CDP_PROTOCOL_REVISION` (`f8bae521a2574e3e414b4268d2b9be2b2a633ecf`).

### How It Works

1. **Read Protocol** - Reads the committed `browser_protocol.json` and `js_protocol.json` snapshot (`--update` re-downloads the explicitly pinned revision)
2. **Parse Specification** - Parses the protocol definition into Rust data structures
3. **Generate Code** - Generates type-safe Rust code for all CDP domains, commands, and events
4. **Output** - Writes the generated code to `cdpkit/src/protocol.rs`

The generated code includes:
- All CDP domains (Page, Network, Runtime, etc.)
- Strongly-typed command structures with builder patterns in `methods` submodule
- Response types in `responses` submodule for method return values
- Event types in `events` submodule for subscription
- Type definitions in `types` submodule for parameters and shared types

### When to Regenerate

- When Chrome releases a new CDP version
- When you need experimental CDP features
- When contributing updates to the protocol bindings

**Note:** The generated `protocol.rs` file is checked into version control, so users don't need to run the generator unless they want to update the protocol version.

## Why cdpkit?

### Direct Protocol Access

cdpkit provides direct access to CDP, giving you full control over browser behavior:

```rust
// Send CDP commands directly with all parameters
let session = cdp.session(session_id);
page::methods::Navigate::new("https://example.com")
    .with_referrer("https://google.com")
    .with_transition_type(page::types::TransitionType::Link)
    .send(&session)
    .await?;

// Parse enum values from strings using FromStr
let transition: page::types::TransitionType = "link".parse()
    .expect("invalid transition type");

// Convert enum values back to strings using AsRef<str>
let s: &str = page::types::TransitionType::Link.as_ref(); // "link"

// Access complete return data
let result = runtime::methods::Evaluate::new("document.title")
    .with_return_by_value(true)
    .send(&session)
    .await?;

// Send arbitrary commands dynamically when typed bindings aren't needed
let result = session.send_raw(
    "Page.navigate",
    serde_json::json!({"url": "https://example.com"}),
).await?;
println!("Frame ID: {}", result["frameId"]);
```

### Powerful Event Handling

Stream-based event system with composition, filtering, and multiplexing:

```rust
use futures::StreamExt;

// Subscribe to typed events (session-filtered)
let mut load_events = page::events::LoadEventFired::subscribe(&session).await?;
let mut nav_events = page::events::FrameNavigated::subscribe(&session).await?;

// Handle multiple event streams with tokio::select!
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

// Observe one or more raw method patterns in one ordered stream
let mut requests = session.observe([
    "Network.request*",
    "Network.response*",
    "Network.loading*",
]).await?;
while let Some(event) = requests.next().await {
    println!("{}: {}", event.method, event.params);
}
```

### Compile-Time Type Safety

All CDP operations are type-checked, catching errors at compile time:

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

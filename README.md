# cdpkit

**[English](README.md)** | [中文文档](docs/README.zh.md)

Type-safe Rust [Chrome DevTools Protocol (CDP)](https://chromedevtools.github.io/devtools-protocol/) client with async/await support.

cdpkit provides generated, type-safe commands and events for browser-level CDP connections and attached-target sessions, plus raw command and event APIs for dynamic tooling.

## Features

- **Direct CDP access** — Browser-level connections and attached-target sessions through typed and raw APIs.
- **Typed bindings with a raw escape hatch** — Generated commands and events for normal use; `send_raw` and `observe` for dynamic tooling.
- **Reproducible protocol snapshot** — Bindings are generated offline from committed official CDP inputs pinned to an immutable revision.
- **Explicit multi-subscriber events** — Every subscription has its own unbounded queue; matching events are broadcast rather than consumed competitively.

## Prerequisites

Start Chrome with remote debugging enabled:

```bash
# macOS
/Applications/Google\ Chrome.app/Contents/MacOS/Google\ Chrome --remote-debugging-port=9222 --user-data-dir=/tmp/cdp-profile

# Linux
google-chrome --remote-debugging-port=9222 --user-data-dir=/tmp/cdp-profile

# Windows
"C:\Program Files\Google\Chrome\Application\chrome.exe" --remote-debugging-port=9222 --user-data-dir=%TEMP%\cdp-profile

# Headless
chrome --headless --remote-debugging-port=9222 --user-data-dir=/tmp/cdp-profile
```

If Chrome is already running, it may merge into that process and ignore the new remote-debugging flag. Use a separate `--user-data-dir`, or close the existing process first. Some builds also provide an incoming debugging workflow for the current profile; availability and approval behavior vary. See [Connecting to Your Existing Chrome](docs/connect-existing-chrome.md).

## Quick Start

```rust
use cdpkit::{page, target, CDP};
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cdp = CDP::connect("localhost:9222").await?;

    let created = target::methods::CreateTarget::new("https://example.com")
        .send(&cdp)
        .await?;
    let attached = target::methods::AttachToTarget::new(created.target_id)
        .send(&cdp)
        .await?;
    let session = cdp.session(attached.session_id);

    // Subscribe before enable or any other event-producing action.
    let mut loads = page::events::LoadEventFired::subscribe(&session).await?;
    page::methods::Enable::new().send(&session).await?;
    page::methods::Navigate::new("https://rust-lang.org")
        .send(&session)
        .await?;

    if let Some(event) = loads.next().await.transpose()? {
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

## Key Concepts

- **CDP** — The browser-level connection used for commands such as creating or closing targets.
- **Session** — An owned, cloneable handle bound to one attached-target session ID. It keeps the connection alive and is `Send + Sync + 'static`; it is not a tab abstraction.
- **Commands** — Generated builders use `Method::new(...).with_xxx(...).send(&sender).await?`. Send browser commands through `&cdp`, attached-target commands through `&session`, or use `send_raw` when no typed binding fits.
- **Events** — Generated events use `Event::subscribe(...).await`; raw `CDP::observe(...)` and `Session::observe(...)` patterns accept an exact method, a prefix with one trailing `*`, or standalone `*`. Observation and CDP domain enablement are separate operations.

## Typed and Raw Access

The following continues from Quick Start and reuses its `cdp` and `session`. Generated builders cover the pinned protocol snapshot, while raw APIs keep dynamic tooling possible without weakening the typed API:

```rust
use cdpkit::{runtime, Sender};
use futures::StreamExt;

// Continue with the cdp and session created in Quick Start.
let _title = runtime::methods::Evaluate::new("document.title")
    .with_return_by_value(true)
    .send(&session)
    .await?;

let _version = cdp
    .send_raw("Browser.getVersion", Default::default())
    .await?;

let mut network = session
    .observe(["Network.request*", "Network.response*"])
    .await?;
while let Some(event) = network.next().await {
    println!("{}: {}", event.method, event.params);
}
```

## Runtime Contracts

- `CDP::connect(...)` accepts `host:port` or `http://host:port` and discovers `/json/version`. `CDP::connect_ws(...)` accepts a complete `ws://` URL, or `wss://` with the optional Cargo feature `wss`.
- `AttachToTarget` and `SetAutoAttach` use `flatten: true`; `with_flatten(false)` returns `CdpError::UnsupportedConfiguration`.
- Await subscription registration before enabling a domain or triggering events. Earlier events are not replayed.
- Each typed or raw subscriber has an independent unbounded queue. Matching events fan out to every subscriber, so slow consumers must control their own memory exposure.
- Every stream based on `Session`, including generated `Event::subscribe(&session)` and raw `Session::observe(...)`, filters only by the top-level `sessionId`. It does not interpret target lifecycle or end automatically on detach. Observe connection-level lifecycle events such as `Target.detachedFromTarget` with `CDP::observe` or `Event::subscribe(&cdp)`.
- The last public `CDP` or `Session` handle dropping closes the connection automatically. Use `CDP::close()` for explicit shutdown, `CDP::closed().await` to await completion, and `CDP::close_reason()` to inspect the result.

## Documentation

- [Crate README](cdpkit/README.md) — Concise consumer guide published with the crate
- [Examples](cdpkit/examples/) — Runnable examples
- [API Reference](https://docs.rs/cdpkit) — Generated Rust API documentation
- [Connect to Existing Chrome](docs/connect-existing-chrome.md) — Browser-provided incoming debugging endpoints
- [Protocol Snapshot Provenance](cdpkit_codegen/protocol/README.md) — Pinned revision and input hashes

## Code Generation

`cdpkit_codegen` generates `cdpkit/src/protocol.rs` from the committed `browser_protocol.json` and `js_protocol.json` snapshots. Normal generation is offline and deterministic:

```bash
cargo run -p cdpkit_codegen
```

Do not edit `cdpkit/src/protocol.rs` by hand. To intentionally update the snapshot:

1. Select an immutable upstream devtools-protocol commit.
2. Update `PROTOCOL_REVISION` in `cdpkit_codegen/src/snapshot.rs`.
3. Run `cargo run -p cdpkit_codegen -- --update`.
4. Review and commit both JSON inputs, their provenance, and the generated Rust output together.

The generated bindings include domains, typed method builders, response types, event types, and shared protocol types. CI regenerates them from the committed inputs and checks byte-for-byte stability.

## Development

```bash
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo +1.75.0 check --workspace --all-targets --locked
```

## License

Licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

## References

- [cdp-use](https://github.com/browser-use/cdp-use)
- [chromiumoxide](https://github.com/mattsse/chromiumoxide)

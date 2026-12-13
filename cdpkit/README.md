# cdpkit

[Project README](https://github.com/yie1d/cdpkit-rs) | [中文文档](https://github.com/yie1d/cdpkit-rs/blob/main/docs/README.zh.md)

Type-safe Rust [Chrome DevTools Protocol (CDP)](https://chromedevtools.github.io/devtools-protocol/) client with async/await support.

cdpkit provides generated, type-safe commands and events for browser-level CDP connections and attached-target sessions, plus raw command and event APIs for dynamic tooling.

## Features

- **Direct CDP access** — Browser-level connections and attached-target sessions through typed and raw APIs.
- **Typed bindings with a raw escape hatch** — Generated commands/events plus `send_raw` and `observe`.
- **Reproducible protocol snapshot** — Generated offline from committed official CDP inputs.
- **Explicit multi-subscriber events** — Every subscriber gets an independent unbounded queue.

## Installation

```toml
[dependencies]
cdpkit = "0.7"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
futures = "0.3"
```

Start Chrome with a separate remote-debugging profile:

```bash
# macOS / Linux
google-chrome --remote-debugging-port=9222 --user-data-dir=/tmp/cdp-profile

# Windows
"C:\Program Files\Google\Chrome\Application\chrome.exe" --remote-debugging-port=9222 --user-data-dir=%TEMP%\cdp-profile
```

Some Chrome builds also provide an incoming debugging workflow for an existing profile. Availability varies; see [Connecting to Your Existing Chrome](https://github.com/yie1d/cdpkit-rs/blob/main/docs/connect-existing-chrome.md).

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

## Key Concepts

- **CDP** — The browser-level connection for commands such as creating or closing targets.
- **Session** — An owned, cloneable handle bound to one attached-target session ID. It keeps the connection alive, is `Send + Sync + 'static`, and is not a tab abstraction.
- **Commands** — Use generated builders with `send(&cdp)` for browser commands and `send(&session)` for attached-target commands; use `send_raw` for dynamic methods.
- **Events** — Use generated `Event::subscribe(...)` or raw `observe(...)`; raw patterns accept an exact method, a prefix with one trailing `*`, or standalone `*`. Register before domain enablement or other event-producing actions.

## Typed and Raw Access

The following continues from Quick Start and reuses its `cdp` and `session`. Generated builders cover the pinned snapshot, while raw APIs support dynamic tooling:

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

- `CDP::connect(...)` discovers a WebSocket from `host:port` or `http://host:port`. `CDP::connect_ws(...)` accepts a complete `ws://` URL, or `wss://` with the optional Cargo feature `wss`.
- Attach operations require flatten mode, which is enabled by default.
- Subscription registration is asynchronous and does not enable a CDP domain. Await it first; events are not replayed.
- Every subscriber has an independent unbounded queue. Matching events are broadcast, and slow consumers must manage memory exposure.
- All `Session`-based streams, including generated `Event::subscribe(&session)` and raw `Session::observe(...)`, filter only by top-level `sessionId`. They do not interpret target lifecycle or end on detach. Observe `Target.detachedFromTarget` and other connection-level lifecycle events with `CDP::observe` or `Event::subscribe(&cdp)`.
- The connection closes after the last public `CDP` or `Session` handle drops. Explicit shutdown is available through `CDP::close()`, `CDP::closed().await`, and `CDP::close_reason()`.

## Connect to a hosted Chromium browser

When a hosted Chromium service supplies a browser-level URL, such as a
[Cloudbrowser virtual browser](https://cloudbrowser.tv/virtual-browser#virtual-browser-automation),
add cdpkit with the `wss` feature and pass the complete URL to `CDP::connect_ws`.
Supply the URL through private configuration and keep its path and query intact.
`CDP::close()` closes the CDP connection. Use the provider's controls to manage
its browser lifecycle.

## Documentation

- [Examples](examples/)
- [API Reference](https://docs.rs/cdpkit)
- [Project and Code Generation](https://github.com/yie1d/cdpkit-rs)
- [Protocol Snapshot Provenance](https://github.com/yie1d/cdpkit-rs/blob/main/cdpkit_codegen/protocol/README.md)

## License

Licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

## References

- [cdp-use](https://github.com/browser-use/cdp-use)
- [chromiumoxide](https://github.com/mattsse/chromiumoxide)

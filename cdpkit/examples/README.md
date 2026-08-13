# cdpkit Examples

This directory contains examples demonstrating various features of cdpkit.

## Prerequisites

Launch a separate Chrome instance with remote debugging enabled. Use the command for your shell.

### Bash (Linux/macOS)

```bash
google-chrome --remote-debugging-port=9222 --user-data-dir=/tmp/cdp-profile

# Optional headless mode
google-chrome --headless --remote-debugging-port=9222 --user-data-dir=/tmp/cdp-profile
```

### Command Prompt (Windows)

```bat
start "" "C:\Program Files\Google\Chrome\Application\chrome.exe" --remote-debugging-port=9222 --user-data-dir="%TEMP%\cdp-profile"
```

### PowerShell (Windows)

```powershell
& "$env:ProgramFiles\Google\Chrome\Application\chrome.exe" --remote-debugging-port=9222 "--user-data-dir=$env:TEMP\cdp-profile"
```

> **Important:** If Chrome is already running, `--remote-debugging-port` may be ignored because Chrome merges into the existing instance. Use `--user-data-dir` to force a separate instance, or close all Chrome windows/processes first.

## Running Examples

By default, examples discover Chrome's WebSocket URL through `localhost:9222`. Set
`CDP_HOST` to use a different HTTP discovery endpoint, or set `CDP_WS_URL` to connect
directly to a complete `ws://` URL. When `CDP_WS_URL` is present it takes precedence; do
not put a WebSocket URL in `CDP_HOST`.

### Bash

```bash
# Use default localhost:9222
cargo run --example basic

# Use HTTP discovery on another port
CDP_HOST=localhost:9223 cargo run --example basic

# Or connect directly (replace the browser id)
CDP_WS_URL='ws://localhost:9222/devtools/browser/<browser-id>' cargo run --example basic
```

### Command Prompt

```bat
cargo run --example basic
set "CDP_HOST=localhost:9223"
cargo run --example basic
set "CDP_HOST="
set "CDP_WS_URL=ws://localhost:9222/devtools/browser/<browser-id>"
cargo run --example basic
set "CDP_WS_URL="
```

### PowerShell

```powershell
cargo run --example basic
$env:CDP_HOST = "localhost:9223"
cargo run --example basic
Remove-Item Env:CDP_HOST
$env:CDP_WS_URL = "ws://localhost:9222/devtools/browser/<browser-id>"
cargo run --example basic
Remove-Item Env:CDP_WS_URL
```

## Examples

### basic.rs

Basic connection and navigation.

```bash
cargo run --example basic
```

**Demonstrates:**

- Connecting to Chrome through discovery or a direct WebSocket URL
- Creating a new page
- Attaching to a session
- Navigating to a URL
- Listening to page load events

---

### evaluate.rs

JavaScript execution and evaluation.

```bash
cargo run --example evaluate
```

**Demonstrates:**

- Executing JavaScript code
- Getting return values
- Accessing page properties (title, URL)
- Counting DOM elements

---

### dom.rs

DOM querying.

```bash
cargo run --example dom
```

**Demonstrates:**

- Getting the document node
- Querying elements with CSS selectors
- Finding h1 and paragraph elements
- Working with node IDs

---

### events.rs

Event handling with multiple typed event streams.

```bash
cargo run --example events
```

**Demonstrates:**

- Subscribing to multiple events
- Using `tokio::select!` for concurrent event handling
- Distinguishing select-loop consumption order from global ConnectionTask receive order
- Frame navigation and page lifecycle events
- Timeout control

---

### network.rs

Ordered raw observation of network requests, responses, and page load.

```bash
cargo run --example network
```

**Demonstrates:**

- Registering one `Session::observe` stream before enabling domains
- Parsing raw event params into generated event types
- Preserving ConnectionTask delivery order in a single stream
- Counting only network events observed before `Page.loadEventFired`

---

### screenshot.rs

Capturing page screenshots.

```bash
cargo run --example screenshot
```

**Demonstrates:**

- Taking page screenshots after the example's `Page.loadEventFired` readiness condition
- Saving PNG images to disk
- Working with base64-encoded data

The screenshot will be saved as `screenshot.png` in the current directory. Real callers
should choose an application-specific readiness condition before capturing.

## Tips

- **Connection selection**: `CDP_WS_URL` uses direct `ws://` connection; otherwise `CDP_HOST` or `localhost:9222` uses HTTP discovery
- **Subscription boundary**: Examples await event subscription before enabling a domain or triggering navigation
- **Ordered raw observation**: `network.rs` uses one awaited `Session::observe` stream for exact Network and Page methods
- **Independent queues**: Each typed or raw subscription has its own unbounded queue; slow consumers do not block CDP input, but callers must drain streams promptly to bound memory growth
- **Navigation errors**: Every example checks `Page.navigate`'s `errorText` and returns immediately with the URL and CDP error text instead of waiting for a load timeout
- **Timeouts**: Event waits are bounded (most use 15 seconds; `events.rs` uses a 5-second observation window), and `network.rs` bounds its monitor task to 15 seconds
- **Cleanup**: After target creation succeeds, each example gives target closure up to 3 seconds, requests `CDP::close()`, and waits up to 5 seconds for `CDP::closed()`; the main operation error takes precedence over cleanup errors. If target creation fails after the connection succeeds, dropping the CDP handle closes the connection automatically. If the connection itself fails, no handle exists

## Common Issues

- **`Io` / connection refused:** verify that Chrome is running with remote debugging enabled and that `CDP_HOST` uses the same host and port, or that `CDP_WS_URL` is a complete `ws://` debugger URL.
- **`DiscoveryTimeout`:** the endpoint did not answer `/json/version` before the discovery timeout. Check the port and local firewall rules.
- **`HttpStatus` with an incoming-debugging workflow:** some Chrome builds expose a complete WebSocket URL through `DevToolsActivePort` instead of the HTTP discovery endpoint. Put that URL in `CDP_WS_URL`; confirm support and approval behavior in the existing-Chrome guide linked from the repository README.

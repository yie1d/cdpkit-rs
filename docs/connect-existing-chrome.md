# Connecting to an Existing Chrome

Some Chrome builds can expose an incoming remote-debugging endpoint for an already-running profile, preserving its cookies, logins, and extensions. This is browser-controlled behavior, not a cdpkit feature, and it complements launching a separate instance with `--remote-debugging-port`.

## Verify browser support first

The UI, minimum version, policy restrictions, and approval flow can vary by Chrome version, release channel, platform, and administrator policy. Do not assume that every Chrome build at or above a particular version supports the same toggle. On the exact browser you deploy:

1. Check whether `chrome://inspect/#remote-debugging` exposes an option such as **Allow remote debugging for this browser instance**.
2. Enable it and confirm that Chrome creates `DevToolsActivePort` in the active user data directory.
3. Initiate a connection and accept any incoming-connection approval shown by Chrome. An unattended client may remain blocked or be rejected until a user approves it.

If the option or approval flow is absent, use a separately launched Chrome with `--remote-debugging-port` and a dedicated `--user-data-dir` instead.

## Why `CDP::connect("localhost:port")` may not work

In the incoming-debugging workflow, builds that disable the HTTP discovery endpoint return an error such as 404 for `/json/version`. `CDP::connect("host:port")` always uses that endpoint, so it cannot discover the WebSocket URL in that case.

Read the browser-written `DevToolsActivePort` file and pass the complete URL to `CDP::connect_ws_with_timeout` instead.

## Read `DevToolsActivePort`

The file normally contains a port and a browser WebSocket path:

```text
<port>
<ws_path>
```

For example:

```text
9222
/devtools/browser/b0e3c5a1-...
```

The port and browser ID can change whenever Chrome starts. Do not hard-code either value. Common default-profile locations are:

| Platform | Path |
|---|---|
| Windows | `%LOCALAPPDATA%\Google\Chrome\User Data\DevToolsActivePort` |
| macOS | `~/Library/Application Support/Google/Chrome/DevToolsActivePort` |
| Linux | `~/.config/google-chrome/DevToolsActivePort` |

Non-default profiles, other channels, Chromium-based browsers, and custom `--user-data-dir` values use different directories. Locate the active browser's actual user data directory rather than assuming one of these paths.

## Connect with cdpkit

Validate both lines instead of indexing or unwrapping them. A file can be stale, partially written during startup, or from a different profile.

```rust
use cdpkit::CDP;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::Duration;

fn read_devtools_ws_url(path: &Path) -> Result<String, io::Error> {
    let content = std::fs::read_to_string(path)?;
    let mut lines = content.lines();

    let port_text = lines
        .next()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "missing DevTools port"))?
        .trim();
    let port: u16 = port_text
        .parse()
        .map_err(|_| io::Error::new(ErrorKind::InvalidData, "invalid DevTools port"))?;
    if port == 0 {
        return Err(io::Error::new(ErrorKind::InvalidData, "DevTools port is zero"));
    }

    let ws_path = lines
        .next()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "missing WebSocket path"))?
        .trim();
    if !ws_path.starts_with("/devtools/browser/")
        || ws_path.chars().any(char::is_whitespace)
    {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "invalid browser WebSocket path",
        ));
    }
    if lines.any(|line| !line.trim().is_empty()) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "unexpected extra DevToolsActivePort data",
        ));
    }

    Ok(format!("ws://127.0.0.1:{port}{ws_path}"))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = Path::new(
        r"C:\Users\<you>\AppData\Local\Google\Chrome\User Data\DevToolsActivePort",
    );
    let ws_url = read_devtools_ws_url(path)?;
    let cdp = CDP::connect_ws_with_timeout(&ws_url, Duration::from_secs(10)).await?;

    println!("Connected to existing Chrome");
    cdp.close();
    cdp.closed().await;
    Ok(())
}
```

If Chrome has just started, retry reading the file for a bounded period when it is missing or invalid. If the WebSocket handshake fails, re-read the file before retrying because a valid-looking URL may still be stale. Use `CDP::connect_ws` or `CDP::connect_ws_with_timeout` for a complete WebSocket URL. For a hosted `wss://` endpoint, enable the `wss` Cargo feature.

## Shared-browser risks

- The connection shares the user's browser context, cookies, login sessions, extensions, visible targets, and browser state. Commands can affect real browsing data and windows.
- Chrome may require the user to approve the incoming connection. Treat denial, timeout, and revoked approval as normal operational outcomes.
- DevTools and other automation tools are also CDP clients. Multiple clients are not isolated: they can navigate or close the same target, change domain configuration, handle dialogs, alter emulation, and otherwise invalidate each other's assumptions. Coordinate ownership and expect external state changes.
- `Target::createTarget` without a `browserContextId` creates a target in the shared default browser context.

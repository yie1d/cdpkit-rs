// Event handling example: Listen to multiple CDP events
mod support;

use cdpkit::{page, target, EventBuffer, CDP};
use futures::StreamExt;
use std::io;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let host = std::env::var("CDP_HOST").unwrap_or_else(|_| "localhost:9222".to_string());
    let cdp = CDP::connect(&host).await?;
    println!("Connected to Chrome");

    // Create and attach to page
    let result = target::methods::CreateTarget::new("about:blank")
        .send(&cdp)
        .await?;
    let target_id = result.target_id.clone();
    let operation = async {
        let attach = target::methods::AttachToTarget::new(result.target_id)
            .with_flatten(true)
            .send(&cdp)
            .await?;
        let session = cdp.session(attach.session_id);

        // Subscribe before enabling the domain so enable-time events cannot be missed
        let buffer = EventBuffer::Unbounded;
        let mut load_events = page::events::LoadEventFired::subscribe(&session, buffer);
        let mut nav_events = page::events::FrameNavigated::subscribe(&session, buffer);
        page::methods::Enable::new().send(&session).await?;

        // Navigate to first page
        println!("Navigating to https://example.com");
        page::methods::Navigate::new("https://example.com")
            .send(&session)
            .await?;

        // Listen to events with a short timeout, then navigate again
        println!("Listening to events...");
        let mut event_count = 0;
        let mut navigated_second = false;
        let timeout = tokio::time::sleep(tokio::time::Duration::from_secs(5));
        tokio::pin!(timeout);

        loop {
            tokio::select! {
                event = load_events.next() => {
                    let event = event.ok_or_else(|| io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Page.loadEventFired stream closed",
                    ))??;
                    event_count += 1;
                    println!("[{}] Page loaded at: {}", event_count, event.timestamp);

                    // After first load, navigate to a second page
                    if !navigated_second {
                        navigated_second = true;
                        println!("Navigating to https://rust-lang.org");
                        page::methods::Navigate::new("https://rust-lang.org")
                            .send(&session)
                            .await?;
                    }
                }
                event = nav_events.next() => {
                    let event = event.ok_or_else(|| io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Page.frameNavigated stream closed",
                    ))??;
                    event_count += 1;
                    println!("[{}] Frame navigated: {:?}", event_count, event.frame.url);
                }
                _ = &mut timeout => {
                    println!("Timeout reached after {} events", event_count);
                    break;
                }
            }
        }

        Ok(())
    }
    .await;

    support::finish(&cdp, target_id, operation).await
}

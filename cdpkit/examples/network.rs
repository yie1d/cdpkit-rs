// Network monitoring example: Monitor network requests and responses
mod support;

use cdpkit::{network, page, target, EventBuffer, CDP};
use futures::StreamExt;
use std::io;
use std::time::Duration;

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

        // Enable domains
        page::methods::Enable::new().send(&session).await?;
        network::methods::Enable::new().send(&session).await?;

        // Subscribe to network events (session-filtered)
        let buffer = EventBuffer::Unbounded;
        let mut request_events = network::events::RequestWillBeSent::subscribe(&session, buffer);
        let mut response_events = network::events::ResponseReceived::subscribe(&session, buffer);
        let mut load_events = page::events::LoadEventFired::subscribe(&session, buffer);

        // Navigate
        println!("Navigating to https://example.com");
        page::methods::Navigate::new("https://example.com")
            .send(&session)
            .await?;

        // Monitor network activity
        let mut request_count = 0;
        let mut response_count = 0;

        let monitor = async {
            loop {
                tokio::select! {
                    event = request_events.next() => {
                        let event = event.ok_or_else(|| io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Network.requestWillBeSent stream closed",
                        ))??;
                        request_count += 1;
                        println!("[Request #{}] {} {}",
                            request_count,
                            event.request.method,
                            event.request.url
                        );
                    }
                    event = response_events.next() => {
                        let event = event.ok_or_else(|| io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Network.responseReceived stream closed",
                        ))??;
                        response_count += 1;
                        println!("[Response #{}] {} - Status: {}",
                            response_count,
                            event.response.url,
                            event.response.status
                        );
                    }
                    event = load_events.next() => {
                        event.ok_or_else(|| io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Page.loadEventFired stream closed",
                        ))??;
                    println!("\nPage loaded!");
                    println!("Total requests: {}", request_count);
                    println!("Total responses: {}", response_count);
                    break Ok::<(), Box<dyn std::error::Error>>(());
                    }
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(15), monitor)
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "network monitor timed out"))??;

        Ok(())
    }
    .await;

    support::finish(&cdp, target_id, operation).await
}

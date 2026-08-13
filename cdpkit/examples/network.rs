// Network monitoring example: Monitor network requests and responses
mod support;

use cdpkit::{network, page, target};
use futures::StreamExt;
use std::io;
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cdp = support::connect().await?;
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

        // One raw stream preserves ConnectionTask delivery order for all three methods. Await
        // registration before enabling domains so enable-time events cannot be missed.
        let mut events = session
            .observe([
                "Network.requestWillBeSent",
                "Network.responseReceived",
                "Page.loadEventFired",
            ])
            .await?;
        page::methods::Enable::new().send(&session).await?;
        network::methods::Enable::new().send(&session).await?;

        // Navigate
        println!("Navigating to https://example.com");
        support::navigate(&session, "https://example.com").await?;

        // Monitor network activity
        let mut request_count = 0;
        let mut response_count = 0;

        let monitor = async {
            loop {
                let event = events.next().await.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::UnexpectedEof, "raw event stream closed")
                })?;

                match event.method.as_ref() {
                    "Network.requestWillBeSent" => {
                        let event: network::events::RequestWillBeSent =
                            serde_json::from_value((*event.params).clone())?;
                        request_count += 1;
                        println!(
                            "[Request #{} before page load] {} {}",
                            request_count, event.request.method, event.request.url
                        );
                    }
                    "Network.responseReceived" => {
                        let event: network::events::ResponseReceived =
                            serde_json::from_value((*event.params).clone())?;
                        response_count += 1;
                        println!(
                            "[Response #{} before page load] {} - Status: {}",
                            response_count, event.response.url, event.response.status
                        );
                    }
                    "Page.loadEventFired" => {
                        let event: page::events::LoadEventFired =
                            serde_json::from_value((*event.params).clone())?;
                        println!("\nPage loaded at {}", event.timestamp);
                        println!("Requests observed before page load: {}", request_count);
                        println!("Responses observed before page load: {}", response_count);
                        break Ok::<(), Box<dyn std::error::Error>>(());
                    }
                    method => unreachable!("observe returned unrequested method {method}"),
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

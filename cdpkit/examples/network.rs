// Network monitoring example: Monitor network requests and responses
use cdpkit::{network, page, target, EventBuffer, CDP};
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let host = std::env::var("CDP_HOST").unwrap_or_else(|_| "localhost:9222".to_string());
    let cdp = CDP::connect(&host).await?;
    println!("Connected to Chrome");

    // Create and attach to page
    let result = target::methods::CreateTarget::new("about:blank")
        .send(&cdp)
        .await?;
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

    loop {
        tokio::select! {
            Some(event) = request_events.next() => {
                let event = event?;
                request_count += 1;
                println!("[Request #{}] {} {}",
                    request_count,
                    event.request.method,
                    event.request.url
                );
            }
            Some(event) = response_events.next() => {
                let event = event?;
                response_count += 1;
                println!("[Response #{}] {} - Status: {}",
                    response_count,
                    event.response.url,
                    event.response.status
                );
            }
            Some(event) = load_events.next() => {
                event?;
                println!("\nPage loaded!");
                println!("Total requests: {}", request_count);
                println!("Total responses: {}", response_count);
                break;
            }
        }
    }

    Ok(())
}

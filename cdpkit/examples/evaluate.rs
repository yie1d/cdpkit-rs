// JavaScript evaluation example: Execute JavaScript and get results
mod support;

use cdpkit::{page, runtime, target, EventBuffer, CDP};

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

        // Subscribe before enabling domains so enable-time events cannot be missed
        let buffer = EventBuffer::Unbounded;
        let mut events = page::events::LoadEventFired::subscribe(&session, buffer);
        page::methods::Enable::new().send(&session).await?;
        runtime::methods::Enable::new().send(&session).await?;

        // Navigate and wait for load
        page::methods::Navigate::new("https://example.com")
            .send(&session)
            .await?;
        support::next_event(&mut events, "Page.loadEventFired").await?;
        println!("Page loaded");

        // Execute JavaScript to get page title
        let result = runtime::methods::Evaluate::new("document.title")
            .with_return_by_value(true)
            .send(&session)
            .await?;

        if let Some(value) = result.result.value {
            println!("Page title: {}", value);
        }

        // Execute JavaScript to get page URL
        let result = runtime::methods::Evaluate::new("window.location.href")
            .with_return_by_value(true)
            .send(&session)
            .await?;

        if let Some(value) = result.result.value {
            println!("Page URL: {}", value);
        }

        // Execute JavaScript to count elements
        let result = runtime::methods::Evaluate::new("document.querySelectorAll('*').length")
            .with_return_by_value(true)
            .send(&session)
            .await?;

        if let Some(value) = result.result.value {
            println!("Total elements: {}", value);
        }

        Ok(())
    }
    .await;

    support::finish(&cdp, target_id, operation).await
}

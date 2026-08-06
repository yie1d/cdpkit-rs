// DOM manipulation example: Query and interact with DOM
mod support;

use cdpkit::{dom, page, target, EventBuffer, CDP};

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
        dom::methods::Enable::new().send(&session).await?;

        // Navigate and wait for load
        println!("Navigating to https://example.com");
        page::methods::Navigate::new("https://example.com")
            .send(&session)
            .await?;
        support::next_event(&mut events, "Page.loadEventFired").await?;
        println!("Page loaded");

        // Get document
        let doc = dom::methods::GetDocument::new().send(&session).await?;
        println!("Document node ID: {}", doc.root.node_id);

        // Query selector for h1
        let result = dom::methods::QuerySelector::new(doc.root.node_id, "h1")
            .send(&session)
            .await?;

        if result.node_id > 0 {
            println!("Found h1 element with node ID: {}", result.node_id);
        }

        // Query all paragraphs
        let result = dom::methods::QuerySelectorAll::new(doc.root.node_id, "p")
            .send(&session)
            .await?;
        println!("Found {} paragraph elements", result.node_ids.len());

        Ok(())
    }
    .await;

    support::finish(&cdp, target_id, operation).await
}

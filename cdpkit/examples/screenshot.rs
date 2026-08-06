// Screenshot example: Capture page screenshot
mod support;

use cdpkit::{page, target, EventBuffer, CDP};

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
        let mut events = page::events::LoadEventFired::subscribe(&session, buffer);
        page::methods::Enable::new().send(&session).await?;

        // Navigate and wait for load
        println!("Navigating to https://example.com");
        page::methods::Navigate::new("https://example.com")
            .send(&session)
            .await?;
        support::next_event(&mut events, "Page.loadEventFired").await?;
        println!("Page loaded");

        // Wait a bit for rendering
        tokio::time::sleep(tokio::time::Duration::from_secs(1)).await;

        // Capture screenshot
        println!("Capturing screenshot...");
        let result = page::methods::CaptureScreenshot::new()
            .with_format(page::types::CaptureScreenshotFormat::Png)
            .send(&session)
            .await?;

        // Decode and save
        use base64::Engine;
        let image_data = base64::engine::general_purpose::STANDARD.decode(&result.data)?;
        std::fs::write("screenshot.png", &image_data)?;
        println!(
            "Screenshot saved to screenshot.png ({} bytes)",
            image_data.len()
        );

        Ok(())
    }
    .await;

    support::finish(&cdp, target_id, operation).await
}

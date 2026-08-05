use cdpkit::{target, CDP};
use futures::{Stream, StreamExt};
use std::error::Error;
use std::io;
use std::time::Duration;

const EVENT_WAIT_TIMEOUT: Duration = Duration::from_secs(15);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[allow(dead_code)]
pub async fn next_event<S, T>(events: &mut S, name: &str) -> Result<T, Box<dyn Error>>
where
    S: Stream<Item = Result<T, cdpkit::CdpError>> + Unpin,
{
    match tokio::time::timeout(EVENT_WAIT_TIMEOUT, events.next()).await {
        Ok(Some(Ok(event))) => Ok(event),
        Ok(Some(Err(error))) => Err(Box::new(error)),
        Ok(None) => Err(Box::new(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("{name} event stream closed before an event arrived"),
        ))),
        Err(_) => Err(Box::new(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("timed out waiting for {name}"),
        ))),
    }
}

pub async fn finish(
    cdp: &CDP,
    target_id: String,
    operation: Result<(), Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let target_cleanup = target::methods::CloseTarget::new(target_id).send(cdp).await;
    cdp.close();
    let shutdown = tokio::time::timeout(SHUTDOWN_TIMEOUT, cdp.closed()).await;

    operation?;
    target_cleanup?;
    shutdown.map_err(|_| {
        Box::new(io::Error::new(
            io::ErrorKind::TimedOut,
            "timed out waiting for CDP shutdown",
        )) as Box<dyn Error>
    })?;
    Ok(())
}

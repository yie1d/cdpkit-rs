use cdpkit::{page, target, CDP};
use futures::{Stream, StreamExt};
use std::error::Error;
use std::io;
use std::time::Duration;

const EVENT_WAIT_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_TARGET_TIMEOUT: Duration = Duration::from_secs(3);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

fn connection_env(
    name: &str,
    value: Result<String, std::env::VarError>,
) -> Result<Option<String>, io::Error> {
    match value {
        Ok(value) => {
            let value = value.trim();
            if value.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{name} must not be empty"),
                ));
            }
            Ok(Some(value.to_owned()))
        }
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{name} is not valid Unicode"),
        )),
    }
}

pub async fn connect() -> Result<CDP, Box<dyn Error>> {
    if let Some(url) = connection_env("CDP_WS_URL", std::env::var("CDP_WS_URL"))? {
        return Ok(CDP::connect_ws(&url).await?);
    }

    let host = connection_env("CDP_HOST", std::env::var("CDP_HOST"))?
        .unwrap_or_else(|| "localhost:9222".to_string());
    Ok(CDP::connect(&host).await?)
}

pub async fn navigate(
    session: &cdpkit::Session,
    url: &str,
) -> Result<page::responses::NavigateResponse, Box<dyn Error>> {
    let response = page::methods::Navigate::new(url).send(session).await?;
    if let Some(error_text) = &response.error_text {
        return Err(Box::new(io::Error::other(format!(
            "navigation to {url} failed: {error_text}"
        ))));
    }
    Ok(response)
}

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
    let target_cleanup = tokio::time::timeout(
        CLOSE_TARGET_TIMEOUT,
        target::methods::CloseTarget::new(target_id).send(cdp),
    )
    .await;
    cdp.close();
    let shutdown = tokio::time::timeout(SHUTDOWN_TIMEOUT, cdp.closed()).await;

    operation?;
    match target_cleanup {
        Ok(result) => {
            result?;
        }
        Err(_) => {
            return Err(Box::new(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out closing the example target",
            )));
        }
    }
    shutdown.map_err(|_| {
        Box::new(io::Error::new(
            io::ErrorKind::TimedOut,
            "timed out waiting for CDP shutdown",
        )) as Box<dyn Error>
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::connection_env;
    use std::env::VarError;
    use std::ffi::OsString;
    use std::io;

    #[test]
    fn connection_env_distinguishes_missing_invalid_and_configured_values() {
        assert_eq!(
            connection_env("CDP_HOST", Err(VarError::NotPresent)).unwrap(),
            None
        );
        assert_eq!(
            connection_env("CDP_HOST", Ok("  localhost:9333  ".to_string())).unwrap(),
            Some("localhost:9333".to_string())
        );

        for name in ["CDP_WS_URL", "CDP_HOST"] {
            let empty = connection_env(name, Ok("  ".to_string())).unwrap_err();
            assert_eq!(empty.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(empty.to_string(), format!("{name} must not be empty"));

            let non_unicode =
                connection_env(name, Err(VarError::NotUnicode(OsString::from("invalid"))))
                    .unwrap_err();
            assert_eq!(non_unicode.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                non_unicode.to_string(),
                format!("{name} is not valid Unicode")
            );
        }
    }
}

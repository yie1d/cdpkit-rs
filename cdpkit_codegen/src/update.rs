use crate::error::UpdateError;
use crate::{fetch, generator, output, parser};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct CodegenPaths {
    browser_json: PathBuf,
    js_json: PathBuf,
    generated_rust: PathBuf,
}

impl CodegenPaths {
    pub fn new(protocol_directory: PathBuf, generated_rust: PathBuf) -> Self {
        Self {
            browser_json: protocol_directory.join("browser_protocol.json"),
            js_json: protocol_directory.join("js_protocol.json"),
            generated_rust,
        }
    }

    pub fn browser_json(&self) -> &Path {
        &self.browser_json
    }

    pub fn js_json(&self) -> &Path {
        &self.js_json
    }

    pub fn generated_rust(&self) -> &Path {
        &self.generated_rust
    }

    fn destinations(&self) -> [PathBuf; 3] {
        [
            self.browser_json.clone(),
            self.js_json.clone(),
            self.generated_rust.clone(),
        ]
    }
}

pub async fn update_from_upstream(paths: &CodegenPaths) -> Result<(), UpdateError> {
    let snapshots = fetch::download_protocols().await?;
    apply_snapshots(paths, snapshots.browser, snapshots.js)
}

pub fn generate_from_files(paths: &CodegenPaths) -> Result<(), UpdateError> {
    let browser = std::fs::read_to_string(paths.browser_json()).map_err(|source| {
        output::OutputError::Prepare {
            path: paths.browser_json().to_path_buf(),
            operation: "read snapshot",
            source,
            cleanup_failures: Vec::new(),
            recovery_paths: Vec::new(),
        }
    })?;
    let js = std::fs::read_to_string(paths.js_json()).map_err(|source| {
        output::OutputError::Prepare {
            path: paths.js_json().to_path_buf(),
            operation: "read snapshot",
            source,
            cleanup_failures: Vec::new(),
            recovery_paths: Vec::new(),
        }
    })?;
    apply_snapshots(paths, browser, js)
}

pub fn apply_snapshots(
    paths: &CodegenPaths,
    browser: String,
    js: String,
) -> Result<(), UpdateError> {
    apply_snapshots_with(
        paths,
        browser,
        js,
        output::format_rust_source,
        output::replace_files_transactionally,
    )
}

fn apply_snapshots_with<Format, Transaction>(
    paths: &CodegenPaths,
    browser: String,
    js: String,
    format: Format,
    transaction: Transaction,
) -> Result<(), UpdateError>
where
    Format: FnOnce(&str) -> Result<Vec<u8>, output::OutputError>,
    Transaction: FnOnce(&[(PathBuf, Vec<u8>)]) -> Result<(), output::OutputError>,
{
    let destinations = paths.destinations();
    output::validate_distinct_destinations(destinations.iter())?;
    let browser = normalize_lf(browser);
    let js = normalize_lf(js);
    let browser_protocol: parser::Protocol =
        serde_json::from_str(&browser).map_err(|source| UpdateError::Parse {
            snapshot: "browser_protocol.json",
            source,
        })?;
    let js_protocol: parser::Protocol =
        serde_json::from_str(&js).map_err(|source| UpdateError::Parse {
            snapshot: "js_protocol.json",
            source,
        })?;
    let generated = generator::generate_code(&[browser_protocol, js_protocol])?;
    let formatted = format(&generated)?;
    let entries = vec![
        (paths.browser_json.clone(), browser.into_bytes()),
        (paths.js_json.clone(), js.into_bytes()),
        (paths.generated_rust.clone(), formatted),
    ];
    transaction(&entries)?;
    Ok(())
}

fn normalize_lf(value: String) -> String {
    value.replace("\r\n", "\n").replace('\r', "\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::OutputError;
    use std::cell::Cell;
    use std::fs;
    use std::io;

    fn protocol(domain: &str, minor: &str) -> String {
        format!(
            "{{\r\n  \"version\": {{ \"major\": \"1\", \"minor\": \"{minor}\" }},\r\n  \"domains\": [{{ \"domain\": \"{domain}\" }}]\r\n}}\r\n"
        )
    }

    fn seeded_paths(root: &Path) -> CodegenPaths {
        let protocol_dir = root.join("protocol");
        let generated = root.join("src").join("protocol.rs");
        fs::create_dir_all(&protocol_dir).unwrap();
        fs::create_dir_all(generated.parent().unwrap()).unwrap();
        fs::write(
            protocol_dir.join("browser_protocol.json"),
            b"old browser\r\n",
        )
        .unwrap();
        fs::write(protocol_dir.join("js_protocol.json"), b"old js\r\n").unwrap();
        fs::write(&generated, b"old generated\r\n").unwrap();
        CodegenPaths::new(protocol_dir, generated)
    }

    fn assert_original_bytes(paths: &CodegenPaths) {
        assert_eq!(fs::read(paths.browser_json()).unwrap(), b"old browser\r\n");
        assert_eq!(fs::read(paths.js_json()).unwrap(), b"old js\r\n");
        assert_eq!(
            fs::read(paths.generated_rust()).unwrap(),
            b"old generated\r\n"
        );
    }

    #[test]
    fn parse_failure_happens_before_transaction() {
        let directory = tempfile::tempdir().unwrap();
        let paths = seeded_paths(directory.path());
        let transaction_called = Cell::new(false);

        apply_snapshots_with(
            &paths,
            "not json".to_string(),
            protocol("Runtime", "3"),
            |source| Ok(source.as_bytes().to_vec()),
            |_| {
                transaction_called.set(true);
                Ok(())
            },
        )
        .expect_err("invalid JSON must fail");

        assert!(!transaction_called.get());
        assert_original_bytes(&paths);
    }

    #[test]
    fn semantic_generation_failure_happens_before_transaction() {
        let directory = tempfile::tempdir().unwrap();
        let paths = seeded_paths(directory.path());
        let formatter_called = Cell::new(false);
        let transaction_called = Cell::new(false);

        apply_snapshots_with(
            &paths,
            protocol("Browser", "3"),
            protocol("Runtime", "4"),
            |source| {
                formatter_called.set(true);
                Ok(source.as_bytes().to_vec())
            },
            |_| {
                transaction_called.set(true);
                Ok(())
            },
        )
        .expect_err("version mismatch must fail generation");

        assert!(!formatter_called.get());
        assert!(!transaction_called.get());
        assert_original_bytes(&paths);
    }

    #[test]
    fn formatter_failure_happens_before_transaction() {
        let directory = tempfile::tempdir().unwrap();
        let paths = seeded_paths(directory.path());
        let transaction_called = Cell::new(false);

        apply_snapshots_with(
            &paths,
            protocol("Browser", "3"),
            protocol("Runtime", "3"),
            |_| {
                Err(OutputError::RustfmtSpawn {
                    program: "rustup".into(),
                    source: io::Error::new(io::ErrorKind::NotFound, "injected missing rustup"),
                })
            },
            |_| {
                transaction_called.set(true);
                Ok(())
            },
        )
        .expect_err("formatter failure must abort before persistence");

        assert!(!transaction_called.get());
        assert_original_bytes(&paths);
    }

    #[test]
    fn prepared_transaction_is_lf_normalized_and_ordered() {
        let directory = tempfile::tempdir().unwrap();
        let paths = seeded_paths(directory.path());
        let mut captured = Vec::new();

        apply_snapshots_with(
            &paths,
            protocol("Browser", "3"),
            protocol("Runtime", "3"),
            |source| Ok(source.as_bytes().to_vec()),
            |entries| {
                captured = entries.to_vec();
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(
            captured.iter().map(|(path, _)| path).collect::<Vec<_>>(),
            vec![
                paths.browser_json(),
                paths.js_json(),
                paths.generated_rust()
            ]
        );
        assert!(captured.iter().all(|(_, bytes)| !bytes.contains(&b'\r')));
    }

    #[test]
    fn lexical_duplicate_destinations_are_rejected_before_formatter() {
        let directory = tempfile::tempdir().unwrap();
        let protocol_directory = directory.path().join("protocol");
        fs::create_dir_all(&protocol_directory).unwrap();
        let browser_json = protocol_directory.join("browser_protocol.json");
        let paths = CodegenPaths {
            browser_json: browser_json.clone(),
            js_json: protocol_directory.join("js_protocol.json"),
            generated_rust: protocol_directory
                .join("nested")
                .join("..")
                .join("browser_protocol.json"),
        };
        fs::write(&browser_json, b"original browser").unwrap();
        fs::write(paths.js_json(), b"original javascript").unwrap();
        let formatter_called = Cell::new(false);
        let transaction_called = Cell::new(false);

        let error = apply_snapshots_with(
            &paths,
            protocol("Browser", "3"),
            protocol("Runtime", "3"),
            |source| {
                formatter_called.set(true);
                Ok(source.as_bytes().to_vec())
            },
            |_| {
                transaction_called.set(true);
                Ok(())
            },
        )
        .expect_err("duplicate destinations must fail before formatting");

        assert!(matches!(
            error,
            UpdateError::Output(OutputError::DuplicateDestinations { .. })
        ));
        assert!(!formatter_called.get());
        assert!(!transaction_called.get());
        assert_eq!(fs::read(browser_json).unwrap(), b"original browser");
    }
}

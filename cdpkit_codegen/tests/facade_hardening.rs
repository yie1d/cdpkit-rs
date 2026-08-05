use cdpkit_codegen::{apply_snapshots, CodegenPaths, OutputError, UpdateError};
use fs2::FileExt;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

fn protocol(domain: &str) -> String {
    format!(
        "{{\r\n  \"version\": {{ \"major\": \"1\", \"minor\": \"3\" }},\r\n  \"domains\": [{{ \"domain\": \"{domain}\" }}]\r\n}}\r\n"
    )
}

fn seeded_paths(root: &Path) -> CodegenPaths {
    let protocol_directory = root.join("protocol");
    let generated_rust = root.join("generated").join("protocol.rs");
    fs::create_dir_all(&protocol_directory).unwrap();
    fs::create_dir_all(generated_rust.parent().unwrap()).unwrap();
    fs::write(
        protocol_directory.join("browser_protocol.json"),
        b"old browser\r\n",
    )
    .unwrap();
    fs::write(
        protocol_directory.join("js_protocol.json"),
        b"old javascript\r\n",
    )
    .unwrap();
    fs::write(&generated_rust, b"old generated\r\n").unwrap();
    CodegenPaths::new(protocol_directory, generated_rust)
}

fn transaction_artifacts(directory: &Path) -> Vec<PathBuf> {
    let mut paths = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with(".cdpkit-stage-") || name.starts_with(".cdpkit-backup-")
        })
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

#[test]
fn facade_updates_both_destination_directories_and_cleans_artifacts() {
    let directory = tempfile::tempdir().unwrap();
    let paths = seeded_paths(directory.path());

    apply_snapshots(&paths, protocol("Browser"), protocol("Runtime")).unwrap();

    assert!(fs::read_to_string(paths.browser_json())
        .unwrap()
        .contains("\"domain\": \"Browser\""));
    assert!(fs::read_to_string(paths.js_json())
        .unwrap()
        .contains("\"domain\": \"Runtime\""));
    assert!(fs::read_to_string(paths.generated_rust())
        .unwrap()
        .starts_with("// Auto-generated from Chrome DevTools Protocol"));
    assert!(transaction_artifacts(paths.browser_json().parent().unwrap()).is_empty());
    assert!(transaction_artifacts(paths.generated_rust().parent().unwrap()).is_empty());
}

#[test]
fn lexical_duplicate_destinations_fail_before_formatting_or_writes() {
    let directory = tempfile::tempdir().unwrap();
    let protocol_directory = directory.path().join("protocol");
    fs::create_dir_all(&protocol_directory).unwrap();
    let browser = protocol_directory.join("browser_protocol.json");
    let javascript = protocol_directory.join("js_protocol.json");
    fs::write(&browser, b"old browser").unwrap();
    fs::write(&javascript, b"old javascript").unwrap();
    let generated_alias = protocol_directory
        .join("nested")
        .join("..")
        .join("browser_protocol.json");
    let paths = CodegenPaths::new(protocol_directory.clone(), generated_alias);

    let error = apply_snapshots(&paths, protocol("Browser"), protocol("Runtime"))
        .expect_err("lexical aliases must be rejected");

    assert!(matches!(
        error,
        UpdateError::Output(OutputError::DuplicateDestinations { .. })
    ));
    assert_eq!(fs::read(&browser).unwrap(), b"old browser");
    assert_eq!(fs::read(&javascript).unwrap(), b"old javascript");
    assert!(transaction_artifacts(&protocol_directory).is_empty());
}

#[test]
fn concurrent_process_lock_refuses_the_facade_update() {
    let directory = tempfile::tempdir().unwrap();
    let paths = seeded_paths(directory.path());
    let lock_path = paths
        .browser_json()
        .parent()
        .unwrap()
        .join(".cdpkit-codegen.lock");
    let reported_lock_path = fs::canonicalize(paths.browser_json().parent().unwrap())
        .unwrap()
        .join(".cdpkit-codegen.lock");
    let ready_path = directory.path().join("lock-ready");
    let release_path = directory.path().join("lock-release");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "hold_codegen_lock_for_parent"])
        .env("CDPKIT_TEST_LOCK_PATH", &lock_path)
        .env("CDPKIT_TEST_READY_PATH", &ready_path)
        .env("CDPKIT_TEST_RELEASE_PATH", &release_path)
        .spawn()
        .unwrap();

    wait_for_path(&ready_path);
    let error = apply_snapshots(&paths, protocol("Browser"), protocol("Runtime"))
        .expect_err("a held cross-process lock must refuse a concurrent update");
    fs::write(&release_path, b"release").unwrap();
    let status = child.wait().unwrap();

    assert!(status.success(), "lock holder failed with {status}");
    assert!(
        matches!(
            error,
            UpdateError::Output(OutputError::TransactionLocked { ref path }) if path == &reported_lock_path
        ),
        "{error:?}"
    );
}

#[test]
fn shared_generated_directory_lock_refuses_update_across_protocol_directories() {
    let directory = tempfile::tempdir().unwrap();
    let paths = seeded_paths(directory.path());
    let lock_path = paths
        .generated_rust()
        .parent()
        .unwrap()
        .join(".cdpkit-codegen.lock");
    let reported_lock_path = fs::canonicalize(paths.generated_rust().parent().unwrap())
        .unwrap()
        .join(".cdpkit-codegen.lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    lock.try_lock_exclusive().unwrap();

    let error = apply_snapshots(&paths, protocol("Browser"), protocol("Runtime"))
        .expect_err("every destination directory must participate in locking");

    assert!(
        matches!(
            error,
            UpdateError::Output(OutputError::TransactionLocked { ref path }) if path == &reported_lock_path
        ),
        "{error:?}"
    );
    lock.unlock().unwrap();
}

#[test]
#[ignore = "subprocess helper"]
fn hold_codegen_lock_for_parent() {
    let lock_path = PathBuf::from(std::env::var_os("CDPKIT_TEST_LOCK_PATH").unwrap());
    let ready_path = PathBuf::from(std::env::var_os("CDPKIT_TEST_READY_PATH").unwrap());
    let release_path = PathBuf::from(std::env::var_os("CDPKIT_TEST_RELEASE_PATH").unwrap());
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .unwrap();
    lock.try_lock_exclusive().unwrap();
    fs::write(ready_path, b"ready").unwrap();
    wait_for_path(&release_path);
    lock.unlock().unwrap();
}

#[test]
fn codegen_exposes_only_the_root_facade() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let library = fs::read_to_string(manifest.join("src/lib.rs")).unwrap();
    let binary = fs::read_to_string(manifest.join("src/bin/generate.rs")).unwrap();

    for internal in [
        "fetch",
        "generator",
        "output",
        "parser",
        "semantic",
        "update",
    ] {
        assert!(
            !library.contains(&format!("pub mod {internal}")),
            "{internal} must not be a public module"
        );
    }
    assert!(!binary.contains("generator::"));
    assert!(!binary.contains("output::"));
    assert!(!binary.contains("parser::"));
    assert!(!binary.contains("update::"));
    let legacy_transaction_test = manifest.join("tests/output_transaction.rs");
    if legacy_transaction_test.exists() {
        let source = fs::read_to_string(legacy_transaction_test).unwrap();
        assert!(!source.contains("include!"));
    }
}

fn wait_for_path(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        assert!(Instant::now() < deadline, "timed out waiting for {path:?}");
        thread::sleep(Duration::from_millis(10));
    }
}

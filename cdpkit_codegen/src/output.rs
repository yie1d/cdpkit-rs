use fs2::FileExt;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::{Builder, NamedTempFile};
use thiserror::Error;

const RUSTFMT_PROGRAM: &str = "rustup";
const RUSTFMT_ARGS: &[&str] = &["run", "1.75.0", "rustfmt", "--edition", "2021"];
const LOCK_FILE_NAME: &str = ".cdpkit-codegen.lock";
const STAGE_PREFIX: &str = ".cdpkit-stage-";
const BACKUP_PREFIX: &str = ".cdpkit-backup-";
const MISSING_BACKUP_PREFIX: &str = ".cdpkit-backup-missing-";

#[derive(Debug, Error)]
pub enum OutputError {
    #[error("failed to spawn rustfmt at {program:?}: {source}")]
    RustfmtSpawn {
        program: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error(
        "failed to write rustfmt stdin: {source}; rustfmt status: {status:?}; rustfmt wait error: {wait_error:?}; rustfmt stderr: {stderr}"
    )]
    RustfmtStdin {
        #[source]
        source: io::Error,
        status: Option<std::process::ExitStatus>,
        wait_error: Option<io::Error>,
        stderr: String,
    },

    #[error("failed to wait for rustfmt: {source}")]
    RustfmtWait {
        #[source]
        source: io::Error,
    },

    #[error("rustfmt failed with status {status}: {stderr}")]
    RustfmtFailed {
        status: std::process::ExitStatus,
        stderr: String,
    },

    #[error("rustfmt stdout was not UTF-8: {source}")]
    RustfmtUtf8 {
        #[source]
        source: std::string::FromUtf8Error,
    },

    #[error("output path has no parent directory: {path:?}")]
    MissingParent { path: PathBuf },

    #[error("output destinations are not distinct: {paths:?}")]
    DuplicateDestinations { paths: Vec<PathBuf> },

    #[error(
        "failed to {operation} temporary output for {path:?}: {source}; cleanup failures: {cleanup_failures:?}; retained recovery paths: {recovery_paths:?}"
    )]
    Prepare {
        path: PathBuf,
        operation: &'static str,
        #[source]
        source: io::Error,
        cleanup_failures: Vec<String>,
        recovery_paths: Vec<PathBuf>,
    },

    #[error("another codegen transaction holds lock {path:?}")]
    TransactionLocked { path: PathBuf },

    #[error("failed to {operation} transaction lock {path:?}: {source}")]
    Lock {
        path: PathBuf,
        operation: &'static str,
        #[source]
        source: io::Error,
    },

    #[error(
        "failed to clean transaction artifacts: {cleanup_failures:?}; retained recovery paths: {recovery_paths:?}"
    )]
    Cleanup {
        cleanup_failures: Vec<String>,
        recovery_paths: Vec<PathBuf>,
    },

    #[error(
        "failed to commit output {path:?}: {commit}; rollback failures: {rollback_failures:?}; cleanup failures: {cleanup_failures:?}; retained recovery paths: {recovery_paths:?}"
    )]
    Transaction {
        path: PathBuf,
        commit: String,
        rollback_failures: Box<Vec<String>>,
        cleanup_failures: Box<Vec<String>>,
        recovery_paths: Box<Vec<PathBuf>>,
    },

    #[error("recovery artifacts must be resolved before update: {paths:?}")]
    RecoveryArtifacts { paths: Vec<PathBuf> },

    #[error(
        "transaction result: {primary:?}; transaction lock finalization failures: {lock_failures:?}"
    )]
    Finalization {
        primary: Option<Box<OutputError>>,
        lock_failures: Box<Vec<String>>,
    },
}

pub(crate) fn format_rust_source(source: &str) -> Result<Vec<u8>, OutputError> {
    format_rust_source_with(Path::new(RUSTFMT_PROGRAM), RUSTFMT_ARGS, source)
}

fn format_rust_source_with(
    program: &Path,
    arguments: &[&str],
    source: &str,
) -> Result<Vec<u8>, OutputError> {
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| OutputError::RustfmtSpawn {
            program: program.to_path_buf(),
            source,
        })?;

    let mut stdin = child
        .stdin
        .take()
        .expect("piped rustfmt stdin must be available");
    let write_result = stdin.write_all(source.as_bytes());
    drop(stdin);
    let output = match (write_result, child.wait_with_output()) {
        (Err(source), Ok(output)) => {
            return Err(OutputError::RustfmtStdin {
                source,
                status: Some(output.status),
                wait_error: None,
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            });
        }
        (Err(source), Err(wait_error)) => {
            return Err(OutputError::RustfmtStdin {
                source,
                status: None,
                wait_error: Some(wait_error),
                stderr: String::new(),
            });
        }
        (Ok(()), Ok(output)) => output,
        (Ok(()), Err(source)) => return Err(OutputError::RustfmtWait { source }),
    };
    if !output.status.success() {
        return Err(OutputError::RustfmtFailed {
            status: output.status,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }

    String::from_utf8(output.stdout)
        .map(String::into_bytes)
        .map_err(|source| OutputError::RustfmtUtf8 { source })
}

#[cfg(test)]
pub(crate) fn replace_file(path: &Path, contents: &[u8]) -> Result<(), OutputError> {
    replace_files_transactionally(&[(path.to_path_buf(), contents.to_vec())])
}

pub(crate) fn replace_files_transactionally(
    entries: &[(PathBuf, Vec<u8>)],
) -> Result<(), OutputError> {
    validate_distinct_destinations(entries.iter().map(|(path, _)| path))?;
    let lock_paths = transaction_lock_paths(entries)?;
    let mut operations = RealFileOperations;
    replace_files_transactionally_with_lock_paths(entries, &lock_paths, &mut operations)
}

#[cfg(test)]
pub(crate) fn replace_files_transactionally_at(
    entries: &[(PathBuf, Vec<u8>)],
    lock_path: &Path,
) -> Result<(), OutputError> {
    let mut operations = RealFileOperations;
    replace_files_transactionally_with_operations(entries, lock_path, &mut operations)
}

#[cfg(test)]
fn replace_files_transactionally_with_operations(
    entries: &[(PathBuf, Vec<u8>)],
    lock_path: &Path,
    operations: &mut impl FileOperations,
) -> Result<(), OutputError> {
    validate_distinct_destinations(entries.iter().map(|(path, _)| path))?;
    replace_files_transactionally_with_lock_paths(entries, &[lock_path.to_path_buf()], operations)
}

fn replace_files_transactionally_with_lock_paths(
    entries: &[(PathBuf, Vec<u8>)],
    lock_paths: &[PathBuf],
    operations: &mut impl FileOperations,
) -> Result<(), OutputError> {
    let mut locks = Vec::with_capacity(lock_paths.len());
    for path in lock_paths {
        match acquire_transaction_lock(path) {
            Ok(lock) => locks.push(lock),
            Err(error) => {
                let failures = release_transaction_locks(locks);
                return combine_transaction_and_lock_failures(Err(error), failures);
            }
        }
    }
    let result = run_transaction(entries, operations);
    let failures = release_transaction_locks(locks);
    combine_transaction_and_lock_failures(result, failures)
}

fn transaction_lock_paths(entries: &[(PathBuf, Vec<u8>)]) -> Result<Vec<PathBuf>, OutputError> {
    if entries.is_empty() {
        return Err(OutputError::DuplicateDestinations { paths: Vec::new() });
    }
    let mut directories = entries
        .iter()
        .map(|(path, _)| comparable_path(output_parent(path)?))
        .collect::<Result<Vec<_>, _>>()?;
    directories.sort_by_key(|path| path_sort_key(path));
    directories.dedup_by(|left, right| paths_equal(left, right));
    Ok(directories
        .into_iter()
        .map(|directory| directory.join(LOCK_FILE_NAME))
        .collect())
}

#[cfg(windows)]
fn path_sort_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

#[cfg(not(windows))]
fn path_sort_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn release_transaction_locks(locks: Vec<TransactionLock>) -> Vec<String> {
    locks
        .into_iter()
        .rev()
        .filter_map(|lock| lock.release().err().map(|error| error.to_string()))
        .collect()
}

fn combine_transaction_and_lock_failures(
    result: Result<(), OutputError>,
    lock_failures: Vec<String>,
) -> Result<(), OutputError> {
    if lock_failures.is_empty() {
        result
    } else {
        Err(OutputError::Finalization {
            primary: result.err().map(Box::new),
            lock_failures: Box::new(lock_failures),
        })
    }
}

fn run_transaction(
    entries: &[(PathBuf, Vec<u8>)],
    operations: &mut impl FileOperations,
) -> Result<(), OutputError> {
    ensure_no_recovery_artifacts(entries.iter().map(|(path, _)| path))?;

    let mut staged = Vec::with_capacity(entries.len());
    for (path, contents) in entries {
        let parent = output_parent(path)?;
        let replacement =
            match write_temp_file(parent, path, &temp_prefix(STAGE_PREFIX, path), contents) {
                Ok(replacement) => replacement,
                Err(error) => return cleanup_after_prepare_error(error, &mut staged, operations),
            };
        staged.push(StagedOutput {
            destination: path.clone(),
            replacement: Some(replacement),
            backup: None,
            original_existed: false,
        });
        let backup = match fs::read(path) {
            Ok(original) => {
                match write_temp_file(parent, path, &temp_prefix(BACKUP_PREFIX, path), &original) {
                    Ok(backup) => {
                        staged.last_mut().unwrap().original_existed = true;
                        backup
                    }
                    Err(error) => {
                        return cleanup_after_prepare_error(error, &mut staged, operations)
                    }
                }
            }
            Err(source) if source.kind() == io::ErrorKind::NotFound => {
                match write_temp_file(parent, path, &temp_prefix(MISSING_BACKUP_PREFIX, path), &[])
                {
                    Ok(backup) => backup,
                    Err(error) => {
                        return cleanup_after_prepare_error(error, &mut staged, operations)
                    }
                }
            }
            Err(source) => {
                let error = prepare_error(path, "read original", source, Vec::new());
                return cleanup_after_prepare_error(error, &mut staged, operations);
            }
        };
        staged.last_mut().unwrap().backup = Some(backup);
    }

    for index in 0..staged.len() {
        let destination = staged[index].destination.clone();
        let replacement = staged[index]
            .replacement
            .take()
            .expect("uncommitted staged output must own its replacement");
        if let Err(commit) = operations.persist(replacement, &destination) {
            staged[index].replacement = Some(commit.file);
            let mut rollback_failures = Vec::new();
            let mut restore_artifacts = Vec::new();
            for rollback_index in (0..index).rev() {
                if let Err(failure) =
                    rollback_output(&staged[rollback_index], operations, &mut restore_artifacts)
                {
                    rollback_failures.push(failure);
                }
            }
            let mut cleanup = if rollback_failures.is_empty() {
                cleanup_outputs(&mut staged, operations)
            } else {
                let mut cleanup = retain_backups(&mut staged);
                cleanup.merge(cleanup_replacements(&mut staged, operations));
                cleanup
            };
            cleanup.merge(cleanup_named_files(restore_artifacts, operations));
            let recovery_paths = cleanup.take_sorted_recovery_paths();
            return Err(OutputError::Transaction {
                path: destination,
                commit: commit.error.to_string(),
                rollback_failures: Box::new(rollback_failures),
                cleanup_failures: Box::new(cleanup.failures),
                recovery_paths: Box::new(recovery_paths),
            });
        }
    }

    let mut cleanup = cleanup_outputs(&mut staged, operations);
    if cleanup.failures.is_empty() {
        Ok(())
    } else {
        let recovery_paths = cleanup.take_sorted_recovery_paths();
        Err(OutputError::Cleanup {
            cleanup_failures: cleanup.failures,
            recovery_paths,
        })
    }
}

struct StagedOutput {
    destination: PathBuf,
    replacement: Option<NamedTempFile>,
    backup: Option<NamedTempFile>,
    original_existed: bool,
}

struct PersistFailure {
    error: io::Error,
    file: NamedTempFile,
}

struct CleanupFailure {
    path: PathBuf,
    error: io::Error,
}

trait FileOperations {
    fn persist(&mut self, source: NamedTempFile, destination: &Path) -> Result<(), PersistFailure>;
    fn remove(&mut self, destination: &Path) -> io::Result<()>;
    fn cleanup(&mut self, artifact: NamedTempFile) -> Result<(), CleanupFailure>;
}

struct RealFileOperations;

impl FileOperations for RealFileOperations {
    fn persist(&mut self, source: NamedTempFile, destination: &Path) -> Result<(), PersistFailure> {
        match source.persist(destination) {
            Ok(file) => {
                drop(file);
                Ok(())
            }
            Err(failure) => Err(PersistFailure {
                error: failure.error,
                file: failure.file,
            }),
        }
    }

    fn remove(&mut self, destination: &Path) -> io::Result<()> {
        remove_destination(destination)
    }

    fn cleanup(&mut self, artifact: NamedTempFile) -> Result<(), CleanupFailure> {
        let path = artifact.path().to_path_buf();
        artifact
            .close()
            .map_err(|error| CleanupFailure { path, error })
    }
}

#[derive(Default)]
struct CleanupReport {
    failures: Vec<String>,
    recovery_paths: Vec<PathBuf>,
}

impl CleanupReport {
    fn push(&mut self, failure: CleanupFailure) {
        self.failures.push(format!(
            "failed to remove {}: {}",
            failure.path.display(),
            failure.error
        ));
        if failure.path.exists() {
            self.recovery_paths.push(failure.path);
        }
    }

    fn merge(&mut self, other: Self) {
        self.failures.extend(other.failures);
        self.recovery_paths.extend(other.recovery_paths);
    }

    fn take_sorted_recovery_paths(&mut self) -> Vec<PathBuf> {
        self.recovery_paths.sort();
        self.recovery_paths.dedup();
        std::mem::take(&mut self.recovery_paths)
    }
}

struct TransactionLock {
    file: File,
    path: PathBuf,
}

impl TransactionLock {
    fn release(self) -> Result<(), OutputError> {
        let result = FileExt::unlock(&self.file).map_err(|source| OutputError::Lock {
            path: self.path,
            operation: "release",
            source,
        });
        drop(self.file);
        result
    }
}

fn acquire_transaction_lock(path: &Path) -> Result<TransactionLock, OutputError> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|source| OutputError::Lock {
            path: path.to_path_buf(),
            operation: "open",
            source,
        })?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(TransactionLock {
            file,
            path: path.to_path_buf(),
        }),
        Err(source) if is_lock_contended(&source) => {
            drop(file);
            Err(OutputError::TransactionLocked {
                path: path.to_path_buf(),
            })
        }
        Err(source) => {
            drop(file);
            Err(OutputError::Lock {
                path: path.to_path_buf(),
                operation: "acquire",
                source,
            })
        }
    }
}

fn is_lock_contended(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::WouldBlock {
        return true;
    }

    #[cfg(windows)]
    {
        // Windows reports LockFileEx contention as ERROR_LOCK_VIOLATION.
        error.raw_os_error() == Some(33)
    }

    #[cfg(not(windows))]
    false
}

pub(crate) fn validate_distinct_destinations<'a>(
    paths: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<(), OutputError> {
    let paths = paths.into_iter().cloned().collect::<Vec<_>>();
    let normalized = paths
        .iter()
        .map(|path| comparable_path(path))
        .collect::<Result<Vec<_>, _>>()?;
    for left in 0..normalized.len() {
        for right in (left + 1)..normalized.len() {
            if paths_equal(&normalized[left], &normalized[right]) {
                return Err(OutputError::DuplicateDestinations {
                    paths: vec![paths[left].clone(), paths[right].clone()],
                });
            }
        }
    }
    Ok(())
}

fn comparable_path(path: &Path) -> Result<PathBuf, OutputError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|source| prepare_error(path, "resolve", source, Vec::new()))?
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if matches!(
                    normalized.components().next_back(),
                    Some(std::path::Component::Normal(_))
                ) {
                    normalized.pop();
                }
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    canonicalize_with_missing_tail(&normalized)
        .map_err(|source| prepare_error(path, "resolve", source, Vec::new()))
}

fn canonicalize_with_missing_tail(path: &Path) -> io::Result<PathBuf> {
    let mut ancestor = path;
    let mut tail = Vec::new();
    loop {
        match fs::canonicalize(ancestor) {
            Ok(mut canonical) => {
                for component in tail.iter().rev() {
                    canonical.push(component);
                }
                return Ok(canonical);
            }
            Err(source) if source.kind() == io::ErrorKind::NotFound => {
                let name = ancestor.file_name().ok_or(source)?;
                tail.push(name.to_os_string());
                ancestor = ancestor.parent().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "path has no existing ancestor")
                })?;
            }
            Err(source) => return Err(source),
        }
    }
}

#[cfg(windows)]
fn paths_equal(left: &Path, right: &Path) -> bool {
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

#[cfg(not(windows))]
fn paths_equal(left: &Path, right: &Path) -> bool {
    left == right
}

fn output_parent(path: &Path) -> Result<&Path, OutputError> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => Ok(parent),
        Some(_) => Ok(Path::new(".")),
        None => Err(OutputError::MissingParent {
            path: path.to_path_buf(),
        }),
    }
}

fn ensure_no_recovery_artifacts<'a>(
    paths: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<(), OutputError> {
    let mut patterns_by_directory = BTreeMap::<PathBuf, Vec<String>>::new();
    for path in paths {
        let parent = output_parent(path)?.to_path_buf();
        let patterns = patterns_by_directory.entry(parent).or_default();
        patterns.push(temp_prefix(STAGE_PREFIX, path));
        patterns.push(temp_prefix(BACKUP_PREFIX, path));
        patterns.push(temp_prefix(MISSING_BACKUP_PREFIX, path));
    }

    let mut artifacts = Vec::new();
    for (directory, patterns) in patterns_by_directory {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(source) if source.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(prepare_error(
                    &directory,
                    "scan recovery artifacts",
                    source,
                    Vec::new(),
                ));
            }
        };
        for entry in entries {
            let entry = entry.map_err(|source| {
                prepare_error(&directory, "scan recovery artifacts", source, Vec::new())
            })?;
            let file_name = entry.file_name();
            let file_name = file_name.to_string_lossy();
            if patterns
                .iter()
                .any(|prefix| artifact_name_has_prefix(&file_name, prefix))
            {
                artifacts.push(entry.path());
            }
        }
    }
    artifacts.sort();
    artifacts.dedup();
    if artifacts.is_empty() {
        Ok(())
    } else {
        Err(OutputError::RecoveryArtifacts { paths: artifacts })
    }
}

#[cfg(windows)]
fn artifact_name_has_prefix(name: &str, prefix: &str) -> bool {
    name.get(..prefix.len())
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(prefix))
}

#[cfg(not(windows))]
fn artifact_name_has_prefix(name: &str, prefix: &str) -> bool {
    name.starts_with(prefix)
}

fn rollback_output(
    staged: &StagedOutput,
    operations: &mut impl FileOperations,
    restore_artifacts: &mut Vec<NamedTempFile>,
) -> Result<(), String> {
    if !staged.original_existed {
        return operations.remove(&staged.destination).map_err(|source| {
            format!(
                "failed to restore {}: {}",
                staged.destination.display(),
                source
            )
        });
    }

    let backup_path = staged
        .backup
        .as_ref()
        .expect("staged output must retain its backup during rollback")
        .path();
    let original = fs::read(backup_path).map_err(|source| {
        format!(
            "failed to read backup {}: {}",
            backup_path.display(),
            source
        )
    })?;
    let parent = output_parent(&staged.destination).map_err(|source| {
        format!(
            "failed to restore {}: {source}",
            staged.destination.display()
        )
    })?;
    let restore = write_temp_file(
        parent,
        &staged.destination,
        &temp_prefix(STAGE_PREFIX, &staged.destination),
        &original,
    )
    .map_err(|source| {
        format!(
            "failed to restore {}: {source}",
            staged.destination.display()
        )
    })?;
    match operations.persist(restore, &staged.destination) {
        Ok(()) => Ok(()),
        Err(failure) => {
            restore_artifacts.push(failure.file);
            Err(format!(
                "failed to restore {}: {}",
                staged.destination.display(),
                failure.error
            ))
        }
    }
}

fn retain_backups(staged: &mut [StagedOutput]) -> CleanupReport {
    let mut report = CleanupReport::default();
    for output in staged {
        let Some(backup) = output.backup.take() else {
            continue;
        };
        let path = backup.path().to_path_buf();
        match backup.keep() {
            Ok((file, retained_path)) => {
                drop(file);
                report.recovery_paths.push(retained_path);
            }
            Err(failure) => {
                let keep_error = failure.error;
                let cleanup_path = failure.file.path().to_path_buf();
                match failure.file.close() {
                    Ok(()) => report.failures.push(format!(
                        "failed to retain {}: {}",
                        path.display(),
                        keep_error
                    )),
                    Err(error) => report.push(CleanupFailure {
                        path: cleanup_path,
                        error: io::Error::new(
                            error.kind(),
                            format!("retain failed: {keep_error}; cleanup failed: {error}"),
                        ),
                    }),
                }
            }
        }
    }
    report
}

fn cleanup_outputs(
    staged: &mut [StagedOutput],
    operations: &mut impl FileOperations,
) -> CleanupReport {
    let mut files = Vec::new();
    for output in staged {
        if let Some(replacement) = output.replacement.take() {
            files.push(replacement);
        }
        if let Some(backup) = output.backup.take() {
            files.push(backup);
        }
    }
    cleanup_named_files(files, operations)
}

fn cleanup_replacements(
    staged: &mut [StagedOutput],
    operations: &mut impl FileOperations,
) -> CleanupReport {
    let files = staged
        .iter_mut()
        .filter_map(|output| output.replacement.take())
        .collect();
    cleanup_named_files(files, operations)
}

fn cleanup_named_files(
    files: Vec<NamedTempFile>,
    operations: &mut impl FileOperations,
) -> CleanupReport {
    let mut report = CleanupReport::default();
    for file in files {
        if let Err(failure) = operations.cleanup(file) {
            report.push(failure);
        }
    }
    report
}

fn cleanup_after_prepare_error(
    error: OutputError,
    staged: &mut [StagedOutput],
    operations: &mut impl FileOperations,
) -> Result<(), OutputError> {
    let mut cleanup = cleanup_outputs(staged, operations);
    if cleanup.failures.is_empty() {
        return Err(error);
    }
    match error {
        OutputError::Prepare {
            path,
            operation,
            source,
            mut cleanup_failures,
            mut recovery_paths,
        } => {
            cleanup_failures.extend(cleanup.failures);
            recovery_paths.extend(cleanup.recovery_paths);
            recovery_paths.sort();
            recovery_paths.dedup();
            Err(OutputError::Prepare {
                path,
                operation,
                source,
                cleanup_failures,
                recovery_paths,
            })
        }
        error => {
            let recovery_paths = cleanup.take_sorted_recovery_paths();
            Err(OutputError::Cleanup {
                cleanup_failures: vec![error.to_string()]
                    .into_iter()
                    .chain(cleanup.failures)
                    .collect(),
                recovery_paths,
            })
        }
    }
}

fn temp_prefix(prefix: &str, destination: &Path) -> String {
    let file_name = destination
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    format!("{prefix}{file_name}-")
}

fn write_temp_file(
    directory: &Path,
    destination: &Path,
    prefix: &str,
    contents: &[u8],
) -> Result<NamedTempFile, OutputError> {
    let mut file = Builder::new()
        .prefix(prefix)
        .tempfile_in(directory)
        .map_err(|source| prepare_error(destination, "create", source, Vec::new()))?;
    if let Err(source) = file.write_all(contents) {
        return Err(close_after_prepare_failure(
            file,
            destination,
            "write",
            source,
        ));
    }
    if let Err(source) = file.flush() {
        return Err(close_after_prepare_failure(
            file,
            destination,
            "flush",
            source,
        ));
    }
    if let Err(source) = file.as_file().sync_all() {
        return Err(close_after_prepare_failure(
            file,
            destination,
            "sync",
            source,
        ));
    }
    Ok(file)
}

fn close_after_prepare_failure(
    file: NamedTempFile,
    destination: &Path,
    operation: &'static str,
    source: io::Error,
) -> OutputError {
    let path = file.path().to_path_buf();
    let cleanup = match file.close() {
        Ok(()) => Vec::new(),
        Err(error) => vec![CleanupFailure { path, error }],
    };
    prepare_error(destination, operation, source, cleanup)
}

fn prepare_error(
    path: &Path,
    operation: &'static str,
    source: io::Error,
    cleanup: Vec<CleanupFailure>,
) -> OutputError {
    let mut report = CleanupReport::default();
    for failure in cleanup {
        report.push(failure);
    }
    let recovery_paths = report.take_sorted_recovery_paths();
    OutputError::Prepare {
        path: path.to_path_buf(),
        operation,
        source,
        cleanup_failures: report.failures,
        recovery_paths,
    }
}

fn remove_destination(destination: &Path) -> io::Result<()> {
    match fs::remove_file(destination) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(source),
    }
}

#[cfg(test)]
struct InjectedFileOperations {
    persist_calls: usize,
    failing_persist_calls: Vec<usize>,
    destinations: Vec<PathBuf>,
    cleanup_calls: usize,
    failing_cleanup_calls: Vec<usize>,
    failing_removals: Vec<PathBuf>,
}

#[cfg(test)]
impl InjectedFileOperations {
    fn fail_cleanup_call(call: usize) -> Self {
        Self {
            persist_calls: 0,
            failing_persist_calls: Vec::new(),
            destinations: Vec::new(),
            cleanup_calls: 0,
            failing_cleanup_calls: vec![call],
            failing_removals: Vec::new(),
        }
    }

    fn fail_replace_and_remove(call: usize, path: PathBuf) -> Self {
        Self {
            persist_calls: 0,
            failing_persist_calls: vec![call],
            destinations: Vec::new(),
            cleanup_calls: 0,
            failing_cleanup_calls: Vec::new(),
            failing_removals: vec![path],
        }
    }

    fn fail_persist_calls(calls: &[usize]) -> Self {
        Self {
            persist_calls: 0,
            failing_persist_calls: calls.to_vec(),
            destinations: Vec::new(),
            cleanup_calls: 0,
            failing_cleanup_calls: Vec::new(),
            failing_removals: Vec::new(),
        }
    }
}

#[cfg(test)]
impl FileOperations for InjectedFileOperations {
    fn persist(&mut self, source: NamedTempFile, destination: &Path) -> Result<(), PersistFailure> {
        self.persist_calls += 1;
        self.destinations.push(destination.to_path_buf());
        if self.failing_persist_calls.contains(&self.persist_calls) {
            return Err(PersistFailure {
                error: io::Error::other(format!("injected persist failure {}", self.persist_calls)),
                file: source,
            });
        }
        RealFileOperations.persist(source, destination)
    }

    fn remove(&mut self, destination: &Path) -> io::Result<()> {
        if self.failing_removals.iter().any(|path| path == destination) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected removal failure",
            ));
        }
        RealFileOperations.remove(destination)
    }

    fn cleanup(&mut self, artifact: NamedTempFile) -> Result<(), CleanupFailure> {
        self.cleanup_calls += 1;
        if self.failing_cleanup_calls.contains(&self.cleanup_calls) {
            let path = artifact.path().to_path_buf();
            let (file, retained_path) = artifact.keep().expect("test artifact must be retainable");
            drop(file);
            return Err(CleanupFailure {
                path: retained_path,
                error: io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("injected cleanup failure for {}", path.display()),
                ),
            });
        }
        RealFileOperations.cleanup(artifact)
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;

    fn entries(directory: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        ["browser_protocol.json", "js_protocol.json", "protocol.rs"]
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let path = directory.join(name);
                fs::write(&path, format!("original {index}")).unwrap();
                (path, format!("replacement {index}").into_bytes())
            })
            .collect()
    }

    fn rustfmt_program() -> &'static Path {
        Path::new(if cfg!(windows) {
            "rustfmt.exe"
        } else {
            "rustfmt"
        })
    }

    fn format_with(program: &Path, source: &str) -> Result<Vec<u8>, OutputError> {
        format_rust_source_with(program, &["--edition", "2021"], source)
    }

    fn replace_with_failures(
        entries: &[(PathBuf, Vec<u8>)],
        failing_calls: &[usize],
    ) -> Result<(), OutputError> {
        let lock_path = entries[0]
            .0
            .parent()
            .unwrap()
            .join(".cdpkit-codegen-test.lock");
        let mut operations = InjectedFileOperations::fail_persist_calls(failing_calls);
        replace_files_transactionally_with_operations(entries, &lock_path, &mut operations)
    }

    #[cfg(windows)]
    fn write_stdin_failure_program(directory: &Path) -> PathBuf {
        let path = directory.join("stdin-failure.cmd");
        fs::write(
            &path,
            "@echo off\r\n>&2 echo stdin failure diagnostic\r\nexit /b 23\r\n",
        )
        .unwrap();
        path
    }

    #[cfg(unix)]
    fn write_stdin_failure_program(directory: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = directory.join("stdin-failure.sh");
        fs::write(
            &path,
            "#!/bin/sh\nprintf 'stdin failure diagnostic\\n' >&2\nexit 23\n",
        )
        .unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }

    #[cfg(windows)]
    fn write_non_utf8_program(directory: &Path) -> PathBuf {
        let path = directory.join("non-utf8.cmd");
        fs::write(
            &path,
            "@echo off\r\npowershell.exe -NoProfile -Command \"$null = [Console]::In.ReadToEnd(); $stdout = [Console]::OpenStandardOutput(); $stdout.WriteByte(255)\"\r\n",
        )
        .unwrap();
        path
    }

    #[cfg(unix)]
    fn write_non_utf8_program(directory: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = directory.join("non-utf8.sh");
        fs::write(&path, "#!/bin/sh\ncat >/dev/null\nprintf '\\377'").unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }

    fn assert_no_transaction_artifacts(directory: &Path) {
        for entry in fs::read_dir(directory).unwrap() {
            let file_name = entry.unwrap().file_name();
            let file_name = file_name.to_string_lossy();
            assert!(!file_name.starts_with(STAGE_PREFIX), "{file_name}");
            assert!(!file_name.starts_with(BACKUP_PREFIX), "{file_name}");
        }
    }

    #[test]
    fn missing_rustfmt_is_structured_and_preserves_destination_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("generated.rs");
        let original = b"existing bytes\r\n\0";
        fs::write(&destination, original).unwrap();

        let missing = directory.path().join("definitely-missing-rustfmt");
        let error = format_with(&missing, "fn main() {}")
            .and_then(|formatted| replace_file(&destination, &formatted))
            .expect_err("a missing rustfmt executable must fail");

        assert!(matches!(error, OutputError::RustfmtSpawn { .. }));
        assert_eq!(fs::read(destination).unwrap(), original);
    }

    #[test]
    fn rustfmt_nonzero_status_is_a_hard_failure() {
        let error = format_with(rustfmt_program(), "fn {")
            .expect_err("invalid Rust must make rustfmt fail");

        assert!(matches!(error, OutputError::RustfmtFailed { .. }));
    }

    #[test]
    fn rustfmt_stdin_failure_preserves_status_and_stderr() {
        let directory = tempfile::tempdir().unwrap();
        let program = write_stdin_failure_program(directory.path());
        let source = "x".repeat(1024 * 1024);

        let error = format_with(&program, &source)
            .expect_err("a formatter that closes stdin must fail the parent write");

        match error {
            OutputError::RustfmtStdin {
                status: Some(status),
                wait_error: None,
                stderr,
                ..
            } => {
                assert_eq!(status.code(), Some(23));
                assert!(stderr.contains("stdin failure diagnostic"), "{stderr}");
            }
            error => panic!("unexpected error: {error}"),
        }
    }

    #[test]
    fn rustfmt_stdout_must_be_utf8() {
        let directory = tempfile::tempdir().unwrap();
        let program = write_non_utf8_program(directory.path());
        let source = "x".repeat(1024 * 1024);

        let error =
            format_with(&program, &source).expect_err("non-UTF-8 formatter output must fail");

        assert!(matches!(error, OutputError::RustfmtUtf8 { .. }));
    }

    #[test]
    fn rustfmt_uses_workspace_edition_for_async_source() {
        let formatted = format_with(
            rustfmt_program(),
            "async fn generated(){println!(\"formatted\");}",
        )
        .expect("valid Rust 2021 must format");

        assert_eq!(
            String::from_utf8(formatted).unwrap().replace("\r\n", "\n"),
            "async fn generated() {\n    println!(\"formatted\");\n}\n"
        );
    }

    #[test]
    fn rustfmt_command_is_pinned_exactly() {
        assert_eq!(RUSTFMT_PROGRAM, "rustup");
        assert_eq!(
            RUSTFMT_ARGS,
            ["run", "1.75.0", "rustfmt", "--edition", "2021"]
        );
    }

    #[test]
    fn successful_replace_updates_destination_without_artifacts() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("generated.rs");
        fs::write(&destination, b"old").unwrap();

        replace_file(&destination, b"new contents").unwrap();

        assert_eq!(fs::read(&destination).unwrap(), b"new contents");
        assert_no_transaction_artifacts(directory.path());
    }

    #[test]
    fn first_persist_failure_preserves_destination_bytes_and_cleans_artifacts() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("generated.rs");
        let original = b"original bytes\r\n\0";
        fs::write(&destination, original).unwrap();

        let error = replace_with_failures(&[(destination.clone(), b"replacement".to_vec())], &[1])
            .expect_err("the first persist must fail");

        assert!(error.to_string().contains("injected persist failure 1"));
        assert_eq!(fs::read(&destination).unwrap(), original);
        assert_no_transaction_artifacts(directory.path());
    }

    #[test]
    fn second_replace_failure_restores_first_original_and_cleans_artifacts() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first.json");
        let second = directory.path().join("second.json");
        fs::write(&first, b"first original").unwrap();
        fs::write(&second, b"second original").unwrap();
        let entries = vec![
            (first.clone(), b"first replacement".to_vec()),
            (second.clone(), b"second replacement".to_vec()),
        ];

        let error =
            replace_with_failures(&entries, &[2]).expect_err("the second replacement must fail");

        assert!(error.to_string().contains("injected persist failure 2"));
        assert_eq!(fs::read(&first).unwrap(), b"first original");
        assert_eq!(fs::read(&second).unwrap(), b"second original");
        assert_no_transaction_artifacts(directory.path());
    }

    #[test]
    fn rollback_error_retains_and_reports_exact_backup_paths() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first.json");
        let second = directory.path().join("second.json");
        let third = directory.path().join("third.json");
        fs::write(&first, b"first original").unwrap();
        fs::write(&second, b"second original").unwrap();
        fs::write(&third, b"third original").unwrap();
        let entries = vec![
            (first, b"first replacement".to_vec()),
            (second, b"second replacement".to_vec()),
            (third, b"third replacement".to_vec()),
        ];

        let error = replace_with_failures(&entries, &[3, 4, 5])
            .expect_err("third commit and both previous rollbacks must fail");

        match error {
            OutputError::Transaction {
                commit,
                rollback_failures,
                recovery_paths,
                ..
            } => {
                assert!(commit.contains("injected persist failure 3"), "{commit}");
                assert_eq!(rollback_failures.len(), 2, "{rollback_failures:?}");
                assert!(rollback_failures[0].contains("injected persist failure 4"));
                assert!(rollback_failures[1].contains("injected persist failure 5"));
                assert_eq!(recovery_paths.len(), 3, "{recovery_paths:?}");
                for path in recovery_paths.iter() {
                    assert!(path.exists(), "retained recovery path missing: {path:?}");
                    assert_eq!(path.parent(), Some(directory.path()));
                    assert!(
                        path.file_name()
                            .unwrap()
                            .to_string_lossy()
                            .starts_with(BACKUP_PREFIX),
                        "unexpected recovery path: {path:?}"
                    );
                }

                let refusal = replace_files_transactionally(&entries)
                    .expect_err("retained recovery artifacts must block later updates");
                assert!(matches!(
                    refusal,
                    OutputError::RecoveryArtifacts { paths } if paths == *recovery_paths
                ));
            }
            error => panic!("unexpected error: {error}"),
        }
    }

    #[test]
    fn third_failure_rolls_back_in_reverse_replacement_order() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first.json");
        let second = directory.path().join("second.json");
        let third = directory.path().join("third.rs");
        for path in [&first, &second, &third] {
            fs::write(path, format!("old {}", path.display())).unwrap();
        }
        let entries = vec![
            (first.clone(), b"first replacement".to_vec()),
            (second.clone(), b"second replacement".to_vec()),
            (third.clone(), b"third replacement".to_vec()),
        ];
        let lock_path = directory.path().join(".cdpkit-codegen-test.lock");
        let mut operations = InjectedFileOperations::fail_persist_calls(&[3]);

        replace_files_transactionally_with_operations(&entries, &lock_path, &mut operations)
            .expect_err("third replacement must fail");

        assert_eq!(
            operations.destinations,
            vec![first.clone(), second.clone(), third, second, first]
        );
    }

    #[test]
    fn failure_at_each_replacement_preserves_all_original_bytes() {
        for failing_call in 1..=3 {
            let directory = tempfile::tempdir().unwrap();
            let paths = [
                directory.path().join("browser_protocol.json"),
                directory.path().join("js_protocol.json"),
                directory.path().join("protocol.rs"),
            ];
            for (index, path) in paths.iter().enumerate() {
                fs::write(path, format!("original {index}")).unwrap();
            }
            let entries = paths
                .iter()
                .enumerate()
                .map(|(index, path)| (path.clone(), format!("replacement {index}").into_bytes()))
                .collect::<Vec<_>>();

            replace_with_failures(&entries, &[failing_call])
                .expect_err("injected replacement failure must abort");

            for (index, path) in paths.iter().enumerate() {
                assert_eq!(
                    fs::read(path).unwrap(),
                    format!("original {index}").as_bytes()
                );
            }
            assert_no_transaction_artifacts(directory.path());
        }
    }

    #[test]
    fn later_failure_restores_a_missing_original_to_missing() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.json");
        let existing = directory.path().join("existing.json");
        fs::write(&existing, b"existing original").unwrap();
        let entries = vec![
            (missing.clone(), b"created replacement".to_vec()),
            (existing.clone(), b"existing replacement".to_vec()),
        ];

        replace_with_failures(&entries, &[2]).expect_err("the second persist must fail");

        assert!(!missing.exists());
        assert_eq!(fs::read(&existing).unwrap(), b"existing original");
        assert_no_transaction_artifacts(directory.path());
    }

    #[test]
    fn generic_prefix_artifacts_owned_by_other_destinations_are_ignored() {
        let directory = tempfile::tempdir().unwrap();
        let entries = entries(directory.path());
        let unrelated = directory.path().join(".cdpkit-stage-unrelated-output-123");
        fs::write(&unrelated, b"unrelated").unwrap();

        replace_files_transactionally(&entries).unwrap();

        assert_eq!(fs::read(&unrelated).unwrap(), b"unrelated");
    }

    #[test]
    fn lock_refusal_precedes_owned_artifact_scan() {
        let directory = tempfile::tempdir().unwrap();
        let entries = entries(directory.path());
        let lock_path = directory.path().join(".cdpkit-codegen.lock");
        let lock = acquire_transaction_lock(&lock_path).unwrap();
        let owned_artifact = directory
            .path()
            .join(".cdpkit-backup-browser_protocol.json-retained");
        fs::write(owned_artifact, b"recovery").unwrap();

        let error = replace_files_transactionally_at(&entries, &lock_path)
            .expect_err("held lock must be reported before artifact state");

        assert!(matches!(error, OutputError::TransactionLocked { .. }));
        lock.release().unwrap();
    }

    #[test]
    fn lock_release_failure_preserves_primary_transaction_error() {
        let primary = OutputError::RecoveryArtifacts {
            paths: vec![PathBuf::from("retained.backup")],
        };
        let combined = combine_transaction_and_lock_failures(
            Err(primary),
            vec!["failed to release generated lock".to_string()],
        )
        .expect_err("release failure must not replace the primary error");

        match combined {
            OutputError::Finalization {
                primary: Some(primary),
                lock_failures,
            } => {
                assert!(matches!(*primary, OutputError::RecoveryArtifacts { .. }));
                assert_eq!(*lock_failures, vec!["failed to release generated lock"]);
            }
            error => panic!("unexpected error: {error}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn recovery_prefix_matching_is_case_insensitive_on_windows() {
        assert!(artifact_name_has_prefix(
            ".CDPKIT-BACKUP-PROTOCOL.RS-retained",
            ".cdpkit-backup-protocol.rs-"
        ));
    }

    #[test]
    fn cleanup_failure_is_propagated_with_exact_recovery_path() {
        let directory = tempfile::tempdir().unwrap();
        let entries = entries(directory.path());
        let lock_path = directory.path().join(".cdpkit-codegen.lock");
        let mut operations = InjectedFileOperations::fail_cleanup_call(1);

        let error =
            replace_files_transactionally_with_operations(&entries, &lock_path, &mut operations)
                .expect_err("cleanup failure must prevent false success");

        match error {
            OutputError::Cleanup {
                cleanup_failures,
                recovery_paths,
            } => {
                assert_eq!(cleanup_failures.len(), 1);
                assert_eq!(recovery_paths.len(), 1);
                assert!(recovery_paths[0].exists());
                assert!(cleanup_failures[0].contains(&recovery_paths[0].display().to_string()));
            }
            error => panic!("unexpected error: {error}"),
        }
    }

    #[test]
    fn missing_original_rollback_failure_retains_exact_recovery_marker() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("browser_protocol.json");
        let javascript = directory.path().join("js_protocol.json");
        fs::write(&javascript, b"original javascript").unwrap();
        let entries = vec![
            (missing.clone(), b"new browser".to_vec()),
            (javascript, b"new javascript".to_vec()),
        ];
        let lock_path = directory.path().join(".cdpkit-codegen.lock");
        let mut operations = InjectedFileOperations::fail_replace_and_remove(2, missing.clone());

        let error =
            replace_files_transactionally_with_operations(&entries, &lock_path, &mut operations)
                .expect_err("failed removal rollback must retain recovery state");

        match error {
            OutputError::Transaction {
                rollback_failures,
                recovery_paths,
                ..
            } => {
                assert_eq!(rollback_failures.len(), 1, "{rollback_failures:?}");
                assert!(rollback_failures[0].contains(&missing.display().to_string()));
                assert_eq!(recovery_paths.len(), 2, "{recovery_paths:?}");
                assert!(recovery_paths.iter().all(|path| path.exists()));
                assert!(recovery_paths.iter().any(|path| {
                    path.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(".cdpkit-backup-missing-browser_protocol.json-")
                }));
            }
            error => panic!("unexpected error: {error}"),
        }
    }
}

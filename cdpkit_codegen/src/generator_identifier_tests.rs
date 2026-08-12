use crate::{error::GeneratorError, generator, parser::Protocol};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn fixture() -> Protocol {
    serde_json::from_str(include_str!("../tests/fixtures/identifier_protocol.json"))
        .expect("identifier fixture must parse")
}

fn protocol_with_domain(domain_name: &str) -> Protocol {
    protocol_with_domains(&[domain_name])
}

fn protocol_with_domains(domain_names: &[&str]) -> Protocol {
    let mut protocol = fixture();
    protocol
        .domains
        .retain(|domain| domain_names.contains(&domain.domain.as_str()));
    protocol
}

#[test]
fn service_worker_domain_uses_regular_snake_case() {
    let mut protocol = fixture();
    protocol.domains.truncate(1);
    protocol.domains[0].domain = "ServiceWorker".to_string();
    let generated =
        generator::generate_code(&[protocol]).expect("ServiceWorker domain must generate");

    assert!(
        generated.contains("pub mod service_worker {"),
        "{generated}"
    );
    assert!(
        !generated.contains("pub mod serviceworker {"),
        "{generated}"
    );
}

#[test]
fn adversarial_names_generate_legal_deterministic_identifiers() {
    let generated = generator::generate_code(&[protocol_with_domain("type")])
        .expect("legal identifier fixture must generate");

    for expected in [
        "pub mod type_ {",
        "pub type Self_ = String;",
        "pub type _123Value = String;",
        "pub type FooBar = String;",
        "pub struct _123Value {",
        "pub struct _123ValueResponse {",
        "pub struct FooBar {",
        "pub type_: String,",
        "pub async_: String,",
        "pub await_: String,",
        "pub dyn_: String,",
        "pub crate_: String,",
        "pub self_: String,",
        "pub _123_value: String,",
        "pub foo_bar: String,",
        "pub fn with_async_",
        "Self_ => \"Self\"",
        "_123Value => \"123-value\"",
        "FooBar => \"foo.bar\"",
    ] {
        assert!(
            generated.contains(expected),
            "generated output must contain {expected:?}\n{generated}"
        );
    }

    for wire_name in [
        "type",
        "async",
        "await",
        "dyn",
        "crate",
        "self",
        "Self",
        "123-value",
        "foo.bar",
        "naïve-value",
    ] {
        assert!(
            generated.contains(&format!("#[serde(rename = \"{wire_name}\")]")),
            "wire name {wire_name:?} must be preserved\n{generated}"
        );
    }

    for keyword in [
        "as",
        "async",
        "await",
        "break",
        "const",
        "continue",
        "crate",
        "do",
        "dyn",
        "else",
        "enum",
        "extern",
        "false",
        "final",
        "fn",
        "for",
        "if",
        "impl",
        "in",
        "let",
        "loop",
        "macro",
        "macro_rules",
        "match",
        "mod",
        "move",
        "mut",
        "override",
        "priv",
        "pub",
        "ref",
        "return",
        "self",
        "static",
        "struct",
        "super",
        "trait",
        "true",
        "try",
        "type",
        "typeof",
        "union",
        "unsafe",
        "unsized",
        "use",
        "virtual",
        "where",
        "while",
        "yield",
        "abstract",
        "become",
        "box",
    ] {
        assert!(
            generated.contains(&format!("pub {keyword}_: String,")),
            "Rust 2021 keyword {keyword:?} must be suffixed\n{generated}"
        );
    }
    assert!(generated.contains("pub na_ve_value: String,"));

    compile_generated_fixture(&generated);
}

#[test]
fn normalized_names_collide_within_a_namespace() {
    let error = generator::generate_code(&[protocol_with_domain("Collision")])
        .expect_err("colliding identifiers must fail generation");

    assert_eq!(
        error,
        GeneratorError::IdentifierCollision {
            namespace: "Collision.types".to_string(),
            generated: "FooBar".to_string(),
            originals: vec!["foo-bar".to_string(), "foo_bar".to_string()],
        }
    );
}

#[test]
fn empty_underscore_and_punctuation_names_generate_legal_identifiers() {
    for domain_name in ["Degenerate", "_", "!!!"] {
        let generated = generator::generate_code(&[protocol_with_domain(domain_name)])
            .expect("degenerate identifier fixture must generate");

        assert!(
            generated.contains("pub mod __ {") || domain_name == "Degenerate",
            "degenerate domain name must normalize to a legal identifier:\n{generated}"
        );
        compile_generated_fixture(&generated);
    }
}

#[test]
fn degenerate_names_report_post_normalization_collisions() {
    let error = generator::generate_code(&[protocol_with_domain("DegenerateCollision")])
        .expect_err("degenerate colliding identifiers must fail generation");

    assert_eq!(
        error,
        GeneratorError::IdentifierCollision {
            namespace: "DegenerateCollision.types".to_string(),
            generated: "__".to_string(),
            originals: vec!["".to_string(), "_".to_string()],
        }
    );
}

#[test]
fn generated_items_cannot_shadow_fixed_rust_names_or_path_roots() {
    let generated = generator::generate_code(&[protocol_with_domains(&[
        "Shadowing",
        "serde",
        "serde_json",
        "std",
        "types",
        "responses",
        "methods",
        "events",
    ])])
    .expect("shadowing fixture must generate");

    compile_generated_fixture(&generated);

    for expected in [
        "pub mod serde_ {",
        "pub mod serde_json_ {",
        "pub mod std_ {",
        "pub mod types_ {",
        "pub mod responses_ {",
        "pub mod methods {",
        "pub mod events {",
        "pub type String_ = String;",
        "pub struct Method_ {",
        "impl Method for Method_ {",
        "pub struct Event_ {",
        "pub struct EventStreamResult {",
        "pub local: String_,",
        "pub external: serde_json_::types::Value,",
        "pub types_domain: types_::types::Value,",
        "pub methods_domain: methods::types::Value,",
        "pub responses_domain: responses_::types::Value,",
        "pub events_domain: events::types::Value,",
        "type Response = responses::MethodResponse;",
    ] {
        assert!(
            generated.contains(expected),
            "generated output must contain {expected:?}\n{generated}"
        );
    }
}

#[test]
fn protected_name_suffixes_still_report_protocol_collisions() {
    let error = generator::generate_code(&[protocol_with_domain("ShadowCollision")])
        .expect_err("reserved-name suffix collision must fail generation");

    assert_eq!(
        error,
        GeneratorError::IdentifierCollision {
            namespace: "ShadowCollision.types".to_string(),
            generated: "String_".to_string(),
            originals: vec!["String".to_string(), "String_".to_string()],
        }
    );
}

#[test]
fn protocol_string_literals_compile_and_round_trip_wire_values() {
    let generated = generator::generate_code(&[protocol_with_domain("EscapedLiterals")])
        .expect("escaped literal fixture must generate");

    run_generated_wire_fixture(&generated);
}

#[test]
fn generated_source_failure_does_not_retry_serde_candidates() {
    let deps_dir = std::env::current_exe()
        .expect("test executable path must be available")
        .parent()
        .expect("test executable must live in the dependency directory")
        .to_path_buf();
    let mut serde_rlibs = find_rlibs(&deps_dir, "libserde-");
    let unused_candidate = deps_dir.join("libserde-zzzz-unused-candidate.rlib");
    serde_rlibs.push(unused_candidate.clone());

    let failure = compile_source_with_serde_candidates(
        "compile_error!(\"generated source sentinel\");",
        &deps_dir,
        &serde_rlibs,
    )
    .expect_err("intentionally invalid generated source must fail");

    assert!(
        failure.contains("generated source sentinel"),
        "real generated-source diagnostics must be preserved:\n{failure}"
    );
    assert!(
        !failure.contains(&unused_candidate.display().to_string()),
        "real generated-source failure must not try another candidate:\n{failure}"
    );
}

fn compile_generated_fixture(generated: &str) {
    let deps_dir = std::env::current_exe()
        .expect("test executable path must be available")
        .parent()
        .expect("test executable must live in the dependency directory")
        .to_path_buf();
    let serde_rlibs = find_rlibs(&deps_dir, "libserde-");
    let source = format!(
        r#"
#![allow(async_fn_in_trait)]

pub trait Method: serde::Serialize {{
    type Response;
    const METHOD: &'static str;
}}

pub trait Sender {{
    async fn send_cmd<M: Method>(&self, method: M) -> Result<M::Response, CdpError>;
    async fn event_stream<T>(&self, method: &str) -> Result<EventStream<T>, CdpError>;
}}

pub struct CdpError;
pub struct EventStream<T>(std::marker::PhantomData<T>);

mod generated {{
{generated}
}}
"#
    );
    compile_source_with_serde_candidates(&source, &deps_dir, &serde_rlibs)
        .unwrap_or_else(|failure| panic!("{failure}"));
}

fn run_generated_wire_fixture(generated: &str) {
    let deps_dir = std::env::current_exe()
        .expect("test executable path must be available")
        .parent()
        .expect("test executable must live in the dependency directory")
        .to_path_buf();
    let serde_rlibs = find_rlibs(&deps_dir, "libserde-");
    let serde_json_rlibs = find_rlibs(&deps_dir, "libserde_json-");
    let source = format!(
        r#"
#![allow(async_fn_in_trait)]

pub trait Method: serde::Serialize {{
    type Response;
    const METHOD: &'static str;
}}

pub trait Sender {{
    async fn send_cmd<M: Method>(&self, method: M) -> Result<M::Response, CdpError>;
    async fn event_stream<T>(&self, method: &str) -> Result<EventStream<T>, CdpError>;
}}

#[derive(Debug)]
pub struct CdpError;
pub struct EventStream<T>(std::marker::PhantomData<T>);

struct RecordingSender(std::sync::Mutex<Vec<String>>);

impl Sender for RecordingSender {{
    async fn send_cmd<M: Method>(&self, _method: M) -> Result<M::Response, CdpError> {{
        panic!("wire fixture does not send commands")
    }}

    async fn event_stream<T>(&self, method: &str) -> Result<EventStream<T>, CdpError> {{
        self.0.lock().unwrap().push(method.to_string());
        Ok(EventStream(std::marker::PhantomData))
    }}
}}

struct NoopWake;
impl std::task::Wake for NoopWake {{
    fn wake(self: std::sync::Arc<Self>) {{}}
}}

fn block_on<F: std::future::Future>(future: F) -> F::Output {{
    let waker = std::task::Waker::from(std::sync::Arc::new(NoopWake));
    let mut context = std::task::Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {{
        if let std::task::Poll::Ready(output) = future.as_mut().poll(&mut context) {{
            return output;
        }}
        std::thread::yield_now();
    }}
}}

mod generated {{
{generated}
}}

fn main() {{
    use generated::escaped_literals::events::{{ControlEvent_, EscapedEventValue}};
    use generated::escaped_literals::methods::{{ControlCommand_, EscapedCommandValue}};
    use generated::escaped_literals::types::{{EscapedEnum, WireValues}};

    let field_wire_name = "wire\"\\value";
    let control_wire_value = "control\n\r\t\0\u{{1}}雪";
    let input = serde_json::json!({{
        field_wire_name: "payload",
        control_wire_value: control_wire_value,
    }});
    let decoded: WireValues = serde_json::from_value(input.clone()).unwrap();
    assert_eq!(decoded.wire_value, "payload");
    assert_eq!(decoded.control__.as_deref(), Some(control_wire_value));
    assert_eq!(serde_json::to_value(decoded).unwrap(), input);

    let enum_wire_value = "enum\"\\value";
    let decoded_enum: EscapedEnum =
        serde_json::from_value(serde_json::Value::String(enum_wire_value.to_string())).unwrap();
    assert_eq!(decoded_enum.as_ref(), enum_wire_value);
    assert_eq!(
        serde_json::to_value(decoded_enum).unwrap(),
        serde_json::Value::String(enum_wire_value.to_string())
    );

    let decoded_control_enum: EscapedEnum =
        serde_json::from_value(serde_json::Value::String(control_wire_value.to_string())).unwrap();
    assert_eq!(decoded_control_enum.as_ref(), control_wire_value);
    assert_eq!(
        serde_json::to_value(decoded_control_enum).unwrap(),
        serde_json::Value::String(control_wire_value.to_string())
    );

    assert_eq!(
        <EscapedCommandValue as Method>::METHOD,
        "EscapedLiterals.escapedCommand\"\\value"
    );
    assert_eq!(
        <ControlCommand_ as Method>::METHOD,
        "EscapedLiterals.controlCommand\n\r\t\0\u{{1}}雪"
    );

    let escaped_event_input = serde_json::json!({{ "event\"\\value": "payload" }});
    let escaped_event: EscapedEventValue = serde_json::from_value(escaped_event_input).unwrap();
    assert_eq!(escaped_event.event_value, "payload");
    let control_event_input = serde_json::json!({{ control_wire_value: control_wire_value }});
    let control_event: ControlEvent_ = serde_json::from_value(control_event_input).unwrap();
    assert_eq!(control_event.control__, control_wire_value);

    let sender = RecordingSender(std::sync::Mutex::new(Vec::new()));
    block_on(EscapedEventValue::subscribe(&sender)).unwrap();
    block_on(ControlEvent_::subscribe(&sender)).unwrap();
    assert_eq!(
        sender.0.into_inner().unwrap(),
        vec![
            "EscapedLiterals.escapedEvent\"\\value".to_string(),
            "EscapedLiterals.controlEvent\n\r\t\0\u{{1}}雪".to_string(),
        ]
    );
}}
"#
    );
    compile_and_run_with_serde_json(&source, &deps_dir, &serde_rlibs, &serde_json_rlibs)
        .unwrap_or_else(|failure| panic!("{failure}"));
}

fn compile_and_run_with_serde_json(
    source: &str,
    deps_dir: &Path,
    serde_rlibs: &[PathBuf],
    serde_json_rlibs: &[PathBuf],
) -> Result<(), String> {
    let compile_dir = tempfile::tempdir().expect("compile directory must be created");
    let (serde_rlib, serde_json_rlib) =
        select_serde_json_rlibs(deps_dir, serde_rlibs, serde_json_rlibs, compile_dir.path())?;
    let source_path = compile_dir.path().join("generated_wire.rs");
    fs::write(&source_path, source).expect("generated wire fixture must be written");
    let executable = compile_dir.path().join("generated_wire.exe");
    let output = compile_rust_binary(
        &source_path,
        "generated_wire",
        deps_dir,
        &serde_rlib,
        &serde_json_rlib,
        &executable,
    );
    if !output.status.success() {
        return Err(format!(
            "generated wire source failed to compile\nserde: {}\nserde_json: {}\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
            serde_rlib.display(),
            serde_json_rlib.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let output = Command::new(&executable)
        .output()
        .expect("generated wire fixture must run");
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "generated wire fixture failed at runtime\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

fn select_serde_json_rlibs(
    deps_dir: &Path,
    serde_rlibs: &[PathBuf],
    serde_json_rlibs: &[PathBuf],
    compile_dir: &Path,
) -> Result<(PathBuf, PathBuf), String> {
    let probe_source = compile_dir.join("serde_json_probe.rs");
    fs::write(
        &probe_source,
        "extern crate serde;\nextern crate serde_json;\nfn main() {}\n",
    )
    .expect("serde_json compatibility probe must be written");
    let mut failures = Vec::new();

    for (index, (serde_rlib, serde_json_rlib)) in serde_rlibs
        .iter()
        .flat_map(|serde_rlib| {
            serde_json_rlibs
                .iter()
                .map(move |serde_json_rlib| (serde_rlib, serde_json_rlib))
        })
        .enumerate()
    {
        let output = compile_rust_binary(
            &probe_source,
            "serde_json_probe",
            deps_dir,
            serde_rlib,
            serde_json_rlib,
            &compile_dir.join(format!("serde_json_probe_{index}.exe")),
        );
        if output.status.success() {
            return Ok((serde_rlib.clone(), serde_json_rlib.clone()));
        }
        failures.push(format!(
            "serde={} serde_json={} status={} stderr={}",
            serde_rlib.display(),
            serde_json_rlib.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    Err(format!(
        "serde/serde_json compatibility probe failed for every candidate:\n{}",
        failures.join("\n")
    ))
}

fn compile_rust_binary(
    source_path: &Path,
    crate_name: &str,
    deps_dir: &Path,
    serde_rlib: &Path,
    serde_json_rlib: &Path,
    output_path: &Path,
) -> Output {
    Command::new("rustc")
        .arg("--edition=2021")
        .arg("--crate-type=bin")
        .arg("--crate-name")
        .arg(crate_name)
        .arg(source_path)
        .arg("-L")
        .arg(format!("dependency={}", deps_dir.display()))
        .arg("--extern")
        .arg(format!("serde={}", serde_rlib.display()))
        .arg("--extern")
        .arg(format!("serde_json={}", serde_json_rlib.display()))
        .arg("-o")
        .arg(output_path)
        .output()
        .expect("rustc must run for serde_json fixture")
}

fn compile_source_with_serde_candidates(
    source: &str,
    deps_dir: &Path,
    serde_rlibs: &[PathBuf],
) -> Result<(), String> {
    let compile_dir = tempfile::tempdir().expect("compile directory must be created");
    let selected_rlib = select_serde_rlib(deps_dir, serde_rlibs, compile_dir.path())?;
    let source_path = compile_dir.path().join("generated.rs");
    fs::write(&source_path, source).expect("generated compile fixture must be written");

    let generated_dir = compile_dir.path().join("generated-output");
    fs::create_dir(&generated_dir).expect("generated output directory must be created");
    let output = compile_rust_source(
        &source_path,
        "identifier_fixture",
        deps_dir,
        &selected_rlib,
        &generated_dir.join("generated.rlib"),
        false,
    );

    if output.status.success() {
        return Ok(());
    }

    fs::remove_dir_all(&generated_dir).expect("failed generated output must be removed");
    Err(format_compile_failure(
        "generated source failed to compile",
        &selected_rlib,
        &output,
    ))
}

fn select_serde_rlib(
    deps_dir: &Path,
    serde_rlibs: &[PathBuf],
    compile_dir: &Path,
) -> Result<PathBuf, String> {
    let probe_source = compile_dir.join("serde_probe.rs");
    fs::write(&probe_source, "extern crate serde;\n")
        .expect("serde compatibility probe must be written");

    let mut candidates = serde_rlibs.to_vec();
    candidates.sort();
    let mut failures = Vec::new();

    for (index, candidate) in candidates.iter().enumerate() {
        let probe_dir = compile_dir.join(format!("probe-{index}"));
        fs::create_dir(&probe_dir).expect("probe output directory must be created");
        let output = compile_rust_source(
            &probe_source,
            "serde_probe",
            deps_dir,
            candidate,
            &probe_dir.join("serde_probe.rmeta"),
            true,
        );

        if output.status.success() {
            return Ok(candidate.clone());
        }

        fs::remove_dir_all(&probe_dir).expect("failed probe output must be removed");
        failures.push(format_compile_failure(
            "serde compatibility probe failed",
            candidate,
            &output,
        ));
    }

    Err(format!(
        "serde compatibility probe failed for every candidate:\n\n{}",
        failures.join("\n\n")
    ))
}

fn compile_rust_source(
    source_path: &Path,
    crate_name: &str,
    deps_dir: &Path,
    serde_rlib: &Path,
    output_path: &Path,
    metadata_only: bool,
) -> Output {
    let mut command = Command::new("rustc");
    command
        .arg("--edition=2021")
        .arg("--crate-type=lib")
        .arg("--crate-name")
        .arg(crate_name);
    if metadata_only {
        command.arg("--emit=metadata");
    }
    command
        .arg(source_path)
        .arg("-L")
        .arg(format!("dependency={}", deps_dir.display()))
        .arg("--extern")
        .arg(format!("serde={}", serde_rlib.display()))
        .arg("-o")
        .arg(output_path)
        .output()
        .expect("rustc must run for compile fixture")
}

fn format_compile_failure(context: &str, serde_rlib: &Path, output: &Output) -> String {
    format!(
        "{context}\ncandidate: {}\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
        serde_rlib.display(),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn find_rlibs(deps_dir: &Path, prefix: &str) -> Vec<std::path::PathBuf> {
    let mut rlibs = fs::read_dir(deps_dir)
        .expect("dependency directory must be readable")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().and_then(|extension| extension.to_str()) == Some("rlib")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(prefix))
        })
        .collect::<Vec<_>>();
    rlibs.sort();
    assert!(
        !rlibs.is_empty(),
        "serde rlib must exist beside the test executable"
    );
    rlibs
}

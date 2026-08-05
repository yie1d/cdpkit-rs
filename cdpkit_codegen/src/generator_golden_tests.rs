use crate::{generator, parser::Protocol};
use std::path::PathBuf;

fn generated_output() -> String {
    let protocol: Protocol =
        serde_json::from_str(include_str!("../tests/fixtures/mini_protocol.json")).unwrap();
    generator::generate_code(&[protocol]).expect("fixture must generate")
}

fn complete_golden_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/goldens/mini_protocol.rs")
}

fn complete_golden() -> String {
    let mut expected =
        normalize_newlines(&std::fs::read_to_string(complete_golden_path()).unwrap());
    expected.push('\n');
    expected
}

fn assert_complete_golden(output: &str) {
    let expected = complete_golden();
    let output = normalize_newlines(output);
    assert_eq!(
        output, expected,
        "generated output differed from the complete mini protocol golden"
    );
}

fn normalize_newlines(value: &str) -> String {
    value.replace("\r\n", "\n")
}

#[test]
fn generated_output_matches_complete_golden() {
    assert_complete_golden(&generated_output());
}

#[test]
fn complete_golden_rejects_duplicated_output() {
    let output = generated_output();
    let duplicated = format!("{output}{output}");

    assert_ne!(duplicated, complete_golden());
}

#[test]
fn generated_header_is_static_without_wall_clock_metadata() {
    let output = generated_output();
    let header = output.lines().take(3).collect::<Vec<_>>();

    assert_eq!(
        header,
        [
            "// Auto-generated from Chrome DevTools Protocol",
            "// Protocol revision: f8bae521a2574e3e414b4268d2b9be2b2a633ecf",
            "// DO NOT EDIT MANUALLY  OvO",
        ]
    );
}

#[test]
fn generated_output_identifies_the_pinned_protocol_revision() {
    let output = generated_output();
    assert!(output.contains(
        "pub const CDP_PROTOCOL_REVISION: &str = \"f8bae521a2574e3e414b4268d2b9be2b2a633ecf\";"
    ));
    assert!(output
        .lines()
        .any(|line| { line == "// Protocol revision: f8bae521a2574e3e414b4268d2b9be2b2a633ecf" }));
}

#[test]
#[ignore = "maintenance helper: run explicitly after intentional generator changes"]
fn update_complete_golden() {
    let output = generated_output();
    let file_contents = output
        .strip_suffix('\n')
        .expect("generated output must end with a newline");
    std::fs::write(complete_golden_path(), file_contents).unwrap();
}

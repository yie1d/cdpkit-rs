use crate::{error::GeneratorError, generator, parser::Protocol};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn fixture_value() -> Value {
    serde_json::from_str(include_str!("../tests/fixtures/semantic_protocol.json")).unwrap()
}

fn parse(value: Value) -> Protocol {
    serde_json::from_value(value).unwrap()
}

fn generate(protocols: Vec<Value>) -> Result<String, GeneratorError> {
    let protocols = protocols.into_iter().map(parse).collect::<Vec<_>>();
    generator::generate_code(&protocols)
}

fn alpha_domain(value: &mut Value) -> &mut Value {
    &mut value["domains"][0]
}

fn assert_protocol_parse_rejected(value: Value, case: &str) {
    let result = serde_json::from_value::<Protocol>(value);
    assert!(result.is_err(), "{case} unexpectedly parsed");
}

#[test]
fn parser_rejects_unknown_and_ambiguous_schema_shapes() {
    let base = json!({
        "version": { "major": "1", "minor": "3" },
        "domains": [{
            "domain": "Alpha",
            "types": [{
                "id": "Carrier",
                "type": "object",
                "properties": [{ "name": "value", "type": "string" }]
            }]
        }]
    });

    let mut unknown_protocol_field = base.clone();
    unknown_protocol_field["unexpected"] = json!(true);
    assert_protocol_parse_rejected(unknown_protocol_field, "unknown protocol field");

    let mut unknown_property_field = base.clone();
    unknown_property_field["domains"][0]["types"][0]["properties"][0]["unexpected"] = json!(true);
    assert_protocol_parse_rejected(unknown_property_field, "unknown property field");

    let mut type_and_ref = base.clone();
    type_and_ref["domains"][0]["types"][0]["properties"][0]["$ref"] = json!("Carrier");
    assert_protocol_parse_rejected(type_and_ref, "property with type and $ref");

    let mut nested_type_and_ref = base.clone();
    nested_type_and_ref["domains"][0]["types"][0]["properties"][0] = json!({
        "name": "values",
        "type": "array",
        "items": { "type": "string", "$ref": "Carrier" }
    });
    assert_protocol_parse_rejected(nested_type_and_ref, "array items with type and $ref");

    let mut decorated_ref = base;
    decorated_ref["domains"][0]["types"][0]["properties"][0] = json!({
        "name": "value",
        "$ref": "Carrier",
        "enum": ["invalid-on-ref"]
    });
    assert_protocol_parse_rejected(decorated_ref, "$ref with schema decoration");
}

#[test]
fn requires_exact_protocol_version_match() {
    let browser = fixture_value();
    let mut javascript = fixture_value();
    javascript["version"]["minor"] = json!("4");

    let error = generate(vec![browser, javascript]).unwrap_err();
    assert!(error.to_string().contains("version mismatch"), "{error}");
}

#[test]
fn compares_protocol_major_and_minor_as_independent_components() {
    let browser = json!({
        "version": { "major": "1.2", "minor": "3" },
        "domains": []
    });
    let javascript = json!({
        "version": { "major": "1", "minor": "2.3" },
        "domains": []
    });

    let error = generate(vec![browser, javascript]).unwrap_err();
    assert!(error.to_string().contains("version mismatch"), "{error}");
}

#[test]
fn accepts_only_supported_primitives_and_preserves_their_types() {
    let output = generate(vec![fixture_value()]).unwrap();
    for expected in [
        "pub text: String",
        "pub count: i64",
        "pub ratio: f64",
        "pub enabled: bool",
        "pub metadata: serde_json::Value",
        "pub anything: serde_json::Value",
        "pub labels: Vec<String>",
    ] {
        assert!(output.contains(expected), "missing `{expected}`");
    }

    let mut invalid = fixture_value();
    alpha_domain(&mut invalid)["types"][4]["properties"][0]["type"] = json!("uint64");
    let error = generate(vec![invalid]).unwrap_err();
    assert!(
        error.to_string().contains("unsupported primitive"),
        "{error}"
    );

    let mut missing_schema = fixture_value();
    alpha_domain(&mut missing_schema)["types"][0]
        .as_object_mut()
        .unwrap()
        .remove("type");
    let error = generate(vec![missing_schema]).unwrap_err();
    assert!(
        error.to_string().contains("invalid type definition"),
        "{error}"
    );
}

#[test]
fn generated_doc_comments_escape_rustdoc_syntax() {
    let protocol = json!({
        "version": { "major": "1", "minor": "3" },
        "domains": [{
            "domain": "Docs",
            "description": "Range [0,1], element <permission>, spec https://example.test/spec",
            "types": [{
                "id": "Value",
                "description": "See https://example.test/value",
                "type": "string"
            }]
        }]
    });

    let output = generate(vec![protocol]).unwrap();

    assert!(output.contains(r"Range \[0,1\], element \<permission\>"));
    assert!(output.contains("<https://example.test/spec>"));
    assert!(output.contains("<https://example.test/value>"));
}

#[test]
fn rejects_arrays_without_exactly_one_valid_items_schema() {
    let mut missing = fixture_value();
    alpha_domain(&mut missing)["types"][4]["properties"][6]
        .as_object_mut()
        .unwrap()
        .remove("items");
    let error = generate(vec![missing]).unwrap_err();
    assert!(error.to_string().contains("array items"), "{error}");

    let mut stray = fixture_value();
    alpha_domain(&mut stray)["types"][4]["properties"][0]["items"] = json!({ "type": "string" });
    let error = generate(vec![stray]).unwrap_err();
    assert!(error.to_string().contains("array items"), "{error}");
}

#[test]
fn validates_local_cross_domain_array_and_cyclic_references() {
    generate(vec![fixture_value()]).expect("resolved cycles and arrays must be accepted");

    let mut local = fixture_value();
    alpha_domain(&mut local)["types"][5]["properties"][0]["$ref"] = json!("Missing");
    let error = generate(vec![local]).unwrap_err();
    assert!(
        error.to_string().contains("unresolved reference"),
        "{error}"
    );

    let mut cross = fixture_value();
    alpha_domain(&mut cross)["types"][5]["properties"][1]["$ref"] = json!("Missing.Type");
    let error = generate(vec![cross]).unwrap_err();
    assert!(
        error.to_string().contains("unresolved reference"),
        "{error}"
    );
}

#[test]
fn named_array_alias_edges_propagate_output_direction_and_recursion() {
    let protocol = json!({
        "version": { "major": "1", "minor": "3" },
        "domains": [{
            "domain": "Alpha",
            "types": [
                { "id": "AliasMode", "type": "string", "enum": ["known"] },
                { "id": "AliasModes", "type": "array", "items": { "$ref": "AliasMode" } },
                {
                    "id": "AliasNode",
                    "type": "object",
                    "properties": [{ "name": "children", "$ref": "AliasNodes" }]
                },
                { "id": "AliasNodes", "type": "array", "items": { "$ref": "AliasNode" } }
            ],
            "commands": [{
                "name": "readAliases",
                "returns": [
                    { "name": "modes", "$ref": "AliasModes" },
                    { "name": "nodes", "$ref": "AliasNodes" }
                ]
            }]
        }]
    });

    let output = generate(vec![protocol]).unwrap();
    let alias_mode = enum_block(&output, "AliasMode");
    assert!(alias_mode.contains("UnknownValue(String)"), "{alias_mode}");
    assert!(
        output.contains("pub children: Box<AliasNodes>"),
        "named array alias cycle was not propagated:\n{output}"
    );

    let browser: Protocol =
        serde_json::from_str(include_str!("../protocol/browser_protocol.json")).unwrap();
    let javascript: Protocol =
        serde_json::from_str(include_str!("../protocol/js_protocol.json")).unwrap();
    let snapshot = generator::generate_code(&[browser, javascript]).unwrap();
    assert!(
        snapshot.contains("pub type ArrayOfStrings = Vec<StringIndex>"),
        "DOMSnapshot.ArrayOfStrings alias disappeared"
    );
}

#[test]
fn rejects_duplicate_declarations_and_generated_namespace_collisions() {
    let mut duplicate_domain = fixture_value();
    let duplicate = duplicate_domain["domains"][0].clone();
    duplicate_domain["domains"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    assert!(generate(vec![duplicate_domain])
        .unwrap_err()
        .to_string()
        .contains("duplicate domain"));

    let mut duplicate_type = fixture_value();
    let duplicate = alpha_domain(&mut duplicate_type)["types"][0].clone();
    alpha_domain(&mut duplicate_type)["types"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    assert!(generate(vec![duplicate_type])
        .unwrap_err()
        .to_string()
        .contains("duplicate declaration"));

    let mut domain_collision = fixture_value();
    domain_collision["domains"] = json!([
        { "domain": "Foo-Bar" },
        { "domain": "foo_bar" }
    ]);
    assert!(generate(vec![domain_collision]).is_err());

    let mut inline_collision = fixture_value();
    alpha_domain(&mut inline_collision)["commands"][0]["parameters"] = json!([
        { "name": "foo-bar", "type": "string", "enum": ["a"] },
        { "name": "foo_bar", "type": "string", "enum": ["b"] }
    ]);
    assert!(generate(vec![inline_collision]).is_err());
}

#[test]
fn generates_inline_enums_in_every_property_position() {
    let output = generate(vec![fixture_value()]).unwrap();
    for expected in [
        "pub enum PrimitiveCarrierSize",
        "pub enum ConfigureInlineAction",
        "pub enum ConfigureInlineResult",
        "pub enum ChangedInlineEvent",
        "pub inline_action: types::ConfigureInlineAction",
        "pub inline_result: types::ConfigureInlineResult",
        "pub inline_event: types::ChangedInlineEvent",
    ] {
        assert!(output.contains(expected), "missing `{expected}`");
    }
}

#[test]
fn generates_nested_inline_enums_in_every_schema_position() {
    let protocol = json!({
        "version": { "major": "1", "minor": "3" },
        "domains": [{
            "domain": "Alpha",
            "types": [
                {
                    "id": "NestedCarrier",
                    "type": "object",
                    "properties": [{
                        "name": "states",
                        "type": "array",
                        "items": { "type": "string", "enum": ["ready", "busy"] }
                    }]
                },
                {
                    "id": "NestedAlias",
                    "type": "array",
                    "items": { "type": "string", "enum": ["one", "two"] }
                }
            ],
            "commands": [{
                "name": "configure",
                "parameters": [{
                    "name": "inputStates",
                    "type": "array",
                    "items": { "type": "string", "enum": ["start", "stop"] }
                }],
                "returns": [
                    {
                        "name": "resultStates",
                        "type": "array",
                        "items": { "type": "string", "enum": ["done", "failed"] }
                    },
                    {
                        "name": "deepStates",
                        "type": "array",
                        "items": {
                            "type": "array",
                            "items": { "type": "string", "enum": ["deep"] }
                        }
                    },
                    { "name": "aliases", "$ref": "NestedAlias" }
                ]
            }],
            "events": [{
                "name": "changed",
                "parameters": [
                    { "name": "carrier", "$ref": "NestedCarrier" },
                    {
                        "name": "eventStates",
                        "type": "array",
                        "items": { "type": "string", "enum": ["added", "removed"] }
                    }
                ]
            }]
        }]
    });

    let output = generate(vec![protocol]).unwrap();
    for expected in [
        "pub enum NestedCarrierStatesItem",
        "pub enum NestedAliasItem",
        "pub enum ConfigureInputStatesItem",
        "pub enum ConfigureResultStatesItem",
        "pub enum ConfigureDeepStatesItemItem",
        "pub enum ChangedEventStatesItem",
        "pub states: Vec<NestedCarrierStatesItem>",
        "pub type NestedAlias = Vec<NestedAliasItem>",
        "pub input_states: Vec<types::ConfigureInputStatesItem>",
        "pub result_states: Vec<types::ConfigureResultStatesItem>",
        "pub deep_states: Vec<Vec<types::ConfigureDeepStatesItemItem>>",
        "pub event_states: Vec<types::ChangedEventStatesItem>",
    ] {
        assert!(output.contains(expected), "missing `{expected}`:\n{output}");
    }

    let input = enum_block(&output, "ConfigureInputStatesItem");
    assert!(!input.contains("UnknownValue"), "{input}");
    for name in [
        "NestedCarrierStatesItem",
        "NestedAliasItem",
        "ConfigureResultStatesItem",
        "ConfigureDeepStatesItemItem",
        "ChangedEventStatesItem",
    ] {
        let block = enum_block(&output, name);
        assert!(block.contains("UnknownValue(String)"), "{name}: {block}");
    }
}

#[test]
fn generator_has_no_silent_alias_type_fallbacks() {
    let source = include_str!("../src/generator.rs");
    for fallback in [
        "\"Vec<serde_json::Value>\".to_string()",
        "_ => \"String\".to_string()",
        "} else {\n            \"String\".to_string()\n        };",
    ] {
        assert!(!source.contains(fallback), "found fallback `{fallback}`");
    }
}

#[test]
fn fixed_point_direction_makes_only_received_enums_open() {
    let output = generate(vec![fixture_value()]).unwrap();
    let input = enum_block(&output, "InputMode");
    assert!(!input.contains("UnknownValue"), "{input}");

    for name in [
        "SharedMode",
        "LocalOutputMode",
        "ArrayOutputMode",
        "CrossOutputMode",
        "PrimitiveCarrierSize",
        "ConfigureInlineResult",
        "ChangedInlineEvent",
    ] {
        let block = enum_block(&output, name);
        assert!(block.contains("#[non_exhaustive]"), "{name}: {block}");
        assert!(block.contains("UnknownValue(String)"), "{name}: {block}");
    }

    let input_inline = enum_block(&output, "ConfigureInlineAction");
    assert!(!input_inline.contains("UnknownValue"), "{input_inline}");
}

#[test]
fn checked_in_protocol_snapshots_pass_semantic_generation() {
    let browser: Protocol =
        serde_json::from_str(include_str!("../protocol/browser_protocol.json")).unwrap();
    let javascript: Protocol =
        serde_json::from_str(include_str!("../protocol/js_protocol.json")).unwrap();

    let output = generator::generate_code(&[browser, javascript]).unwrap();
    assert!(output.starts_with("// Auto-generated from Chrome DevTools Protocol"));
}

#[test]
fn preserves_domain_and_command_metadata_in_generated_docs() {
    let protocol = json!({
        "version": { "major": "1", "minor": "3" },
        "domains": [{
            "domain": "Alpha",
            "description": "Alpha domain.",
            "experimental": true,
            "deprecated": true,
            "dependencies": ["Runtime", "Target"],
            "commands": [{
                "name": "redirected",
                "redirect": "Beta"
            }]
        }]
    });

    let output = generate(vec![protocol]).unwrap();
    assert!(output.contains("/// Alpha domain."), "{output}");
    assert!(output.contains("/// **EXPERIMENTAL**"), "{output}");
    assert!(output.contains("/// **DEPRECATED**"), "{output}");
    assert!(
        output.contains("/// Dependencies: `Runtime`, `Target`."),
        "{output}"
    );
    assert!(
        output.contains("/// Redirected by CDP to the `Beta` domain."),
        "{output}"
    );
}

#[test]
fn unknown_value_is_reserved_and_round_trips_losslessly() {
    let output = generate(vec![fixture_value()]).unwrap();
    let shared = enum_block(&output, "SharedMode");
    assert!(shared.contains("UnknownValueKnown"), "{shared}");
    assert!(shared.contains("UnknownValue(String)"), "{shared}");

    compile_and_run_roundtrip(&output);
}

#[test]
fn only_upstream_optional_controls_response_optionality() {
    let output = generate(vec![fixture_value()]).unwrap();
    assert!(output.contains("pub required_experimental: String"));
    assert!(output.contains("pub optional_value: Option<String>"));
    assert!(!output.contains("pub required_experimental: Option<String>"));
}

#[test]
fn generates_exactly_one_buffer_aware_subscribe_per_event() {
    let output = generate(vec![fixture_value()]).unwrap();
    assert_eq!(output.matches("pub fn subscribe(").count(), 1);
    assert!(output.contains(
        "pub fn subscribe(\n                target: &(impl crate::Sender + Sync),\n                buffer: crate::EventBuffer,\n            ) -> crate::EventStream<Self>"
    ));
    for removed in [
        "subscribe_with_policy",
        "subscribe_result",
        "subscribe_result_with_policy",
        "EventStreamPolicy",
        "EventOverflowStrategy",
    ] {
        assert!(!output.contains(removed), "found removed `{removed}`");
    }
}

fn enum_block<'a>(output: &'a str, name: &str) -> &'a str {
    let declaration = format!("pub enum {name}");
    let declaration_start = output
        .find(&declaration)
        .unwrap_or_else(|| panic!("missing {name}"));
    let start = output[..declaration_start]
        .rfind("        #[derive")
        .unwrap_or(declaration_start);
    let tail = &output[start..];
    let end = tail.find("\n        }\n").expect("enum must close") + "\n        }\n".len();
    &tail[..end]
}

fn compile_and_run_roundtrip(generated: &str) {
    let generated = generated.replace("#![allow(dead_code, unused_imports, clippy::all)]\n\n", "");
    let source = format!(
        r#"
#![allow(dead_code, unused_imports, async_fn_in_trait)]
pub struct CdpError;
pub struct EventBuffer;
pub struct EventStream<T>(std::marker::PhantomData<T>);
pub trait Method: Sized {{
    type Response;
    const METHOD: &'static str;
    fn validate(&self) -> Result<(), CdpError> {{ Ok(()) }}
}}
pub trait Sender {{
    async fn send_cmd<M: Method>(&self, method: M) -> Result<M::Response, CdpError>;
    fn event_stream<T>(&self, name: &str, buffer: EventBuffer) -> EventStream<T>;
}}
mod generated {{
{generated}
}}
fn main() {{
    let value: generated::alpha::types::SharedMode =
        serde_json::from_str("\"future-value\"").unwrap();
    assert_eq!(value.as_ref(), "future-value");
    assert_eq!(serde_json::to_string(&value).unwrap(), "\"future-value\"");
}}
"#
    );

    let directory = tempfile::tempdir().unwrap();
    let source_path = directory.path().join("roundtrip.rs");
    fs::write(&source_path, source).unwrap();
    let deps = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let serde = find_rlibs(&deps, "libserde-");
    let serde_json = find_rlibs(&deps, "libserde_json-");
    let executable = directory.path().join(if cfg!(windows) {
        "roundtrip.exe"
    } else {
        "roundtrip"
    });

    let mut failures = Vec::new();
    for serde_rlib in &serde {
        for serde_json_rlib in &serde_json {
            let output = Command::new("rustc")
                .arg("--edition=2021")
                .arg(&source_path)
                .arg("-L")
                .arg(format!("dependency={}", deps.display()))
                .arg("--extern")
                .arg(format!("serde={}", serde_rlib.display()))
                .arg("--extern")
                .arg(format!("serde_json={}", serde_json_rlib.display()))
                .arg("-o")
                .arg(&executable)
                .output()
                .unwrap();
            if output.status.success() {
                let run = Command::new(&executable).output().unwrap();
                assert!(
                    run.status.success(),
                    "roundtrip executable failed:\n{}",
                    String::from_utf8_lossy(&run.stderr)
                );
                return;
            }
            failures.push(String::from_utf8_lossy(&output.stderr).into_owned());
        }
    }
    panic!(
        "generated roundtrip source did not compile:\n{}",
        failures.join("\n---\n")
    );
}

fn find_rlibs(directory: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut paths = fs::read_dir(directory)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().and_then(|value| value.to_str()) == Some("rlib")
                && path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .is_some_and(|value| value.starts_with(prefix))
        })
        .collect::<Vec<_>>();
    paths.sort();
    assert!(
        !paths.is_empty(),
        "missing {prefix} rlib in {}",
        directory.display()
    );
    paths
}

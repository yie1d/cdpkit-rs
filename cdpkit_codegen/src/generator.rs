use crate::{
    error::GeneratorError,
    ident::{Identifier, IdentifierNamespace},
    parser::{Command, Domain, Event, Property, Protocol, TypeDef, TypeRef},
    semantic::{self, SemanticModel},
    snapshot::PROTOCOL_REVISION,
};
use std::collections::HashMap;

type GeneratedNameMaps = (HashMap<String, String>, HashMap<String, String>);

const GENERATED_ITEM_NAMES: &[&str] = &[
    "AsRef",
    "Box",
    "CdpError",
    "Clone",
    "Debug",
    "Default",
    "Deserialize",
    "Display",
    "Eq",
    "Err",
    "Error",
    "Event",
    "EventStream",
    "EventBuffer",
    "FromStr",
    "Hash",
    "Into",
    "Method",
    "None",
    "Ok",
    "Option",
    "PartialEq",
    "Result",
    "Sender",
    "Serialize",
    "Some",
    "String",
    "Sync",
    "Vec",
];
const GENERATED_PATH_ROOTS: &[&str] = &["responses", "serde", "serde_json", "std", "types"];

pub(crate) fn generate_code(protocols: &[Protocol]) -> Result<String, GeneratorError> {
    let semantic = SemanticModel::analyze(protocols)?;
    let mut output = String::new();

    output.push_str("// Auto-generated from Chrome DevTools Protocol\n");
    output.push_str(&format!("// Protocol revision: {PROTOCOL_REVISION}\n"));
    output.push_str("// DO NOT EDIT MANUALLY  OvO\n\n");
    output.push_str("#![allow(dead_code, unused_imports, clippy::all)]\n\n");
    output.push_str("use serde::{Deserialize, Serialize};\n");
    output.push_str("use crate::Method;\n\n");

    if let Some(protocol) = protocols.first() {
        output.push_str("/// CDP Protocol version (major.minor)\n");
        let version = format!("{}.{}", protocol.version.major, protocol.version.minor);
        output.push_str(&format!(
            "pub const CDP_VERSION: &str = {};\n\n",
            rust_string_literal(&version)
        ));
        output.push_str("/// Immutable upstream devtools-protocol commit used for generation.\n");
        output.push_str(&format!(
            "pub const CDP_PROTOCOL_REVISION: &str = {};\n\n",
            rust_string_literal(PROTOCOL_REVISION)
        ));
    }

    let mut all_domains: Vec<Domain> = Vec::new();
    for protocol in protocols {
        all_domains.extend(protocol.domains.clone());
    }

    let domain_map = build_domain_map(&all_domains)?;
    let (type_map, inline_map) = build_type_maps(&all_domains)?;

    for domain in &all_domains {
        let module_name = Identifier {
            spelling: domain_map
                .get(&domain.domain)
                .expect("every domain must have a reserved name")
                .clone(),
            serde_rename: false,
        };
        output.push_str(&generate_domain(
            domain,
            &module_name,
            &domain_map,
            &type_map,
            &inline_map,
            &semantic,
        )?);
        output.push('\n');
    }

    Ok(output)
}

fn build_domain_map(domains: &[Domain]) -> Result<HashMap<String, String>, GeneratorError> {
    let mut namespace = IdentifierNamespace::with_reserved("domains", GENERATED_PATH_ROOTS);
    domains
        .iter()
        .map(|domain| {
            namespace
                .reserve(&domain.domain, Identifier::domain(&domain.domain))
                .map(|identifier| (domain.domain.clone(), identifier.spelling))
        })
        .collect()
}

fn build_type_maps(domains: &[Domain]) -> Result<GeneratedNameMaps, GeneratorError> {
    let mut type_map = HashMap::new();
    let mut inline_map = HashMap::new();
    for domain in domains {
        let mut namespace = item_namespace(format!("{}.types", domain.domain));
        for type_def in &domain.types {
            let key = format!("{}.{}", domain.domain, type_def.id);
            let identifier = namespace.reserve(&type_def.id, Identifier::type_id(&type_def.id))?;
            type_map.insert(key, identifier.spelling);
        }
        for type_def in &domain.types {
            if let Some(items) = &type_def.items {
                reserve_inline_type_ref(
                    items,
                    &semantic::inline_items_key(&semantic::type_key(&domain.domain, &type_def.id)),
                    &format!("{} item", type_def.id),
                    &mut namespace,
                    &mut inline_map,
                )?;
            }
            reserve_inline_enums(
                &domain.domain,
                &type_def.id,
                &type_def.properties,
                &mut namespace,
                &mut inline_map,
            )?;
        }
        for command in &domain.commands {
            reserve_inline_enums(
                &domain.domain,
                &command.name,
                &command.parameters,
                &mut namespace,
                &mut inline_map,
            )?;
            reserve_inline_enums(
                &domain.domain,
                &command.name,
                &command.returns,
                &mut namespace,
                &mut inline_map,
            )?;
        }
        for event in &domain.events {
            reserve_inline_enums(
                &domain.domain,
                &event.name,
                &event.parameters,
                &mut namespace,
                &mut inline_map,
            )?;
        }
    }
    Ok((type_map, inline_map))
}

fn reserve_inline_enums(
    domain: &str,
    owner: &str,
    properties: &[Property],
    namespace: &mut IdentifierNamespace,
    inline_map: &mut HashMap<String, String>,
) -> Result<(), GeneratorError> {
    for property in properties {
        let original = format!("{owner} {}", property.name);
        reserve_inline_type_ref(
            &property.type_ref,
            &semantic::inline_key(domain, owner, &property.name),
            &original,
            namespace,
            inline_map,
        )?;
    }
    Ok(())
}

fn reserve_inline_type_ref(
    type_ref: &TypeRef,
    key: &str,
    original: &str,
    namespace: &mut IdentifierNamespace,
    inline_map: &mut HashMap<String, String>,
) -> Result<(), GeneratorError> {
    if semantic::inline_enum(type_ref).is_some() {
        let identifier = namespace.reserve(original, Identifier::pascal(original))?;
        inline_map.insert(key.to_string(), identifier.spelling);
    }
    if let TypeRef::Simple {
        items: Some(items), ..
    } = type_ref
    {
        reserve_inline_type_ref(
            items,
            &semantic::inline_items_key(key),
            &format!("{original} item"),
            namespace,
            inline_map,
        )?;
    }
    Ok(())
}

fn generate_domain(
    domain: &Domain,
    module_name: &Identifier,
    domain_map: &HashMap<String, String>,
    type_map: &HashMap<String, String>,
    inline_map: &HashMap<String, String>,
    semantic: &SemanticModel,
) -> Result<String, GeneratorError> {
    let mut output = String::new();
    let inline_prefix = format!("{}.", domain.domain);
    let has_types =
        !domain.types.is_empty() || inline_map.keys().any(|key| key.starts_with(&inline_prefix));
    let has_responses = domain.commands.iter().any(|c| !c.returns.is_empty());
    let mut response_namespace = item_namespace(format!("{}.responses", domain.domain));
    let response_names = domain
        .commands
        .iter()
        .filter(|command| !command.returns.is_empty())
        .map(|command| {
            response_namespace
                .reserve(
                    &command.name,
                    Identifier::pascal(&format!("{} response", command.name)),
                )
                .map(|identifier| (command.name.clone(), identifier))
        })
        .collect::<Result<HashMap<_, _>, _>>()?;

    if let Some(description) = &domain.description {
        output.push_str(&format!("/// {}\n", escape_doc(description)));
    }
    if domain.experimental {
        output.push_str(
            "/// **EXPERIMENTAL**: This domain is experimental and may change or be removed.\n",
        );
    }
    if domain.deprecated {
        output.push_str("/// **DEPRECATED**\n");
        output.push_str("#[deprecated]\n");
    }
    if !domain.dependencies.is_empty() {
        let dependencies = domain
            .dependencies
            .iter()
            .map(|dependency| format!("`{dependency}`"))
            .collect::<Vec<_>>()
            .join(", ");
        output.push_str(&format!("/// Dependencies: {dependencies}.\n"));
    }
    output.push_str(&format!("pub mod {} {{\n", module_name.spelling));
    output.push_str("    use super::*;\n\n");

    // types submodule
    if has_types {
        output.push_str("    /// CDP type definitions for this domain.\n");
        output.push_str("    pub mod types {\n");
        output.push_str("        use super::super::*;\n\n");
        output.push_str(&generate_inline_enums(domain, inline_map, semantic)?);
        for type_def in &domain.types {
            let type_name = Identifier {
                spelling: type_map
                    .get(&format!("{}.{}", domain.domain, type_def.id))
                    .expect("every type must have a reserved name")
                    .clone(),
                serde_rename: false,
            };
            output.push_str(&generate_type(
                type_def,
                &type_name,
                &domain.domain,
                domain_map,
                type_map,
                inline_map,
                semantic,
            )?);
            output.push('\n');
        }
        output.push_str("    }\n\n");
    }

    // responses submodule
    if has_responses {
        output.push_str("    /// Response types returned by methods in this domain.\n");
        output.push_str("    pub mod responses {\n");
        output.push_str("        use super::super::*;\n");
        if has_types {
            output.push_str("        use super::types;\n");
        }
        output.push('\n');
        for command in &domain.commands {
            if !command.returns.is_empty() {
                let response_name = response_names
                    .get(&command.name)
                    .expect("every response must have a reserved name");
                output.push_str(&generate_response(
                    command,
                    response_name,
                    &domain.domain,
                    domain_map,
                    type_map,
                    inline_map,
                )?);
                output.push('\n');
            }
        }
        output.push_str("    }\n\n");
    }

    // methods submodule (commands)
    if !domain.commands.is_empty() {
        output.push_str("    /// CDP methods (commands) for this domain.\n");
        output.push_str("    pub mod methods {\n");
        output.push_str("        use super::super::*;\n");
        if has_types {
            output.push_str("        use super::types;\n");
        }
        if has_responses {
            output.push_str("        use super::responses;\n");
        }
        output.push('\n');
        let mut namespace = item_namespace(format!("{}.methods", domain.domain));
        for command in &domain.commands {
            let command_name =
                namespace.reserve(&command.name, Identifier::pascal(&command.name))?;
            output.push_str(&generate_command(
                command,
                &command_name,
                response_names.get(&command.name),
                &domain.domain,
                domain_map,
                type_map,
                inline_map,
            )?);
            output.push('\n');
        }
        output.push_str("    }\n\n");
    }

    // events submodule
    if !domain.events.is_empty() {
        output.push_str("    /// CDP events for this domain.\n");
        output.push_str("    pub mod events {\n");
        output.push_str("        use super::super::*;\n");
        if has_types {
            output.push_str("        use super::types;\n");
        }
        output.push('\n');
        let mut namespace = item_namespace(format!("{}.events", domain.domain));
        for event in &domain.events {
            let event_name = namespace.reserve(&event.name, Identifier::pascal(&event.name))?;
            output.push_str(&generate_event(
                event,
                &event_name,
                &domain.domain,
                domain_map,
                type_map,
                inline_map,
            )?);
            output.push('\n');
        }
        output.push_str("    }\n\n");
    }

    output.push_str("}\n");
    Ok(output)
}

fn generate_type(
    type_def: &TypeDef,
    type_name: &Identifier,
    domain: &str,
    domain_map: &HashMap<String, String>,
    type_map: &HashMap<String, String>,
    inline_map: &HashMap<String, String>,
    semantic: &SemanticModel,
) -> Result<String, GeneratorError> {
    let mut output = String::new();

    if let Some(desc) = &type_def.description {
        output.push_str(&format!("        /// {}\n", escape_doc(desc)));
    }
    if type_def.experimental {
        output.push_str("        /// **EXPERIMENTAL**: This feature is experimental and may change or be removed.\n");
    }
    if type_def.deprecated {
        output.push_str("        #[deprecated]\n");
    }

    if !type_def.enum_.is_empty() {
        let is_open = semantic.enum_is_open(&semantic::type_key(domain, &type_def.id));
        let mut namespace =
            IdentifierNamespace::new(format!("{}.types.{} variants", domain, type_def.id));
        let variants = type_def
            .enum_
            .iter()
            .map(|variant| {
                namespace
                    .reserve(variant, known_variant_identifier(variant))
                    .map(|identifier| (variant, identifier))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if is_open {
            output.push_str("        #[derive(Debug, Clone, PartialEq, Eq, Hash)]\n");
            output.push_str("        #[non_exhaustive]\n");
        } else {
            output.push_str(
                "        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]\n",
            );
        }
        output.push_str(&format!("        pub enum {} {{\n", type_name));
        for (variant, variant_name) in &variants {
            if !is_open {
                output.push_str(&format!(
                    "            #[serde(rename = {})]\n",
                    rust_string_literal(variant)
                ));
            }
            output.push_str(&format!("            {},\n", variant_name));
        }
        if is_open {
            output.push_str("            UnknownValue(String),\n");
        }
        output.push_str("        }\n");

        output.push_str(&format!("        impl AsRef<str> for {} {{\n", type_name));
        output.push_str("            fn as_ref(&self) -> &str {\n");
        output.push_str("                match self {\n");
        for (variant, variant_name) in &variants {
            output.push_str(&format!(
                "                    Self::{} => {},\n",
                variant_name,
                rust_string_literal(variant)
            ));
        }
        if is_open {
            output.push_str("                    Self::UnknownValue(value) => value.as_str(),\n");
        }
        output.push_str("                }\n");
        output.push_str("            }\n");
        output.push_str("        }\n");

        output.push_str(&format!(
            "        impl std::str::FromStr for {} {{\n",
            type_name
        ));
        if is_open {
            output.push_str("            type Err = std::convert::Infallible;\n");
        } else {
            output.push_str("            type Err = String;\n");
        }
        output.push_str("            fn from_str(s: &str) -> Result<Self, Self::Err> {\n");
        output.push_str("                match s {\n");
        for (variant, variant_name) in &variants {
            output.push_str(&format!(
                "                    {} => Ok(Self::{}),\n",
                rust_string_literal(variant),
                variant_name
            ));
        }
        if is_open {
            output.push_str("                    _ => Ok(Self::UnknownValue(s.to_string())),\n");
        } else {
            output.push_str("                    _ => Err(s.to_string()),\n");
        }
        output.push_str("                }\n");
        output.push_str("            }\n");
        output.push_str("        }\n");

        if is_open {
            output.push_str(&generate_open_enum_serde(type_name));
        }

        // Display impl delegates to AsRef<str>
        output.push_str(&format!(
            "        impl std::fmt::Display for {} {{\n",
            type_name
        ));
        output.push_str(
            "            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {\n",
        );
        output.push_str("                f.write_str(self.as_ref())\n");
        output.push_str("            }\n");
        output.push_str("        }\n");
    } else if !type_def.properties.is_empty() {
        let mut namespace =
            IdentifierNamespace::new(format!("{}.types.{} fields", domain, type_def.id));
        let fields = type_def
            .properties
            .iter()
            .map(|property| {
                namespace
                    .reserve(&property.name, Identifier::snake(&property.name))
                    .map(|identifier| (property, identifier))
            })
            .collect::<Result<Vec<_>, _>>()?;
        output.push_str("        #[derive(Debug, Clone, Serialize, Deserialize)]\n");
        output.push_str("        #[serde(rename_all = \"camelCase\")]\n");
        output.push_str(&format!("        pub struct {} {{\n", type_name));
        for (prop, field_name) in fields {
            if let Some(desc) = &prop.description {
                output.push_str(&format!("            /// {}\n", escape_doc(desc)));
            }
            if prop.experimental {
                output.push_str("            /// **EXPERIMENTAL**\n");
            }
            if prop.deprecated {
                output.push_str("            #[deprecated]\n");
            }
            if prop.optional {
                output
                    .push_str("            #[serde(skip_serializing_if = \"Option::is_none\")]\n");
            }
            if field_name.serde_rename {
                output.push_str(&format!(
                    "            #[serde(rename = {})]\n",
                    rust_string_literal(&prop.name)
                ));
            }
            let rust_type = property_rust_type(
                prop,
                domain,
                &type_def.id,
                domain_map,
                type_map,
                inline_map,
                true,
            )?;
            let source = semantic::type_key(domain, &type_def.id);
            let recursive = match &prop.type_ref {
                TypeRef::Ref { ref_ } => semantic
                    .reference_requires_box(&source, &semantic::resolve_reference(domain, ref_)),
                TypeRef::Simple { .. } => false,
            };
            let rust_type = if recursive || rust_type == type_name.spelling {
                format!("Box<{}>", rust_type)
            } else {
                rust_type
            };
            let field_type = if prop.optional {
                format!("Option<{}>", rust_type)
            } else {
                rust_type
            };
            output.push_str(&format!(
                "            pub {}: {},\n",
                field_name, field_type
            ));
        }
        output.push_str("        }\n");
    } else {
        let context = semantic::type_key(domain, &type_def.id);
        let base_type =
            type_def
                .type_
                .as_deref()
                .ok_or_else(|| GeneratorError::InvalidTypeDefinition {
                    context: context.clone(),
                    reason: "missing type schema".to_string(),
                })?;
        let rust_type =
            match base_type {
                "string" => "String".to_string(),
                "integer" => "i64".to_string(),
                "number" => "f64".to_string(),
                "boolean" => "bool".to_string(),
                "object" | "any" => "serde_json::Value".to_string(),
                "array" => {
                    let items = type_def.items.as_deref().ok_or_else(|| {
                        GeneratorError::InvalidArrayItems {
                            context: context.clone(),
                        }
                    })?;
                    let item_type = type_ref_rust_type(
                        items,
                        domain,
                        domain_map,
                        type_map,
                        inline_map,
                        &semantic::inline_items_key(&context),
                        true,
                    )?;
                    format!("Vec<{item_type}>")
                }
                primitive => {
                    return Err(GeneratorError::UnsupportedPrimitive {
                        primitive: primitive.to_string(),
                        context,
                    });
                }
            };
        output.push_str(&format!(
            "        pub type {} = {};\n",
            type_name, rust_type
        ));
    }

    Ok(output)
}

fn generate_inline_enums(
    domain: &Domain,
    inline_map: &HashMap<String, String>,
    semantic: &SemanticModel,
) -> Result<String, GeneratorError> {
    let mut output = String::new();
    for type_def in &domain.types {
        if let Some(items) = &type_def.items {
            output.push_str(&generate_inline_type_ref(
                items,
                &semantic::inline_items_key(&semantic::type_key(&domain.domain, &type_def.id)),
                inline_map,
                semantic,
            )?);
        }
        output.push_str(&generate_inline_group(
            &domain.domain,
            &type_def.id,
            &type_def.properties,
            inline_map,
            semantic,
        )?);
    }
    for command in &domain.commands {
        output.push_str(&generate_inline_group(
            &domain.domain,
            &command.name,
            &command.parameters,
            inline_map,
            semantic,
        )?);
        output.push_str(&generate_inline_group(
            &domain.domain,
            &command.name,
            &command.returns,
            inline_map,
            semantic,
        )?);
    }
    for event in &domain.events {
        output.push_str(&generate_inline_group(
            &domain.domain,
            &event.name,
            &event.parameters,
            inline_map,
            semantic,
        )?);
    }
    Ok(output)
}

fn generate_inline_group(
    domain: &str,
    owner: &str,
    properties: &[Property],
    inline_map: &HashMap<String, String>,
    semantic: &SemanticModel,
) -> Result<String, GeneratorError> {
    let mut output = String::new();
    for property in properties {
        output.push_str(&generate_inline_type_ref(
            &property.type_ref,
            &semantic::inline_key(domain, owner, &property.name),
            inline_map,
            semantic,
        )?);
    }
    Ok(output)
}

fn generate_inline_type_ref(
    type_ref: &TypeRef,
    key: &str,
    inline_map: &HashMap<String, String>,
    semantic: &SemanticModel,
) -> Result<String, GeneratorError> {
    let mut output = String::new();
    if let Some(variants) = semantic::inline_enum(type_ref) {
        let type_name = Identifier {
            spelling: inline_map
                .get(key)
                .ok_or_else(|| GeneratorError::InvalidTypeDefinition {
                    context: key.to_string(),
                    reason: "missing generated inline enum name".to_string(),
                })?
                .clone(),
            serde_rename: false,
        };
        output.push_str(&generate_enum_definition(
            &type_name,
            variants,
            semantic.enum_is_open(key),
            &format!("{key} variants"),
        )?);
        output.push('\n');
    }
    if let TypeRef::Simple {
        items: Some(items), ..
    } = type_ref
    {
        output.push_str(&generate_inline_type_ref(
            items,
            &semantic::inline_items_key(key),
            inline_map,
            semantic,
        )?);
    }
    Ok(output)
}

fn generate_enum_definition(
    type_name: &Identifier,
    values: &[String],
    is_open: bool,
    namespace_name: &str,
) -> Result<String, GeneratorError> {
    let mut namespace = IdentifierNamespace::new(namespace_name);
    let variants = values
        .iter()
        .map(|value| {
            namespace
                .reserve(value, known_variant_identifier(value))
                .map(|identifier| (value, identifier))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut output = String::new();
    if is_open {
        output.push_str("        #[derive(Debug, Clone, PartialEq, Eq, Hash)]\n");
        output.push_str("        #[non_exhaustive]\n");
    } else {
        output.push_str(
            "        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]\n",
        );
    }
    output.push_str(&format!("        pub enum {type_name} {{\n"));
    for (value, variant) in &variants {
        if is_open {
            output.push_str(&format!("            {variant},\n"));
        } else {
            output.push_str(&format!(
                "            #[serde(rename = {})]\n            {variant},\n",
                rust_string_literal(value)
            ));
        }
    }
    if is_open {
        output.push_str("            UnknownValue(String),\n");
    }
    output.push_str("        }\n");
    output.push_str(&generate_enum_impls(type_name, &variants, is_open));
    Ok(output)
}

fn generate_response(
    command: &Command,
    struct_name: &Identifier,
    domain: &str,
    domain_map: &HashMap<String, String>,
    type_map: &HashMap<String, String>,
    inline_map: &HashMap<String, String>,
) -> Result<String, GeneratorError> {
    let mut output = String::new();
    let mut namespace =
        IdentifierNamespace::new(format!("{}.responses.{} fields", domain, command.name));
    let fields = command
        .returns
        .iter()
        .map(|property| {
            namespace
                .reserve(&property.name, Identifier::snake(&property.name))
                .map(|identifier| (property, identifier))
        })
        .collect::<Result<Vec<_>, _>>()?;

    output.push_str("        #[derive(Debug, Clone, Deserialize)]\n");
    output.push_str("        #[serde(rename_all = \"camelCase\")]\n");
    output.push_str(&format!("        pub struct {} {{\n", struct_name));
    for (ret, field_name) in fields {
        if let Some(desc) = &ret.description {
            output.push_str(&format!("            /// {}\n", escape_doc(desc)));
        }
        if ret.experimental {
            output.push_str("            /// **EXPERIMENTAL**\n");
        }
        if ret.deprecated {
            output.push_str("            #[deprecated]\n");
        }
        if field_name.serde_rename {
            output.push_str(&format!(
                "            #[serde(rename = {})]\n",
                rust_string_literal(&ret.name)
            ));
        }
        let rust_type = property_rust_type(
            ret,
            domain,
            &command.name,
            domain_map,
            type_map,
            inline_map,
            false,
        )?;
        let field_type = if ret.optional {
            format!("Option<{}>", rust_type)
        } else {
            rust_type
        };
        output.push_str(&format!(
            "            pub {}: {},\n",
            field_name, field_type
        ));
    }
    output.push_str("        }\n");

    Ok(output)
}

/// Returns a custom default value for specific optional fields that should not default to `None`.
///
/// cdpkit only implements flatten mode for session message routing, so `flatten` must be `true`
/// for `AttachToTarget` and `SetAutoAttach` to avoid silent failures.
fn field_default_override(
    domain: &str,
    command_name: &str,
    field_name: &str,
) -> Option<&'static str> {
    match (domain, command_name, field_name) {
        ("Target", "attachToTarget", "flatten") => Some("Some(true)"),
        ("Target", "setAutoAttach", "flatten") => Some("Some(true)"),
        _ => None,
    }
}

fn validation_error_message(domain: &str, command_name: &str) -> Option<&'static str> {
    match (domain, command_name) {
        ("Target", "attachToTarget") => Some(
            "Target.attachToTarget requires flatten=true; cdpkit only supports flattened sessions",
        ),
        ("Target", "setAutoAttach") => Some(
            "Target.setAutoAttach requires flatten=true; cdpkit only supports flattened sessions",
        ),
        _ => None,
    }
}

fn generate_command(
    command: &Command,
    struct_name: &Identifier,
    response_name: Option<&Identifier>,
    domain: &str,
    domain_map: &HashMap<String, String>,
    type_map: &HashMap<String, String>,
    inline_map: &HashMap<String, String>,
) -> Result<String, GeneratorError> {
    let mut output = String::new();
    let method_name = format!("{}.{}", domain, command.name);
    let mut field_namespace =
        IdentifierNamespace::new(format!("{}.methods.{} fields", domain, command.name));
    let fields = command
        .parameters
        .iter()
        .map(|property| {
            field_namespace
                .reserve(&property.name, Identifier::snake(&property.name))
                .map(|identifier| (property, identifier))
        })
        .collect::<Result<Vec<_>, _>>()?;

    if let Some(desc) = &command.description {
        output.push_str(&format!("        /// {}\n", escape_doc(desc)));
    }
    if let Some(redirect) = &command.redirect {
        output.push_str(&format!(
            "        /// Redirected by CDP to the `{}` domain.\n",
            escape_doc(redirect)
        ));
    }
    if command.experimental {
        output.push_str("        /// **EXPERIMENTAL**: This feature is experimental and may change or be removed.\n");
    }
    let required_fields: Vec<_> = fields
        .iter()
        .filter(|(property, _)| !property.optional)
        .collect();
    let has_no_required = required_fields.is_empty();

    if command.deprecated {
        output.push_str("        #[deprecated]\n");
    }
    if has_no_required {
        output.push_str("        #[derive(Debug, Clone, Default, Serialize)]\n");
    } else {
        output.push_str("        #[derive(Debug, Clone, Serialize)]\n");
    }
    output.push_str("        #[serde(rename_all = \"camelCase\")]\n");
    output.push_str(&format!("        pub struct {} {{\n", struct_name));

    for (param, field_name) in &fields {
        if let Some(desc) = &param.description {
            output.push_str(&format!("            /// {}\n", escape_doc(desc)));
        }
        if param.experimental {
            output.push_str("            /// **EXPERIMENTAL**\n");
        }
        if param.deprecated {
            output.push_str("            #[deprecated]\n");
        }
        if param.optional {
            output.push_str("            #[serde(skip_serializing_if = \"Option::is_none\")]\n");
        }
        if field_name.serde_rename {
            output.push_str(&format!(
                "            #[serde(rename = {})]\n",
                rust_string_literal(&param.name)
            ));
        }
        let rust_type = property_rust_type(
            param,
            domain,
            &command.name,
            domain_map,
            type_map,
            inline_map,
            false,
        )?;
        let field_type = if param.optional {
            format!("Option<{}>", rust_type)
        } else {
            rust_type
        };
        output.push_str(&format!(
            "            pub {}: {},\n",
            field_name, field_type
        ));
    }

    output.push_str("        }\n\n");

    // Constructor and builder methods
    output.push_str(&format!("        impl {} {{\n", struct_name));

    if has_no_required {
        output.push_str("            pub fn new() -> Self {\n");
        output.push_str("                Self {\n");
        for (param, field_name) in &fields {
            let default_val =
                field_default_override(domain, &command.name, &param.name).unwrap_or("None");
            output.push_str(&format!(
                "                    {}: {},\n",
                field_name, default_val
            ));
        }
        output.push_str("                }\n");
        output.push_str("            }\n");
    } else {
        output.push_str("            pub fn new(");
        for (i, (param, field_name)) in required_fields.iter().enumerate() {
            if i > 0 {
                output.push_str(", ");
            }
            let rust_type = property_rust_type(
                param,
                domain,
                &command.name,
                domain_map,
                type_map,
                inline_map,
                false,
            )?;
            if rust_type == "String" {
                output.push_str(&format!("{}: impl Into<{}>", field_name, rust_type));
            } else {
                output.push_str(&format!("{}: {}", field_name, rust_type));
            }
        }
        output.push_str(") -> Self {\n");
        output.push_str("                Self {\n");
        for (param, field_name) in &fields {
            let rust_type = property_rust_type(
                param,
                domain,
                &command.name,
                domain_map,
                type_map,
                inline_map,
                false,
            )?;
            if param.optional {
                let default_val =
                    field_default_override(domain, &command.name, &param.name).unwrap_or("None");
                output.push_str(&format!(
                    "                    {}: {},\n",
                    field_name, default_val
                ));
            } else if rust_type == "String" {
                output.push_str(&format!(
                    "                    {}: {}.into(),\n",
                    field_name, field_name
                ));
            } else {
                output.push_str(&format!("                    {},\n", field_name));
            }
        }
        output.push_str("                }\n");
        output.push_str("            }\n");
    }

    let mut builder_namespace =
        IdentifierNamespace::new(format!("{}.methods.{} builders", domain, command.name));
    for (param, field_name) in fields.iter().filter(|(property, _)| property.optional) {
        let with_name =
            builder_namespace.reserve(&param.name, Identifier::prefixed("with_", field_name))?;
        let rust_type = property_rust_type(
            param,
            domain,
            &command.name,
            domain_map,
            type_map,
            inline_map,
            false,
        )?;
        if rust_type == "String" {
            output.push_str(&format!(
                "\n            pub fn {}(mut self, {}: impl Into<{}>) -> Self {{\n",
                with_name, field_name, rust_type
            ));
            output.push_str(&format!(
                "                self.{} = Some({}.into());\n",
                field_name, field_name
            ));
        } else {
            output.push_str(&format!(
                "\n            pub fn {}(mut self, {}: {}) -> Self {{\n",
                with_name, field_name, rust_type
            ));
            output.push_str(&format!(
                "                self.{} = Some({});\n",
                field_name, field_name
            ));
        }
        output.push_str("                self\n");
        output.push_str("            }\n");
    }

    // Method trait implementation
    let result_type = response_name
        .map(|identifier| format!("responses::{identifier}"))
        .unwrap_or_else(|| "()".to_string());

    // send method in the same impl block
    output.push_str(&format!(
        "            pub async fn send(self, target: &(impl crate::Sender + Sync)) -> Result<{}, crate::CdpError> {{\n",
        result_type
    ));
    output.push_str("                target.send_cmd(self).await\n");
    output.push_str("            }\n");
    output.push_str("        }\n\n");

    output.push_str(&format!("        impl Method for {} {{\n", struct_name));
    output.push_str(&format!("            type Response = {};\n", result_type));
    output.push_str(&format!(
        "            const METHOD: &'static str = {};\n",
        rust_string_literal(&method_name)
    ));
    if let Some(message) = validation_error_message(domain, &command.name) {
        output.push_str("\n            fn validate(&self) -> Result<(), crate::CdpError> {\n");
        output.push_str("                if matches!(self.flatten, Some(false)) {\n");
        output.push_str(
            "                    return Err(crate::CdpError::UnsupportedConfiguration(\n",
        );
        output.push_str(&format!(
            "                        {}.to_string(),\n",
            rust_string_literal(message)
        ));
        output.push_str("                    ));\n");
        output.push_str("                }\n");
        output.push_str("                Ok(())\n");
        output.push_str("            }\n");
    }
    output.push_str("        }\n");

    Ok(output)
}

fn generate_event(
    event: &Event,
    struct_name: &Identifier,
    domain: &str,
    domain_map: &HashMap<String, String>,
    type_map: &HashMap<String, String>,
    inline_map: &HashMap<String, String>,
) -> Result<String, GeneratorError> {
    let mut output = String::new();
    let method_name = format!("{}.{}", domain, event.name);
    let mut namespace =
        IdentifierNamespace::new(format!("{}.events.{} fields", domain, event.name));
    let fields = event
        .parameters
        .iter()
        .map(|property| {
            namespace
                .reserve(&property.name, Identifier::snake(&property.name))
                .map(|identifier| (property, identifier))
        })
        .collect::<Result<Vec<_>, _>>()?;

    if let Some(desc) = &event.description {
        output.push_str(&format!("        /// {}\n", escape_doc(desc)));
    }
    if event.experimental {
        output.push_str("        /// **EXPERIMENTAL**: This feature is experimental and may change or be removed.\n");
    }
    if event.deprecated {
        output.push_str("        #[deprecated]\n");
    }
    output.push_str("        #[derive(Debug, Clone, Deserialize)]\n");
    output.push_str("        #[serde(rename_all = \"camelCase\")]\n");
    output.push_str(&format!("        pub struct {} {{\n", struct_name));

    for (param, field_name) in fields {
        if let Some(desc) = &param.description {
            output.push_str(&format!("            /// {}\n", escape_doc(desc)));
        }
        if param.experimental {
            output.push_str("            /// **EXPERIMENTAL**\n");
        }
        if param.deprecated {
            output.push_str("            #[deprecated]\n");
        }
        if field_name.serde_rename {
            output.push_str(&format!(
                "            #[serde(rename = {})]\n",
                rust_string_literal(&param.name)
            ));
        }
        let rust_type = property_rust_type(
            param,
            domain,
            &event.name,
            domain_map,
            type_map,
            inline_map,
            false,
        )?;
        let field_type = if param.optional {
            format!("Option<{}>", rust_type)
        } else {
            rust_type
        };
        output.push_str(&format!(
            "            pub {}: {},\n",
            field_name, field_type
        ));
    }

    output.push_str("        }\n\n");

    output.push_str(&format!("        impl {} {{\n", struct_name));
    output.push_str(
        "            pub fn subscribe(\n                target: &(impl crate::Sender + Sync),\n                buffer: crate::EventBuffer,\n            ) -> crate::EventStream<Self> {\n",
    );
    output.push_str(&format!(
        "                target.event_stream({}, buffer)\n",
        rust_string_literal(&method_name)
    ));
    output.push_str("            }\n");
    output.push_str("        }\n");

    Ok(output)
}

fn escape_doc(s: &str) -> String {
    let normalized = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut escaped = String::with_capacity(normalized.len());
    let mut remaining = normalized.as_str();

    while let Some(url_start) = find_url_start(remaining) {
        push_escaped_doc_text(&mut escaped, &remaining[..url_start]);
        let url_tail = &remaining[url_start..];
        let url_end = url_tail
            .find(|character: char| character.is_whitespace() || matches!(character, '<' | '>'))
            .unwrap_or(url_tail.len());
        escaped.push('<');
        escaped.push_str(&url_tail[..url_end]);
        escaped.push('>');
        remaining = &url_tail[url_end..];
    }

    push_escaped_doc_text(&mut escaped, remaining);
    escaped
}

fn find_url_start(value: &str) -> Option<usize> {
    ["https://", "http://"]
        .into_iter()
        .filter_map(|prefix| value.find(prefix))
        .min()
}

fn push_escaped_doc_text(output: &mut String, value: &str) {
    for character in value.chars() {
        if matches!(character, '[' | ']' | '<' | '>') {
            output.push('\\');
        }
        output.push(character);
    }
}

fn rust_string_literal(value: &str) -> String {
    format!("{value:?}")
}

fn property_rust_type(
    property: &Property,
    domain: &str,
    owner: &str,
    domain_map: &HashMap<String, String>,
    type_map: &HashMap<String, String>,
    inline_map: &HashMap<String, String>,
    from_types_submod: bool,
) -> Result<String, GeneratorError> {
    let key = semantic::inline_key(domain, owner, &property.name);
    type_ref_rust_type(
        &property.type_ref,
        domain,
        domain_map,
        type_map,
        inline_map,
        &key,
        from_types_submod,
    )
}

fn type_ref_rust_type(
    type_ref: &TypeRef,
    domain: &str,
    domain_map: &HashMap<String, String>,
    type_map: &HashMap<String, String>,
    inline_map: &HashMap<String, String>,
    key: &str,
    from_types_submod: bool,
) -> Result<String, GeneratorError> {
    if semantic::inline_enum(type_ref).is_some() {
        let name = inline_map
            .get(key)
            .ok_or_else(|| GeneratorError::InvalidTypeDefinition {
                context: key.to_string(),
                reason: "missing generated inline enum name".to_string(),
            })?;
        return Ok(if from_types_submod {
            name.clone()
        } else {
            format!("types::{name}")
        });
    }

    match type_ref {
        TypeRef::Simple { type_, items, .. } => match type_.as_str() {
            "string" => Ok("String".to_string()),
            "integer" => Ok("i64".to_string()),
            "number" => Ok("f64".to_string()),
            "boolean" => Ok("bool".to_string()),
            "object" | "any" => Ok("serde_json::Value".to_string()),
            "array" => {
                let items = items
                    .as_deref()
                    .ok_or_else(|| GeneratorError::InvalidArrayItems {
                        context: key.to_string(),
                    })?;
                let item_type = type_ref_rust_type(
                    items,
                    domain,
                    domain_map,
                    type_map,
                    inline_map,
                    &semantic::inline_items_key(key),
                    from_types_submod,
                )?;
                Ok(format!("Vec<{item_type}>"))
            }
            primitive => Err(GeneratorError::UnsupportedPrimitive {
                primitive: primitive.to_string(),
                context: key.to_string(),
            }),
        },
        TypeRef::Ref { ref_ } => {
            let resolved = semantic::resolve_reference(domain, ref_);
            let type_name =
                type_map
                    .get(&resolved)
                    .ok_or_else(|| GeneratorError::UnresolvedReference {
                        reference: ref_.clone(),
                        context: key.to_string(),
                    })?;
            if let Some((referenced_domain, _)) = ref_.split_once('.') {
                let domain_name = domain_map.get(referenced_domain).ok_or_else(|| {
                    GeneratorError::UnresolvedReference {
                        reference: ref_.clone(),
                        context: key.to_string(),
                    }
                })?;
                Ok(format!("{domain_name}::types::{type_name}"))
            } else if from_types_submod {
                Ok(type_name.clone())
            } else {
                Ok(format!("types::{type_name}"))
            }
        }
    }
}

fn known_variant_identifier(value: &str) -> Identifier {
    let mut identifier = Identifier::variant(value);
    if identifier.spelling == "UnknownValue" {
        identifier.spelling = "UnknownValueKnown".to_string();
    }
    identifier
}

fn generate_enum_impls(
    type_name: &Identifier,
    variants: &[(&String, Identifier)],
    is_open: bool,
) -> String {
    let mut output = String::new();
    output.push_str(&format!("        impl AsRef<str> for {type_name} {{\n"));
    output.push_str("            fn as_ref(&self) -> &str {\n                match self {\n");
    for (value, variant) in variants {
        output.push_str(&format!(
            "                    Self::{variant} => {},\n",
            rust_string_literal(value)
        ));
    }
    if is_open {
        output.push_str("                    Self::UnknownValue(value) => value.as_str(),\n");
    }
    output.push_str("                }\n            }\n        }\n");
    output.push_str(&format!(
        "        impl std::str::FromStr for {type_name} {{\n"
    ));
    output.push_str(if is_open {
        "            type Err = std::convert::Infallible;\n"
    } else {
        "            type Err = String;\n"
    });
    output.push_str("            fn from_str(s: &str) -> Result<Self, Self::Err> {\n                match s {\n");
    for (value, variant) in variants {
        output.push_str(&format!(
            "                    {} => Ok(Self::{variant}),\n",
            rust_string_literal(value)
        ));
    }
    output.push_str(if is_open {
        "                    _ => Ok(Self::UnknownValue(s.to_string())),\n"
    } else {
        "                    _ => Err(s.to_string()),\n"
    });
    output.push_str("                }\n            }\n        }\n");
    if is_open {
        output.push_str(&generate_open_enum_serde(type_name));
    }
    output.push_str(&format!(
        "        impl std::fmt::Display for {type_name} {{\n            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {{\n                f.write_str(self.as_ref())\n            }}\n        }}\n"
    ));
    output
}

fn generate_open_enum_serde(type_name: &Identifier) -> String {
    format!(
        "        impl Serialize for {type_name} {{\n            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {{\n                serializer.serialize_str(self.as_ref())\n            }}\n        }}\n        impl<'de> Deserialize<'de> for {type_name} {{\n            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {{\n                let value = String::deserialize(deserializer)?;\n                Ok(value.parse().expect(\"open enum parsing is infallible\"))\n            }}\n        }}\n"
    )
}

fn item_namespace(name: impl Into<String>) -> IdentifierNamespace {
    IdentifierNamespace::with_reserved(name, GENERATED_ITEM_NAMES)
}

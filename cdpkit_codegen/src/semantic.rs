use crate::{
    error::GeneratorError,
    parser::{Domain, Property, Protocol, TypeRef},
};
use std::collections::{HashMap, HashSet, VecDeque};

pub(crate) struct SemanticModel {
    open_enums: HashSet<String>,
    recursive_edges: HashSet<(String, String)>,
}

impl SemanticModel {
    pub(crate) fn analyze(protocols: &[Protocol]) -> Result<Self, GeneratorError> {
        validate_versions(protocols)?;
        let domains = protocols
            .iter()
            .flat_map(|protocol| protocol.domains.iter())
            .collect::<Vec<_>>();
        validate_declarations(&domains)?;

        let known_types = domains
            .iter()
            .flat_map(|domain| {
                domain
                    .types
                    .iter()
                    .map(move |type_def| type_key(&domain.domain, &type_def.id))
            })
            .collect::<HashSet<_>>();
        let mut edges = HashMap::<String, Vec<String>>::new();
        let mut output_roots = Vec::new();
        let mut open_enums = HashSet::new();

        for domain in &domains {
            validate_domain(domain, &known_types, &mut edges)?;
            collect_output_roots(domain, &known_types, &mut output_roots, &mut open_enums)?;
        }

        let mut queue = VecDeque::from(output_roots);
        let mut output_types = HashSet::new();
        while let Some(current) = queue.pop_front() {
            if !output_types.insert(current.clone()) {
                continue;
            }
            if let Some(next) = edges.get(&current) {
                queue.extend(next.iter().cloned());
            }
        }

        for domain in &domains {
            for type_def in &domain.types {
                let key = type_key(&domain.domain, &type_def.id);
                if !output_types.contains(&key) {
                    continue;
                }
                if !type_def.enum_.is_empty() {
                    open_enums.insert(key.clone());
                }
                if let Some(items) = &type_def.items {
                    collect_inline_enums(items, &inline_items_key(&key), &mut open_enums);
                }
                for property in &type_def.properties {
                    collect_inline_enums(
                        &property.type_ref,
                        &inline_key(&domain.domain, &type_def.id, &property.name),
                        &mut open_enums,
                    );
                }
            }
        }

        let mut recursive_edges = HashSet::new();
        for (source, targets) in &edges {
            for target in targets {
                if reaches(target, source, &edges) {
                    recursive_edges.insert((source.clone(), target.clone()));
                }
            }
        }

        Ok(Self {
            open_enums,
            recursive_edges,
        })
    }

    pub(crate) fn enum_is_open(&self, key: &str) -> bool {
        self.open_enums.contains(key)
    }

    pub(crate) fn reference_requires_box(&self, source: &str, target: &str) -> bool {
        self.recursive_edges
            .contains(&(source.to_string(), target.to_string()))
    }
}

pub(crate) fn type_key(domain: &str, name: &str) -> String {
    format!("{domain}.{name}")
}

pub(crate) fn inline_key(domain: &str, owner: &str, property: &str) -> String {
    format!("{domain}.{owner}.{property}")
}

pub(crate) fn inline_items_key(parent: &str) -> String {
    format!("{parent}.$items")
}

pub(crate) fn inline_enum(type_ref: &TypeRef) -> Option<&[String]> {
    match type_ref {
        TypeRef::Simple { type_, enum_, .. } if type_ == "string" && !enum_.is_empty() => {
            Some(enum_)
        }
        _ => None,
    }
}

pub(crate) fn resolve_reference(domain: &str, reference: &str) -> String {
    if reference.contains('.') {
        reference.to_string()
    } else {
        type_key(domain, reference)
    }
}

fn validate_versions(protocols: &[Protocol]) -> Result<(), GeneratorError> {
    let Some(first) = protocols.first() else {
        return Ok(());
    };
    for protocol in &protocols[1..] {
        if protocol.version.major != first.version.major
            || protocol.version.minor != first.version.minor
        {
            return Err(GeneratorError::ProtocolVersionMismatch {
                expected: format!("{}.{}", first.version.major, first.version.minor),
                found: format!("{}.{}", protocol.version.major, protocol.version.minor),
            });
        }
    }
    Ok(())
}

fn validate_declarations(domains: &[&Domain]) -> Result<(), GeneratorError> {
    let mut domain_names = HashSet::new();
    for domain in domains {
        if !domain_names.insert(domain.domain.as_str()) {
            return Err(GeneratorError::DuplicateDomain {
                domain: domain.domain.clone(),
            });
        }
        validate_unique(
            &format!("{}.types", domain.domain),
            domain.types.iter().map(|item| item.id.as_str()),
        )?;
        validate_unique(
            &format!("{}.commands", domain.domain),
            domain.commands.iter().map(|item| item.name.as_str()),
        )?;
        validate_unique(
            &format!("{}.events", domain.domain),
            domain.events.iter().map(|item| item.name.as_str()),
        )?;
    }
    Ok(())
}

fn validate_unique<'a>(
    namespace: &str,
    names: impl Iterator<Item = &'a str>,
) -> Result<(), GeneratorError> {
    let mut seen = HashSet::new();
    for name in names {
        if !seen.insert(name) {
            return Err(GeneratorError::DuplicateDeclaration {
                namespace: namespace.to_string(),
                name: name.to_string(),
            });
        }
    }
    Ok(())
}

fn validate_domain(
    domain: &Domain,
    known_types: &HashSet<String>,
    edges: &mut HashMap<String, Vec<String>>,
) -> Result<(), GeneratorError> {
    for type_def in &domain.types {
        let owner = type_key(&domain.domain, &type_def.id);
        let primitive =
            type_def
                .type_
                .as_deref()
                .ok_or_else(|| GeneratorError::InvalidTypeDefinition {
                    context: owner.clone(),
                    reason: "missing type schema".to_string(),
                })?;
        if !type_def.enum_.is_empty() && primitive != "string" {
            return Err(GeneratorError::InvalidTypeDefinition {
                context: owner.clone(),
                reason: "enum values require string type".to_string(),
            });
        }
        if !type_def.properties.is_empty() && primitive != "object" {
            return Err(GeneratorError::InvalidTypeDefinition {
                context: owner.clone(),
                reason: "properties require object type".to_string(),
            });
        }
        validate_primitive(
            primitive,
            type_def.items.as_deref(),
            &owner,
            &domain.domain,
            known_types,
        )?;
        if let Some(items) = &type_def.items {
            collect_edges(items, &domain.domain, &owner, edges);
        }
        for property in &type_def.properties {
            validate_type_ref(
                &property.type_ref,
                &format!("{owner}.{}", property.name),
                &domain.domain,
                known_types,
            )?;
            collect_edges(&property.type_ref, &domain.domain, &owner, edges);
        }
    }
    for command in &domain.commands {
        for property in command.parameters.iter().chain(&command.returns) {
            validate_type_ref(
                &property.type_ref,
                &format!("{}.{}.{}", domain.domain, command.name, property.name),
                &domain.domain,
                known_types,
            )?;
        }
    }
    for event in &domain.events {
        for property in &event.parameters {
            validate_type_ref(
                &property.type_ref,
                &format!("{}.{}.{}", domain.domain, event.name, property.name),
                &domain.domain,
                known_types,
            )?;
        }
    }
    Ok(())
}

fn validate_type_ref(
    type_ref: &TypeRef,
    context: &str,
    domain: &str,
    known_types: &HashSet<String>,
) -> Result<(), GeneratorError> {
    match type_ref {
        TypeRef::Simple {
            type_,
            items,
            enum_,
        } => {
            if !enum_.is_empty() && type_ != "string" {
                return Err(GeneratorError::InvalidTypeDefinition {
                    context: context.to_string(),
                    reason: "inline enum values require string type".to_string(),
                });
            }
            validate_primitive(type_, items.as_deref(), context, domain, known_types)
        }
        TypeRef::Ref { ref_ } => validate_reference(ref_, context, domain, known_types),
    }
}

fn validate_primitive(
    primitive: &str,
    items: Option<&TypeRef>,
    context: &str,
    domain: &str,
    known_types: &HashSet<String>,
) -> Result<(), GeneratorError> {
    match primitive {
        "array" => {
            let items = items.ok_or_else(|| GeneratorError::InvalidArrayItems {
                context: context.to_string(),
            })?;
            validate_type_ref(
                items,
                &format!("{context} array items"),
                domain,
                known_types,
            )
        }
        "string" | "integer" | "number" | "boolean" | "object" | "any" => {
            if items.is_some() {
                Err(GeneratorError::InvalidArrayItems {
                    context: context.to_string(),
                })
            } else {
                Ok(())
            }
        }
        _ => Err(GeneratorError::UnsupportedPrimitive {
            primitive: primitive.to_string(),
            context: context.to_string(),
        }),
    }
}

fn validate_reference(
    reference: &str,
    context: &str,
    domain: &str,
    known_types: &HashSet<String>,
) -> Result<(), GeneratorError> {
    let resolved = resolve_reference(domain, reference);
    if known_types.contains(&resolved) {
        Ok(())
    } else {
        Err(GeneratorError::UnresolvedReference {
            reference: reference.to_string(),
            context: context.to_string(),
        })
    }
}

fn collect_edges(
    type_ref: &TypeRef,
    domain: &str,
    owner: &str,
    edges: &mut HashMap<String, Vec<String>>,
) {
    match type_ref {
        TypeRef::Ref { ref_ } => edges
            .entry(owner.to_string())
            .or_default()
            .push(resolve_reference(domain, ref_)),
        TypeRef::Simple {
            items: Some(items), ..
        } => collect_edges(items, domain, owner, edges),
        TypeRef::Simple { items: None, .. } => {}
    }
}

fn collect_output_roots(
    domain: &Domain,
    known_types: &HashSet<String>,
    roots: &mut Vec<String>,
    open_enums: &mut HashSet<String>,
) -> Result<(), GeneratorError> {
    for command in &domain.commands {
        for property in &command.returns {
            collect_root(
                property,
                &domain.domain,
                &command.name,
                known_types,
                roots,
                open_enums,
            )?;
        }
    }
    for event in &domain.events {
        for property in &event.parameters {
            collect_root(
                property,
                &domain.domain,
                &event.name,
                known_types,
                roots,
                open_enums,
            )?;
        }
    }
    Ok(())
}

fn collect_root(
    property: &Property,
    domain: &str,
    owner: &str,
    known_types: &HashSet<String>,
    roots: &mut Vec<String>,
    open_enums: &mut HashSet<String>,
) -> Result<(), GeneratorError> {
    collect_inline_enums(
        &property.type_ref,
        &inline_key(domain, owner, &property.name),
        open_enums,
    );
    collect_references(&property.type_ref, domain, known_types, roots)
}

fn collect_inline_enums(type_ref: &TypeRef, key: &str, open_enums: &mut HashSet<String>) {
    if inline_enum(type_ref).is_some() {
        open_enums.insert(key.to_string());
    }
    if let TypeRef::Simple {
        items: Some(items), ..
    } = type_ref
    {
        collect_inline_enums(items, &inline_items_key(key), open_enums);
    }
}

fn collect_references(
    type_ref: &TypeRef,
    domain: &str,
    known_types: &HashSet<String>,
    roots: &mut Vec<String>,
) -> Result<(), GeneratorError> {
    match type_ref {
        TypeRef::Ref { ref_ } => {
            let resolved = resolve_reference(domain, ref_);
            if known_types.contains(&resolved) {
                roots.push(resolved);
                Ok(())
            } else {
                Err(GeneratorError::UnresolvedReference {
                    reference: ref_.clone(),
                    context: domain.to_string(),
                })
            }
        }
        TypeRef::Simple {
            items: Some(items), ..
        } => collect_references(items, domain, known_types, roots),
        TypeRef::Simple { items: None, .. } => Ok(()),
    }
}

fn reaches(start: &str, goal: &str, edges: &HashMap<String, Vec<String>>) -> bool {
    let mut pending = vec![start.to_string()];
    let mut visited = HashSet::new();
    while let Some(current) = pending.pop() {
        if current == goal {
            return true;
        }
        if !visited.insert(current.clone()) {
            continue;
        }
        if let Some(next) = edges.get(&current) {
            pending.extend(next.iter().cloned());
        }
    }
    false
}

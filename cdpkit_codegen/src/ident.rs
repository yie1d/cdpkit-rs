use crate::error::GeneratorError;
use heck::{ToPascalCase, ToSnakeCase};
use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Clone, Debug)]
pub(crate) struct Identifier {
    pub(crate) spelling: String,
    pub(crate) serde_rename: bool,
}

impl Identifier {
    pub(crate) fn snake(original: &str) -> Self {
        Self::new(original, original.to_snake_case())
    }

    pub(crate) fn pascal(original: &str) -> Self {
        Self::new(original, original.to_pascal_case())
    }

    pub(crate) fn variant(original: &str) -> Self {
        let mut identifier = Self::pascal(original);
        if matches!(
            original.to_ascii_lowercase().as_str(),
            "type" | "ref" | "mod" | "use" | "loop" | "move" | "match" | "self" | "override"
        ) && !identifier.spelling.ends_with('_')
        {
            identifier.spelling.push('_');
        }
        identifier
    }

    pub(crate) fn type_id(original: &str) -> Self {
        if original
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_uppercase())
            && is_legal_ascii_identifier(original)
        {
            Self::new(original, original.to_string())
        } else {
            Self::pascal(original)
        }
    }

    pub(crate) fn domain(original: &str) -> Self {
        let mut identifier = Self::snake(original);
        if identifier.spelling.contains("_d_o_m_") {
            identifier.spelling = identifier.spelling.replace("_d_o_m_", "_dom_");
        }
        identifier
    }

    pub(crate) fn prefixed(prefix: &str, identifier: &Self) -> Self {
        Self {
            spelling: format!("{prefix}{}", identifier.spelling),
            serde_rename: false,
        }
    }

    fn new(original: &str, normalized: String) -> Self {
        let mut spelling: String = normalized
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();

        if spelling.is_empty() {
            spelling.push('_');
        } else if !spelling
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        {
            spelling.insert(0, '_');
        }

        if spelling == "_" || is_rust_2021_keyword(&spelling) {
            spelling.push('_');
        }

        let serde_rename = serde_camel_case(&spelling) != original || spelling != normalized;
        Self {
            spelling,
            serde_rename,
        }
    }
}

fn is_legal_ascii_identifier(identifier: &str) -> bool {
    let mut chars = identifier.chars();
    chars
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

impl fmt::Display for Identifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.spelling)
    }
}

pub(crate) struct IdentifierNamespace {
    name: String,
    generated: HashMap<String, String>,
    reserved: HashSet<String>,
}

impl IdentifierNamespace {
    pub(crate) fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            generated: HashMap::new(),
            reserved: HashSet::new(),
        }
    }

    pub(crate) fn with_reserved(name: impl Into<String>, reserved: &[&str]) -> Self {
        Self {
            name: name.into(),
            generated: HashMap::new(),
            reserved: reserved.iter().map(|name| (*name).to_string()).collect(),
        }
    }

    pub(crate) fn reserve(
        &mut self,
        original: &str,
        mut identifier: Identifier,
    ) -> Result<Identifier, GeneratorError> {
        if self.reserved.contains(&identifier.spelling) {
            identifier.spelling.push('_');
        }
        if let Some(previous) = self.generated.get(&identifier.spelling) {
            return Err(GeneratorError::IdentifierCollision {
                namespace: self.name.clone(),
                generated: identifier.spelling,
                originals: vec![previous.clone(), original.to_string()],
            });
        }
        self.generated
            .insert(identifier.spelling.clone(), original.to_string());
        Ok(identifier)
    }
}

fn serde_camel_case(field: &str) -> String {
    let mut pascal = String::new();
    let mut capitalize = true;
    for ch in field.chars() {
        if ch == '_' {
            capitalize = true;
        } else if capitalize {
            pascal.push(ch.to_ascii_uppercase());
            capitalize = false;
        } else {
            pascal.push(ch);
        }
    }
    if let Some(first) = pascal.get_mut(..1) {
        first.make_ascii_lowercase();
    }
    pascal
}

fn is_rust_2021_keyword(identifier: &str) -> bool {
    matches!(
        identifier,
        "as" | "async"
            | "await"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
            | "abstract"
            | "become"
            | "box"
            | "do"
            | "final"
            | "macro"
            | "override"
            | "priv"
            | "try"
            | "typeof"
            | "unsized"
            | "virtual"
            | "yield"
            | "macro_rules"
            | "union"
    )
}

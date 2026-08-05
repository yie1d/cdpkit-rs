use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum GeneratorError {
    #[error("protocol version mismatch: expected {expected}, found {found}")]
    ProtocolVersionMismatch { expected: String, found: String },

    #[error("duplicate domain declaration: {domain}")]
    DuplicateDomain { domain: String },

    #[error("duplicate declaration in {namespace}: {name}")]
    DuplicateDeclaration { namespace: String, name: String },

    #[error("unsupported primitive `{primitive}` in {context}")]
    UnsupportedPrimitive { primitive: String, context: String },

    #[error("array items must contain exactly one valid schema in {context}")]
    InvalidArrayItems { context: String },

    #[error("unresolved reference `{reference}` in {context}")]
    UnresolvedReference { reference: String, context: String },

    #[error("invalid type definition in {context}: {reason}")]
    InvalidTypeDefinition { context: String, reason: String },

    #[error("identifier collision in {namespace}: {originals:?} all normalize to {generated}")]
    IdentifierCollision {
        namespace: String,
        generated: String,
        originals: Vec<String>,
    },
}

#[derive(Debug, Error)]
pub enum UpdateError {
    #[error(transparent)]
    Fetch(#[from] crate::fetch::FetchError),

    #[error("invalid {snapshot}: {source}")]
    Parse {
        snapshot: &'static str,
        #[source]
        source: serde_json::Error,
    },

    #[error(transparent)]
    Generate(#[from] GeneratorError),

    #[error(transparent)]
    Output(#[from] crate::output::OutputError),
}

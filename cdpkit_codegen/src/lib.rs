mod error;
mod fetch;
mod generator;
mod ident;
mod output;
mod parser;
mod semantic;
mod snapshot;
mod update;

pub use error::{GeneratorError, UpdateError};
pub use fetch::FetchError;
pub use output::OutputError;
pub use update::{
    apply_snapshots, generate_from_files as generate, update_from_upstream as update, CodegenPaths,
};

#[cfg(test)]
mod generator_golden_tests;
#[cfg(test)]
mod generator_identifier_tests;
#[cfg(test)]
mod generator_semantic_tests;

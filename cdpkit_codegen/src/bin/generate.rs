use cdpkit_codegen::{generate, update, CodegenPaths};
use std::path::PathBuf;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let should_update = args.contains(&"--update".to_string());

    // Protocol files in cdpkit_codegen/protocol
    let protocol_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("protocol");
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let output_path = workspace_root.join("cdpkit/src/protocol.rs");

    let paths = CodegenPaths::new(protocol_dir.clone(), output_path.clone());

    if should_update {
        println!(
            "Downloading the pinned protocol revision to {:?}...",
            protocol_dir
        );
        update(&paths).await?;
        println!("Protocols and generated code updated successfully.");
        return Ok(());
    }

    println!("Generating code...");
    generate(&paths)?;

    println!("Code generated successfully at {:?}", output_path);

    Ok(())
}

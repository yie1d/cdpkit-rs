use std::fs;
use std::path::PathBuf;

fn release_workflow() -> String {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("cdpkit_codegen must be inside the workspace")
        .to_path_buf();
    fs::read_to_string(workspace.join(".github/workflows/release.yml"))
        .expect("release workflow must be readable")
}

#[test]
fn release_rejects_moved_tags_and_verifies_published_provenance() {
    let workflow = release_workflow().replace("\r\n", "\n");

    assert!(
        !workflow.contains("git fetch --force"),
        "release validation must not silently overwrite a local tag"
    );
    let publish_job = workflow
        .split("  publish:\n")
        .nth(1)
        .and_then(|jobs| jobs.split("\n  extract-notes:").next())
        .expect("publish job must exist");
    assert!(
        publish_job.contains("Verify release tag is unchanged"),
        "the remote tag must be rechecked before publishing"
    );

    let release_job = workflow
        .split("  release:\n")
        .nth(1)
        .expect("release job must exist");
    assert!(
        release_job.contains("Verify release tag is unchanged"),
        "the remote tag must be rechecked before creating the GitHub release"
    );
    assert!(
        workflow.contains("Verify packaged VCS provenance"),
        "the local crate package must identify the validated tag commit"
    );
    assert!(
        workflow.contains("Verify crates.io checksum and VCS provenance"),
        "the published crate must be downloaded and checked"
    );
    assert!(
        workflow.contains("PUBLISHED_VCS_SHA")
            && workflow.contains("EXPECTED_COMMIT")
            && workflow.contains("sha256sum --check"),
        "published provenance must compare the crate checksum and VCS SHA with the tag commit"
    );
}

use shared::pipeline_yaml::parse_and_validate;
use std::fs;
use std::path::PathBuf;

/// Every example pipeline — the top-level samples AND the per-plugin
/// verification library under `verify/` — must pass schema validation.
/// Recursive: the verify/ subdirectory holds one reusable sample per
/// marketplace plugin (see example/pipelines/verify/README.md).
fn parse_dir(dir: &std::path::Path, failed: &mut Vec<String>) {
    for entry in fs::read_dir(dir).expect("example/pipelines") {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            parse_dir(&path, failed);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("yml") {
            continue;
        }
        let yaml = fs::read_to_string(&path).unwrap();
        let r = parse_and_validate(&yaml);
        if !r.valid {
            failed.push(format!(
                "{}: {:?}",
                path.strip_prefix(dir).unwrap_or(&path).display(),
                r.errors
            ));
        }
    }
}

#[test]
fn all_example_pipelines_parse_and_validate() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../example/pipelines");
    let mut failed = Vec::new();
    parse_dir(&dir, &mut failed);
    assert!(
        failed.is_empty(),
        "invalid example pipelines:\n{}",
        failed.join("\n")
    );
}

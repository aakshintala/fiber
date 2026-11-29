//! Ensures crate tests use the shared child environment helper.

use std::path::{Path, PathBuf};

const OLD_ENV_CALL: &str = ".envs(fakes::check_run())";

#[test]
fn every_crate_child_uses_the_shared_environment_helper() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repository = manifest
        .ancestors()
        .nth(2)
        .expect("fakes manifest lives below the repository root");
    let scan_test = Path::new("crates/fakes/tests/child_env_scan.rs");
    let mut matches = Vec::new();
    collect_old_env_calls(
        &repository.join("crates"),
        &repository,
        scan_test,
        &mut matches,
    )
    .expect("scan crate source files");

    assert!(
        matches.is_empty(),
        "replace legacy child environment calls with fakes::child_env():\n{}",
        matches.join("\n")
    );
}

fn collect_old_env_calls(
    directory: &Path,
    repository: &Path,
    scan_test: &Path,
    matches: &mut Vec<String>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_old_env_calls(&path, repository, scan_test, matches)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let relative = path
                .strip_prefix(repository)
                .expect("Rust source is below the repository root");
            if relative == scan_test {
                continue;
            }

            let contents = std::fs::read_to_string(&path)?;
            for (line_number, line) in contents.lines().enumerate() {
                if line.contains(OLD_ENV_CALL) {
                    matches.push(format!("{}:{}", relative.display(), line_number + 1));
                }
            }
        }
    }
    Ok(())
}

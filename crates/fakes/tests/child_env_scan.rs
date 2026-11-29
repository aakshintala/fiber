//! Ensures crate tests use the shared child environment helper.

use std::path::{Path, PathBuf};

const ENV_CALL_PREFIX: &str = ".envs(";
const ENV_CALL_SUFFIX: &str = "fakes::check_run())";

#[test]
fn legacy_call_scan_accepts_newlines_after_envs() {
    assert_eq!(
        legacy_call_lines(".envs(\n    fakes::check_run())"),
        vec![1]
    );
}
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
        repository,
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

fn legacy_call_lines(contents: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    for (byte_index, _) in contents.match_indices(ENV_CALL_PREFIX) {
        let mut suffix_start = byte_index + ENV_CALL_PREFIX.len();
        while contents
            .as_bytes()
            .get(suffix_start)
            .is_some_and(u8::is_ascii_whitespace)
        {
            suffix_start += 1;
        }
        if contents[suffix_start..].starts_with(ENV_CALL_SUFFIX) {
            lines.push(
                contents[..byte_index]
                    .bytes()
                    .filter(|byte| *byte == b'\n')
                    .count()
                    + 1,
            );
        }
    }
    lines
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
                .map_err(std::io::Error::other)?;
            if relative == scan_test {
                continue;
            }

            let contents = std::fs::read_to_string(&path)?;
            for line_number in legacy_call_lines(&contents) {
                matches.push(format!("{}:{}", relative.display(), line_number));
            }
        }
    }
    Ok(())
}

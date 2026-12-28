use std::path::{Path, PathBuf};

const LIST: &str = include_str!("../mutants-paths.txt");

fn patterns() -> impl Iterator<Item = &'static str> {
    LIST.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.strip_prefix('!').unwrap_or(line))
}

/// cargo-mutants' `--file` rule for the two forms the list uses: `*` stays
/// in one directory, and a trailing `**` takes everything below.
fn matches(pattern: &str, path: &str) -> bool {
    let mut names = path.split('/');
    for part in pattern.split('/') {
        if part == "**" {
            return names.next().is_some();
        }
        let Some(name) = names.next() else {
            return false;
        };
        let matched = match part.split_once('*') {
            Some((head, tail)) => name
                .strip_prefix(head)
                .is_some_and(|rest| rest.ends_with(tail)),
            None => part == name,
        };
        if !matched {
            return false;
        }
    }
    names.next().is_none()
}

/// The product Rust files under `dir`, relative to `root`.
fn product_files(root: &Path, dir: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("a source directory reads") {
        let path = entry.expect("a directory entry reads").path();
        if path.is_dir() {
            product_files(root, &path, found);
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.ends_with(".rs") && !name.ends_with("tests.rs") {
            let relative = path.strip_prefix(root).expect("under the root");
            found.push(relative.to_str().expect("a UTF-8 path").to_owned());
        }
    }
}

#[test]
fn every_listed_path_matches_a_product_file() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    let crates = std::fs::read_dir(&root)
        .expect("the repository root reads")
        .map(|entry| entry.expect("a directory entry reads"))
        .find(|entry| entry.file_name() == "crates")
        .expect("the crates directory exists")
        .path();
    product_files(&root, &crates, &mut files);
    let unmatched: Vec<&str> = patterns()
        .filter(|pattern| !files.iter().any(|file| matches(pattern, file)))
        .collect();
    assert!(unmatched.is_empty(), "no file matches {unmatched:?}");
}

/// A pattern in another glob form would be read differently here than by
/// cargo-mutants and `scripts/mutants-shard-finish`.
#[test]
fn every_listed_path_uses_only_the_two_glob_forms() {
    assert!(patterns().count() > 0);
    for pattern in patterns() {
        let body = pattern.strip_suffix("/**").unwrap_or(pattern);
        assert!(
            pattern.starts_with("crates/")
                && !body.contains("**")
                && !body.contains(['?', '[', '{', '\\', ' '])
                && body.split('/').all(|part| part.matches('*').count() <= 1),
            "{pattern}"
        );
    }
}

#[test]
fn shell_exclusion_keeps_other_and_new_files_listed() {
    let listed = |path: &str| {
        LIST.lines()
            .any(|line| !line.starts_with(['#', '!']) && matches(line, path))
            && !LIST
                .lines()
                .filter_map(|line| line.strip_prefix('!'))
                .any(|pattern| matches(pattern, path))
    };
    assert!(!listed("crates/tools/src/shell/guard.rs"));
    assert!(listed("crates/tools/src/shell/new_file.rs"));
    assert!(listed("crates/tools/src/shell/nested/new_file.rs"));
}

#[test]
fn a_star_stays_in_one_directory() {
    assert!(matches("a/k*.rs", "a/keeper_child.rs"));
    assert!(!matches("a/k*.rs", "a/keeper/child.rs"));
    assert!(matches("a/**", "a/b/c.rs"));
    assert!(!matches("a/**", "a"));
    assert!(!matches("a/b.rs", "a/b.rs/c"));
    assert!(!matches("a/b.rs", "a/c.rs"));
}

/// Both pull-request jobs take the list through one script, so Selection's
/// count and the shards cover the same edits.
#[test]
fn the_pull_request_jobs_both_read_the_list() {
    let workflow = include_str!("../../.github/workflows/ci.yml");
    assert_eq!(
        workflow
            .matches("files=$(scripts/mutants-file-args)")
            .count(),
        2
    );
    let runs: Vec<&str> = workflow
        .lines()
        .filter(|line| line.trim_start().starts_with("cargo mutants --in-diff \""))
        .collect();
    assert_eq!(runs.len(), 3, "{runs:?}");
    for line in runs {
        assert!(line.contains(r#""${file_args[@]}""#), "{line}");
    }
    assert!(
        workflow
            .contains("--in-diff \"$RUNNER_TEMP/diff.patch\"\n            \"${file_args[@]}\"\n")
    );
}

#[test]
fn pull_request_shards_keep_their_partition_and_reduce_build_cost() {
    let workflow = include_str!("../../.github/workflows/ci.yml");
    let job = workflow
        .split("  mutants:\n")
        .nth(1)
        .unwrap()
        .split("\n  bug_red_linux:\n")
        .next()
        .unwrap();
    assert!(workflow.contains(
        "diff -u \"$RUNNER_TEMP/mutants-full-sorted.txt\" \"$RUNNER_TEMP/mutants-union-sorted.txt\""
    ));
    assert!(workflow.contains("for ((shard=0; shard<shard_total; shard++))"));
    assert!(job.contains("max-parallel: 8"));
    assert!(job.contains("CARGO_PROFILE_DEV_DEBUG: \"0\""));
    assert_eq!(job.matches("--shard \"$SHARD/$SHARD_TOTAL\"").count(), 2);
    assert_eq!(job.matches("--sharding round-robin").count(), 2);
    assert!(job.contains("--baseline=skip"));
    assert!(job.contains("--timeout 120"));
}

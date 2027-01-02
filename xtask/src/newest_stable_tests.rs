use super::*;

#[test]
fn the_newest_stable_ignores_candidate_nightly_and_malformed_tags() {
    let tags = [
        "v1.9.0",
        "v1.10.0",
        "candidate-1.11.0",
        "candidate-1.11.0-rc.2",
        "v1.11.0-rc.1",
        "v1.11.0-nightly.20261226",
        "v01.12.0",
        "v1.12",
        "v1.12.0.0",
        "1.12.0",
    ];
    for order in [tags.to_vec(), tags.into_iter().rev().collect()] {
        let listing = order
            .iter()
            .map(|tag| format!("abc refs/tags/{tag}\n"))
            .collect::<String>();
        assert_eq!(select(&listing).as_deref(), Some("1.10.0"));
    }
    assert_eq!(select(""), None);
    assert_eq!(select("abc refs/tags/candidate-1.2.0\n"), None);
}

#[test]
fn lookup_reads_annotated_remote_tags_and_reports_empty_and_failed_remotes() {
    let dir = fakes::TempDir::new("newest-stable");
    let root = dir.path();
    fakes::git::git(root, &["init", "--quiet"]);
    let remote = root.to_str().unwrap();
    assert_eq!(
        lookup(remote).unwrap_err(),
        format!("no stable release tag at {remote}")
    );
    fakes::git::git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "release",
        ],
    );
    fakes::git::git(root, &["tag", "candidate-1.2.0"]);
    assert_eq!(
        lookup(remote).unwrap_err(),
        format!("no stable release tag at {remote}")
    );
    fakes::git::git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "tag",
            "-a",
            "v1.1.1",
            "-m",
            "stable",
        ],
    );
    assert_eq!(lookup(remote).unwrap(), "1.1.1");
    let missing = root.join("missing");
    let error = lookup(missing.to_str().unwrap()).unwrap_err();
    assert!(error.contains("git ls-remote"), "{error}");
    assert!(!error.contains("no stable release tag"), "{error}");
}

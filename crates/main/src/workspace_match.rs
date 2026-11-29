use std::io;
use std::path::Path;

/// Whether two recorded workspace strings name the same workspace.
pub(super) fn recorded_workspace_matches(recorded: &str, expected: &str) -> bool {
    fn canonicalize_missing_tail(path: &Path) -> Option<std::path::PathBuf> {
        for ancestor in path.ancestors() {
            match std::fs::canonicalize(ancestor) {
                Ok(mut canonical) => {
                    canonical.push(path.strip_prefix(ancestor).ok()?);
                    return Some(canonical);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
        None
    }

    match (
        canonicalize_missing_tail(Path::new(recorded)),
        canonicalize_missing_tail(Path::new(expected)),
    ) {
        (Some(recorded), Some(expected)) => recorded == expected,
        _ => recorded == expected,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::recorded_workspace_matches;

    #[test]
    fn recorded_workspace_matches_compares_path_identity() {
        assert!(recorded_workspace_matches("/workspace", "/workspace"));
        assert!(!recorded_workspace_matches("/workspace", "/other"));
    }

    #[test]
    fn recorded_workspace_matches_compares_paths_when_canonicalization_fails() {
        let invalid = "/workspace/\0invalid";
        assert!(recorded_workspace_matches(invalid, invalid));
        assert!(!recorded_workspace_matches(
            invalid,
            "/workspace/\0different"
        ));
    }

    #[test]
    fn recorded_workspace_matches_normalizes_missing_path_aliases() {
        use std::os::unix::fs::symlink;

        let temp = fakes::TempDir::new("main-resume-workspace-alias");
        let actual = temp.path().join("actual");
        std::fs::create_dir(&actual).unwrap();
        let alias = temp.path().join("alias");
        symlink(&actual, &alias).unwrap();
        let tail = Path::new("gone").join("workspace");
        let recorded = actual.join(&tail);
        let expected = alias.join(&tail);
        assert!(!recorded.exists());
        assert!(!expected.exists());
        assert!(recorded_workspace_matches(
            &recorded.to_string_lossy(),
            &expected.to_string_lossy()
        ));

        let other = temp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let distinct = other.join(tail);
        assert!(!recorded_workspace_matches(
            &recorded.to_string_lossy(),
            &distinct.to_string_lossy()
        ));
    }

    #[test]
    fn recorded_workspace_matches_normalizes_enotdir_under_symlinked_ancestors() {
        use std::os::unix::fs::symlink;

        let temp = fakes::TempDir::new("main-resume-workspace-enotdir");
        let file = temp.path().join("regular-file");
        std::fs::write(&file, b"file").unwrap();
        let alias = temp.path().join("alias");
        symlink(&file, &alias).unwrap();

        let expected = file.join("missing-workspace");
        let recorded = alias.join("missing-workspace");
        assert!(!expected.exists());
        assert!(!recorded.exists());
        assert!(!recorded_workspace_matches(
            &recorded.to_string_lossy(),
            &expected.to_string_lossy()
        ));
    }
}

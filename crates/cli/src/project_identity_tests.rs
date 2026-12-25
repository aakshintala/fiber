//! Tests for the identity path [`crate::identified_project_of`] gives to
//! record (`docs/state.md`, "Projects").

#![allow(clippy::unwrap_used, reason = "a failure is the test's")]

use std::fs;
use std::path::{Path, PathBuf};

use crate::identified_project_of;

fn recorded(home: &Path, workspace: &Path) -> Option<PathBuf> {
    identified_project_of(home, workspace).unwrap().0
}

#[test]
fn a_git_repository_records_its_shared_directory() {
    let home = fakes::TempDir::new("fiber-identity-home");
    let repo = fakes::TempDir::new("fiber-identity-repo");
    fakes::git::git(repo.path(), &["init", "--quiet"]);
    let shared = repo.path().join(".git").canonicalize().unwrap();
    assert_eq!(recorded(home.path(), repo.path()), Some(shared));
}

#[test]
fn a_directory_outside_git_records_itself() {
    let home = fakes::TempDir::new("fiber-identity-home");
    let plain = fakes::TempDir::new("fiber-identity-plain");
    let itself = plain.path().canonicalize().unwrap();
    assert_eq!(recorded(home.path(), plain.path()), Some(itself));
}

#[test]
fn a_directory_named_dot_git_outside_git_records_nothing() {
    let home = fakes::TempDir::new("fiber-identity-home");
    let outer = fakes::TempDir::new("fiber-identity-outer");
    let dot_git = outer.path().join(".git");
    fs::create_dir(&dot_git).unwrap();
    assert_eq!(recorded(home.path(), &dot_git), None);
}

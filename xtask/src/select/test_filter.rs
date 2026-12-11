//! Compiler-index filters for changed test files (`bug-filter`).

use std::collections::BTreeSet;

use super::{Members, owner};
use crate::rules::RustFile;
use crate::test_index::TestIndex;

/// Whether `rel`, a path relative to its crate, is a test file for the
/// source-size and timeout rules.
pub(crate) fn is_test_file(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name == "tests.rs" || name.ends_with("_tests.rs") || rel.starts_with("tests/")
}

/// The test files among `files` that a plain nextest run never builds:
/// those of a `[[test]]` target declaring `test = false`.
pub(crate) fn test_files(
    files: &[String],
    members: &Members,
    sources: &[RustFile],
) -> Result<Vec<String>, String> {
    let mut test_files = Vec::new();
    for path in files {
        let Some(package) = owner(path, members) else {
            continue;
        };
        let Some(member) = members.get(package) else {
            continue;
        };
        let rel = path.get(member.dir.len() + 1..).unwrap_or_default();
        if member.unrun_tests.iter().any(|unrun| unrun == path) {
            continue;
        }
        if rel.starts_with("tests/") {
            test_files.push(path.clone());
        } else if let Some(source) = sources.iter().find(|source| source.path == *path)
            && super::changed_tests::has_test_functions(&source.source)
                .map_err(|error| format!("{path}: {error}"))?
        {
            test_files.push(path.clone());
        }
    }
    Ok(test_files)
}

pub(crate) fn unrun_test_files(files: &[String], members: &Members) -> Vec<String> {
    files
        .iter()
        .filter(|path| {
            owner(path, members)
                .and_then(|name| members.get(name))
                .is_some_and(|member| member.unrun_tests.contains(path))
        })
        .cloned()
        .collect()
}

/// The nextest filter selecting the changed test files, using their
/// compiler-reported binaries and test names, the packages it runs in, and
/// the changed test files this platform compiles no test of. Each such file
/// is dropped from the filter and named, in input order
/// (`docs/ci.md`, "On every pull request that changes code").
pub(crate) fn test_filter(
    files: &[String],
    members: &Members,
    sources: &[RustFile],
    index: &TestIndex,
) -> Result<(String, Vec<String>, Vec<String>), String> {
    let mut tests = Vec::new();
    let mut seen = BTreeSet::new();
    let mut packages = BTreeSet::new();
    let mut dropped = Vec::new();
    for path in test_files(files, members, sources)? {
        let selected = if index.binaries_for(&path).is_empty() {
            // The runner did not compile this source file, as with a
            // platform-gated target.
            Vec::new()
        } else {
            super::tests_in_files(std::slice::from_ref(&path), members, sources, index)?
        };
        if selected.is_empty() {
            // A file whose source declares no test function, as with a
            // helper shared by test binaries, contributes no filter term
            // and needs no naming. A file that declares test functions the
            // compiler index maps to no tests is compiled out here.
            let helper = sources
                .iter()
                .find(|source| source.path == *path)
                .is_some_and(|source| {
                    matches!(
                        super::changed_tests::has_test_functions(&source.source),
                        Ok(false)
                    )
                });
            if !helper {
                dropped.push(path);
            }
            continue;
        }
        for test in selected {
            packages.insert(test.package.clone());
            if seen.insert(test.clone()) {
                tests.push(test);
            }
        }
    }
    Ok((
        super::filter(&tests),
        packages.into_iter().collect(),
        dropped,
    ))
}

/// The compiler-indexed tests in each changed production module, with no
/// tests from sibling modules in the same test binary.
pub(crate) fn module_tests(
    files: &[String],
    members: &Members,
    index: &TestIndex,
) -> Vec<super::changed_tests::TestRef> {
    let mut selected = Vec::new();
    for path in files {
        let Some(package) = owner(path, members) else {
            continue;
        };
        let Some(member) = members.get(package) else {
            continue;
        };
        let Some(module) = source_module(path, &member.dir) else {
            continue;
        };
        for binary in index.binaries_for(path) {
            for test in &binary.tests {
                if in_module(&test.name, &module) {
                    selected.push(test.clone());
                }
            }
        }
    }
    selected
}

fn in_module(test: &str, module: &str) -> bool {
    if module.is_empty() {
        !test.contains("::") || test.starts_with("tests::")
    } else {
        test.starts_with(&format!("{module}::"))
    }
}

/// The module path for a conventional Rust source under `<crate>/src`.
/// Files outside that tree are test targets or build scripts, not modules
/// whose production-module tests this local selector should infer.
fn source_module(path: &str, crate_dir: &str) -> Option<String> {
    let relative = path.strip_prefix(&format!("{crate_dir}/src/"))?;
    let target_module = if let Some(bin_source) = relative.strip_prefix("bin/") {
        let Some((target, source)) = bin_source.split_once('/') else {
            return Some(String::new());
        };
        if source == "main.rs" || source == "mod.rs" {
            return Some(String::new());
        }
        let nested = file_module(source)?;
        if nested.is_empty() {
            target.to_owned()
        } else {
            format!("{target}::{nested}")
        }
    } else {
        file_module(relative)?
    };
    Some(target_module)
}

fn file_module(relative: &str) -> Option<String> {
    let without_extension = relative.strip_suffix(".rs")?;
    let module = if without_extension == "lib" || without_extension == "main" {
        ""
    } else if let Some(parent) = relative.strip_suffix("/mod.rs") {
        parent
    } else if without_extension == "mod" {
        ""
    } else {
        without_extension
    };
    Some(
        module
            .split('/')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("::"),
    )
}

/// Tests selected by a rules-by-path diff: changed production modules plus
/// the test functions touched by the diff hunks.
pub(crate) fn rules_test_filter(
    files: &[String],
    diff: &str,
    members: &Members,
    sources: &[RustFile],
    index: &TestIndex,
) -> Result<Vec<(String, String)>, String> {
    let mut tests = module_tests(files, members, index);
    tests.extend(super::changed_tests::changed_tests(
        diff, members, sources, index,
    )?);
    let mut by_package =
        std::collections::BTreeMap::<String, BTreeSet<super::changed_tests::TestRef>>::new();
    for test in tests {
        by_package
            .entry(test.package.clone())
            .or_default()
            .insert(test);
    }
    Ok(by_package
        .into_iter()
        .map(|(package, tests)| {
            (
                package,
                super::filter(&tests.into_iter().collect::<Vec<_>>()),
            )
        })
        .collect())
}

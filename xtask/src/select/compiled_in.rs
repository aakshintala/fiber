//! The source-derived compiled-in mapping and the package-reader list
//! (`docs/ci.md`, "Selection"), and the checks that keep each against the
//! sources.

use std::collections::BTreeSet;
use std::path::Path;

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use super::{Members, is_docs_file, string_literal};
use crate::rules::RustFile;

/// Crates whose tests read a first-party package under `providers/` or
/// `extensions/` (`docs/ci.md`, "Selection"); sorted. Checked against the
/// sources by `package_reader_mismatches`.
pub(super) const PACKAGE_READERS: &[&str] = &["cli", "config", "extensions", "main", "xtask"];

fn include_path(stream: TokenStream) -> Option<String> {
    let mut tokens = stream.into_iter();
    let TokenTree::Literal(lit) = tokens.next()? else {
        return None;
    };
    if let Some(tree) = tokens.next() {
        let TokenTree::Punct(p) = tree else {
            return None;
        };
        if p.as_char() != ',' || tokens.next().is_some() {
            return None;
        }
    }
    string_literal(&lit.to_string())
}

/// The file a `#[path = "..."]` attribute names, when `stream` is exactly
/// that attribute's body. Every other group, including doc comments
/// (`#[doc = "..."]`), falls through to the plain walk.
fn path_literal(stream: TokenStream) -> Option<String> {
    let mut tokens = stream.into_iter();
    let TokenTree::Ident(name) = tokens.next()? else {
        return None;
    };
    if name != "path" {
        return None;
    }
    let TokenTree::Punct(equals) = tokens.next()? else {
        return None;
    };
    if equals.as_char() != '=' {
        return None;
    }
    let TokenTree::Literal(lit) = tokens.next()? else {
        return None;
    };
    if tokens.next().is_some() {
        return None;
    }
    Some(lit.to_string())
}

fn include_literals(source: &str) -> Result<(Vec<String>, bool), proc_macro2::LexError> {
    fn walk(stream: TokenStream, out: &mut Vec<String>, unresolvable: &mut bool) {
        let mut tokens = stream.into_iter();
        while let Some(tree) = tokens.next() {
            match tree {
                TokenTree::Ident(ident) if ident == "include_str" || ident == "include_bytes" => {
                    if let Some(TokenTree::Punct(p)) = tokens.next()
                        && p.as_char() == '!'
                        && let Some(TokenTree::Group(group)) = tokens.next()
                    {
                        match include_path(group.stream()) {
                            Some(path) => out.push(path),
                            None => *unresolvable = true,
                        }
                    }
                }
                TokenTree::Group(group) => {
                    // A `#[path]` attribute reads its target like an
                    // include: only a bracket group holding exactly the
                    // attribute counts, never a larger expression.
                    if group.delimiter() == Delimiter::Bracket
                        && let Some(lit) = path_literal(group.stream())
                        && let Some(path) = string_literal(&lit)
                    {
                        out.push(path);
                    }
                    walk(group.stream(), out, unresolvable)
                }
                TokenTree::Ident(_) | TokenTree::Punct(_) | TokenTree::Literal(_) => {}
            }
        }
    }
    let mut out = Vec::new();
    let mut unresolvable = false;
    walk(source.parse()?, &mut out, &mut unresolvable);
    Ok((out, unresolvable))
}

/// Every `(path, krate)` row the sources compile in: each `include_str!`
/// or `include_bytes!` string literal, and each `#[path]` module file,
/// that names a Markdown file anywhere or any file outside its own crate
/// (`docs/ci.md`, "Selection"). Sorted and de-duplicated. Fails with one
/// line per include whose argument is not a string literal and per source
/// that does not tokenise, so the gate reports every unresolvable source.
pub(crate) fn compiled_in_rows(
    files: &[RustFile],
    members: &Members,
) -> Result<BTreeSet<(String, String)>, Vec<String>> {
    let mut found = BTreeSet::new();
    let mut failures = Vec::new();
    for f in files {
        let (literals, unresolvable) = match include_literals(&f.source) {
            Ok(parsed) => parsed,
            Err(e) => {
                failures.push(format!("{}: does not tokenise as Rust: {e}", f.path));
                continue;
            }
        };
        if unresolvable {
            failures.push(format!(
                "{}: include_str! argument is not a string literal; the compiled-in check cannot resolve it",
                f.path
            ));
        }
        let dir = Path::new(&f.path).parent().unwrap_or(Path::new(""));
        let Some(member) = members.get(&f.krate) else {
            continue;
        };
        for lit in literals {
            let target = crate::docs::join(dir, &lit)
                .to_string_lossy()
                .replace('\\', "/");
            let inside = target
                .strip_prefix(&member.dir)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
            if is_docs_file(&target) || !inside {
                found.insert((target, f.krate.clone()));
            }
        }
    }
    if failures.is_empty() {
        Ok(found)
    } else {
        Err(failures)
    }
}

/// Whether Rust `source` reads a first-party package: its tokens hold
/// `CARGO_MANIFEST_DIR` and a string literal one of whose `/`-separated
/// segments is exactly `providers` or `extensions`. Literals only, never
/// comments: proc-macro2 tokenises, so comments never appear as tokens.
/// Over-detects (for example `"crates/extensions"` counts), which only
/// adds a crate to the list, so it fails safe.
fn reads_package(source: &str) -> Result<bool, proc_macro2::LexError> {
    fn walk(stream: TokenStream, manifest: &mut bool, package: &mut bool) {
        for tree in stream {
            match tree {
                TokenTree::Literal(lit) => {
                    if let Some(text) = string_literal(&lit.to_string()) {
                        if text == "CARGO_MANIFEST_DIR" {
                            *manifest = true;
                        } else if text
                            .split('/')
                            .any(|segment| segment == "providers" || segment == "extensions")
                        {
                            *package = true;
                        }
                    }
                }
                TokenTree::Group(group) => walk(group.stream(), manifest, package),
                TokenTree::Ident(_) | TokenTree::Punct(_) => {}
            }
        }
    }
    let mut manifest = false;
    let mut package = false;
    walk(source.parse()?, &mut manifest, &mut package);
    Ok(manifest && package)
}

/// Failures where the package-reader list and the sources disagree, one
/// line each; empty when they agree. A Rust file in a workspace member
/// reads a first-party package when `reads_package` says so, `xtask`
/// included: its drift test reads the committed packages. Err on a file
/// that does not tokenise.
pub(crate) fn package_reader_mismatches(
    files: &[RustFile],
    members: &Members,
) -> Result<Vec<String>, String> {
    let mut found = BTreeSet::new();
    for f in files {
        if !members.contains_key(&f.krate) {
            continue;
        }
        if reads_package(&f.source)
            .map_err(|e| format!("{}: does not tokenise as Rust: {e}", f.path))?
        {
            found.insert(f.krate.clone());
        }
    }
    let listed: BTreeSet<String> = PACKAGE_READERS
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    let mut failures: Vec<String> = found
        .difference(&listed)
        .map(|krate| {
            format!(
                "{krate}: its sources read a first-party package, but the package-reader list does not list it"
            )
        })
        .collect();
    failures.extend(listed.difference(&found).map(|krate| {
        format!("{krate}: listed as reading a first-party package, but no source reads one")
    }));
    Ok(failures)
}

#[cfg(test)]
#[path = "compiled_in_tests.rs"]
mod tests;

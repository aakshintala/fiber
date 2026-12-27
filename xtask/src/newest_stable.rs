//! Stable version lookup for the candidate smoke (`docs/ci.md`, "Candidate runs").

use std::path::Path;

pub(crate) fn run(args: &[String]) -> Result<bool, String> {
    let [flag, remote] = args else {
        return Err("usage: cargo xtask newest-stable --remote <url-or-path>".into());
    };
    if flag != "--remote" {
        return Err("usage: cargo xtask newest-stable --remote <url-or-path>".into());
    }
    println!("{}", lookup(remote)?);
    Ok(true)
}

fn lookup(remote: &str) -> Result<String, String> {
    let output = crate::site::git(Path::new("."), &["ls-remote", "--tags", "--refs", remote])?;
    select(&String::from_utf8_lossy(&output))
        .ok_or_else(|| format!("no stable release tag at {remote}"))
}

fn select(listing: &str) -> Option<String> {
    let tags = listing
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1)?.strip_prefix("refs/tags/"))
        .collect::<Vec<_>>()
        .join("\n");
    crate::site::select(&tags)
        .0
        .map(|tag| tag.trim_start_matches('v').to_owned())
}

#[cfg(test)]
#[path = "newest_stable_tests.rs"]
mod tests;

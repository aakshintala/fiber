//! Refuse debug-only clock controls in the release artifacts, including
//! stripped binaries. Search bytes rather than relying on symbol tables.

use std::fs;

pub(crate) fn run(files: &[String]) -> Result<bool, String> {
    if files.is_empty() {
        return Err("release-switch requires at least one binary file".into());
    }
    for file in files {
        let bytes = fs::read(file).map_err(|error| format!("{file}: {error}"))?;
        if bytes
            .windows(b"FIBER_TEST_CLOCK".len())
            .any(|part| part == b"FIBER_TEST_CLOCK")
        {
            return Err(format!(
                "{file}: contains debug-only FIBER_TEST_CLOCK switch"
            ));
        }
    }
    Ok(true)
}

#[cfg(test)]
#[path = "release_switch_tests.rs"]
mod tests;

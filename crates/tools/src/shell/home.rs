//! The home spellings the credential deny resolves (`docs/tools.md`,
//! "Shell", "Effects"): an unquoted `~` or `~/`, and `$HOME`, `${HOME}`,
//! `$FIBER_HOME` and `${FIBER_HOME}`, unquoted or in double quotes, each at
//! the start of a word. The expansion is only ever for the deny: the call
//! still declares `executes`.

use std::ffi::OsString;
use std::path::Path;

use super::classify::{Outcome, outcome};

/// The names whose values the deny resolves.
pub(super) const HOME: &str = "HOME";
pub(super) const FIBER_HOME: &str = "FIBER_HOME";

/// The values the shell runs with. A name that is unset or not UTF-8
/// resolves nothing; an empty value expands to nothing, as in the shell.
pub(super) struct Home {
    home: Option<String>,
    fiber_home: Option<String>,
}

impl Home {
    pub(super) fn new(home: Option<OsString>, fiber_home: Option<OsString>) -> Home {
        let usable = |value: Option<OsString>| value.and_then(|value| value.into_string().ok());
        Home {
            home: usable(home),
            fiber_home: usable(fiber_home),
        }
    }

    /// The value of an expansion spelled exactly `text`.
    fn exact(&self, text: &str) -> Option<&str> {
        match text {
            "$HOME" | "${HOME}" => self.home.as_deref(),
            "$FIBER_HOME" | "${FIBER_HOME}" => self.fiber_home.as_deref(),
            _ => None,
        }
    }

    /// The value of an unquoted expansion spelled exactly `text`, or nothing
    /// when the shell would split or glob it into something else.
    pub(super) fn unquoted(&self, text: &str) -> Option<&str> {
        self.exact(text).filter(|value| {
            !value
                .chars()
                .any(|ch| ch.is_whitespace() || matches!(ch, '*' | '?' | '['))
        })
    }

    /// The value and the rest of the text of a double-quoted string that
    /// starts with one of the expansions.
    pub(super) fn quoted<'a>(&self, inner: &'a str) -> Option<(&str, &'a str)> {
        for spelling in ["${HOME}", "${FIBER_HOME}", "$HOME", "$FIBER_HOME"] {
            let Some(rest) = inner.strip_prefix(spelling) else {
                continue;
            };
            // `$HOMEX` names another variable.
            if !spelling.ends_with('}')
                && rest.starts_with(|ch: char| ch.is_ascii_alphanumeric() || ch == '_')
            {
                return None;
            }
            return self.exact(spelling).map(|value| (value, rest));
        }
        None
    }

    /// The word `~`, or `~/` and plain characters, with `~` replaced.
    pub(super) fn tilde(&self, word: &str) -> Option<String> {
        let rest = word.strip_prefix('~')?;
        if !(rest.is_empty() || rest.starts_with('/') && rest.chars().all(super::syntax::is_plain))
        {
            return None;
        }
        self.home.as_deref().map(|home| format!("{home}{rest}"))
    }
}

/// Whether the shell removes this word: an unquoted expansion, alone, of an
/// empty value. A quoted one, and `~`, stay as an empty word.
pub(super) fn removed(raw: &str, cooked: &str) -> bool {
    cooked.is_empty() && matches!(raw, "$HOME" | "${HOME}" | "$FIBER_HOME" | "${FIBER_HOME}")
}

/// The paths only the credential deny reads for `command`: those it would
/// declare as a read with its home spellings written out, and none when it
/// would still not be a read.
pub(super) fn deny_paths(
    command: &str,
    workspace: &Path,
    workdir: &Path,
    configured: &[(String, Vec<String>)],
    home: &Home,
) -> Vec<String> {
    let Some(script) = super::syntax::parse_with(command, Some(home)) else {
        return Vec::new();
    };
    match outcome(&script, workspace, workdir, configured) {
        Outcome::Reads(paths) | Outcome::Network(paths) => paths,
        Outcome::Executes => Vec::new(),
    }
}

#[cfg(test)]
#[path = "home_tests.rs"]
mod tests;

//! The skills the model may load (`docs/tools.md`, "Skills"), as the
//! session's maintained set holds them. `loop` implements it; `main`
//! injects it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The skills the model may load (`docs/tools.md`, "Skills"), as the
/// session's maintained set holds them. `loop` implements it; `main`
/// injects it.
pub trait Skills: Send + Sync {
    /// The `SKILL.md` discovery opened for the skill the listing holds under
    /// `name` now, lossless. `None` when the listing holds no such name.
    fn file(&self, name: &str) -> Option<PathBuf>;
    /// Reads `file` now. Its header must parse, carry `name`, and allow
    /// model invocation. Returns the body.
    fn body(&self, name: &str, file: &Path) -> Result<String, SkillRead>;
}

/// Checks source skills before import (`docs/configuration.md`,
/// "Importing"): it maps each directory discovery already read to the
/// `SKILL.md` path it logged, and validates each read skill's header with the
/// shared loader rule. `loop` implements both checks; `main` injects them;
/// `config` consumes them and never parses a header itself.
pub trait PersonalSourceCheck: Send + Sync {
    /// Maps each directory in `dirs` discovery would already read to the
    /// `SKILL.md` path it logged; absent entries are not already read.
    fn check(&self, dirs: &[PathBuf]) -> BTreeMap<PathBuf, PathBuf>;

    /// Whether `text` has a valid skill header under the shared loader rule.
    /// Defaults to true for callers that only check already-read sources.
    fn has_valid_skill_header(&self, _text: &str) -> bool {
        true
    }
}

impl<F> PersonalSourceCheck for F
where
    F: Fn(&[PathBuf]) -> BTreeMap<PathBuf, PathBuf> + Send + Sync,
{
    fn check(&self, dirs: &[PathBuf]) -> BTreeMap<PathBuf, PathBuf> {
        self(dirs)
    }
}

/// Why `body` failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillRead {
    /// The read failed; the message names the path.
    Io(String),
    /// The header does not parse, names another skill, or disables model
    /// invocation.
    Invalid,
}

#[cfg(test)]
#[path = "skills_tests.rs"]
mod tests;

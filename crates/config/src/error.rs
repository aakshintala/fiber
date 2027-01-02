//! What can go wrong reading or writing configuration, and each case's code
//! (`docs/errors.md`). No message ever holds a value from a file, so a secret
//! pasted into the wrong place does not reach an error.

use std::io;
use std::path::PathBuf;

use contract::ErrorCode;

/// A failure of the `config` crate.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A file is not valid JSON.
    #[error("{} is not valid JSON (line {line}, column {column}). Fix the file and try again.", file.display())]
    Json {
        /// The file.
        file: PathBuf,
        /// Where the parser stopped.
        line: usize,
        /// Where the parser stopped.
        column: usize,
    },
    /// A key holds a value of the wrong type.
    #[error("{source_name}: `{key}` must be {expected}.")]
    WrongType {
        /// The file, or `-c` for the command line.
        source_name: String,
        /// The dotted key.
        key: String,
        /// What it must be.
        expected: String,
    },
    /// A file could not be read or written.
    #[error("{}: {source}", file.display())]
    Io {
        /// The file.
        file: PathBuf,
        /// Why.
        source: io::Error,
    },
    /// Directory sync failed after a write's rename; the new file is in place.
    #[error("{}: {source}", file.display())]
    Unsynced {
        /// The file already replaced.
        file: PathBuf,
        /// Why syncing failed.
        source: io::Error,
    },
    /// `FIBER_HOME` is empty or relative, or no home directory is known.
    #[error("{0}")]
    FiberHome(&'static str),
    /// A `-c` argument that is not `key=value`, or a key that is not a dotted
    /// path.
    #[error(
        "`{arg}` is not a dotted key and a value, as in `-c compaction.tokens=200000`. Run `fiber --help` for usage."
    )]
    Override {
        /// The argument as given, up to any `=`.
        arg: String,
    },
    /// A `fiber config set` key that may not be written to the layer's file:
    /// unknown, or a layer the key may not be set in.
    #[error("`{key}` cannot be set in {}: {why}.", file.display())]
    Refused {
        /// The key as typed.
        key: String,
        /// The file it would have written.
        file: PathBuf,
        /// Why, never a value.
        why: &'static str,
    },
    /// A role's `credential` written to a file whose role has no `model`: a
    /// file's role object needs its own `model`, whatever other layers set.
    #[error("`{key}` cannot be set in {}: set `{role}.model` in the same file first.", file.display())]
    RoleNeedsModel {
        /// The key as typed.
        key: String,
        /// The role's key, such as `roles.rev`.
        role: String,
        /// The file it would have written.
        file: PathBuf,
    },
    /// `keys."<action>"` written for an action the terminal does not have.
    #[error(
        "`keys.{action}`: Fiber has no action `{action}`. The key map, `/?` in a session, lists every action."
    )]
    UnknownAction {
        /// The id as typed.
        action: String,
    },
    /// A repository file, or a credential, that is a symbolic link or not a
    /// regular file or directory.
    #[error("{} is a symbolic link or not a regular file, so Fiber does not read it.", file.display())]
    NotPlain {
        /// The path.
        file: PathBuf,
    },
    /// A project key that is not one file name.
    #[error("`{key}` is not a project key: it must be one file name in projects/.")]
    ProjectKey {
        /// The key.
        key: String,
    },
    /// A file that is JSON but does not have the shape its kind of file needs.
    #[error(
        "{} does not fit {expected}{missing} (line {line}, column {column}). Fix the file and try again.",
        file.display(),
        missing = missing.as_ref().map(|field| format!(": it is missing the field `{field}`")).unwrap_or_default()
    )]
    Shape {
        /// The file.
        file: PathBuf,
        /// Where the value that does not fit ends.
        line: usize,
        /// Where the value that does not fit ends.
        column: usize,
        /// What kind of file it should be.
        expected: &'static str,
        /// The required field the file leaves out, when that is the fault.
        /// Only a field's name, never a value.
        missing: Option<String>,
    },
    /// No key for a provider.
    #[error("No credential for `{provider}`: {why}.{advice}", advice = Self::login_sentence(provider, login_advice))]
    CredentialMissing {
        /// The provider.
        provider: String,
        /// Where Fiber looked, never a value.
        why: String,
        /// Whether the sentence advises `fiber login`: set where the
        /// provider reads the key `fiber login` stores, or its data
        /// declares `login`.
        login_advice: bool,
    },
    /// A stored credential exists but cannot be used.
    #[error(
        "The stored credential for `{provider}` cannot be used: {why}.{advice}",
        advice = Self::login_sentence(provider, login_advice)
    )]
    CredentialFailed {
        /// The provider.
        provider: String,
        /// Why it cannot be used, never a value.
        why: String,
        /// Whether the sentence advises `fiber login`: set where the
        /// provider reads the key `fiber login` stores, or its data
        /// declares `login`.
        login_advice: bool,
    },
    /// One file, or `-c`, that sets a key of an extension under both its
    /// short and its full name (`docs/configuration.md`, "Keys").
    #[error(
        "{source_name}: `{key}` is set under both the short and the full name of the extension; keep one."
    )]
    DuplicateExtension {
        /// The file, or `-c` for the command line.
        source_name: String,
        /// The dotted key, under the short name.
        key: String,
    },
    /// A secret's name that is not one file name.
    #[error("`{name}` is not a secret's name: it must be one file name in credentials/.")]
    SecretName {
        /// The name.
        name: String,
    },
    /// A theme name that fails the shared name rule.
    #[error("not a theme name")]
    BadThemeName,
    /// A theme file that could not be read; the text is the io error's.
    #[error("{0}")]
    ThemeRead(String),
}

impl ConfigError {
    /// The `fiber login` advice a credential sentence carries: the login
    /// command where `fiber login` can fix the credential, else nothing, so
    /// the sentence ends at the `why`'s period.
    fn login_sentence(provider: &str, login_advice: &bool) -> String {
        if *login_advice {
            format!(" Run `fiber login {provider}`.")
        } else {
            String::new()
        }
    }

    /// The stable code a caller switches on.
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Json { .. }
            | Self::WrongType { .. }
            | Self::NotPlain { .. }
            | Self::Shape { .. }
            | Self::DuplicateExtension { .. } => ErrorCode::ConfigInvalid,
            Self::CredentialMissing { .. } => ErrorCode::CredentialMissing,
            Self::CredentialFailed { .. } => ErrorCode::CredentialFailed,
            Self::Io { .. } | Self::Unsynced { .. } | Self::ThemeRead(..) => ErrorCode::IoFailed,
            Self::FiberHome(_)
            | Self::Override { .. }
            | Self::Refused { .. }
            | Self::RoleNeedsModel { .. }
            | Self::UnknownAction { .. } => ErrorCode::Usage,
            Self::ProjectKey { .. } | Self::SecretName { .. } | Self::BadThemeName => {
                ErrorCode::InvalidArguments
            }
        }
    }
}

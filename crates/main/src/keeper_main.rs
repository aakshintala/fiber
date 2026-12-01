//! The dedicated keeper executable (`docs/tools.md`, "The keeper").

use std::process::ExitCode;
use std::sync::Arc;

#[allow(
    dead_code,
    reason = "the keeper child shares transport helpers with the session-side host; release LTO removes the unused host"
)]
#[path = "keeper.rs"]
mod keeper;
#[path = "keeper_child.rs"]
mod keeper_child;

fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let Some(_program) = args.next() else {
        return ExitCode::from(2);
    };
    let id = args.next().and_then(|argument| argument.into_string().ok());
    let has_extra = args.next().is_some();
    let id = match validate_args(id.as_deref(), has_extra) {
        Ok(id) => id,
        Err(code) => return code,
    };
    let clock: Arc<dyn contract::clock::Clock> = Arc::new(support::clock::System);
    ExitCode::from(u8::try_from(keeper_child::run(id.to_owned(), clock)).unwrap_or(1))
}

fn validate_args(id: Option<&str>, has_extra: bool) -> Result<&str, ExitCode> {
    if has_extra {
        return Err(ExitCode::from(2));
    }
    let Some(id) = id.filter(|id| valid_session_id(id)) else {
        return Err(ExitCode::from(2));
    };
    Ok(id)
}

fn valid_session_id(id: &str) -> bool {
    let Some(hex) = id.strip_prefix("s_") else {
        return false;
    };
    hex.len() == 16
        && hex
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::{ExitCode, validate_args};

    #[test]
    fn keeper_argv_validation_rejects_invalid_arguments_without_running_child() {
        for (id, has_extra) in [
            (None, false),
            (Some("0123456789abcdef"), false),
            (Some("s_0123456789abcde"), false),
            (Some("s_0123456789abcdef0"), false),
            (Some("s_0123456789abcdeg"), false),
            (Some("s_0123456789abcdef"), true),
        ] {
            assert_eq!(
                validate_args(id, has_extra),
                Err(ExitCode::from(2)),
                "id={id:?}, has_extra={has_extra}"
            );
        }
    }

    #[test]
    fn keeper_argv_validation_accepts_one_valid_session_id() {
        assert_eq!(
            validate_args(Some("s_0123456789abcdef"), false),
            Ok("s_0123456789abcdef")
        );
    }
}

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
#[path = "session_id.rs"]
mod session_id;

#[allow(
    clippy::print_stderr,
    reason = "prints the fiber-keeper usage sentence for invalid arguments"
)]
fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let Some(_program) = args.next() else {
        return invalid_args();
    };
    let id = args.next().and_then(|argument| argument.into_string().ok());
    let has_extra = args.next().is_some();
    let id = match validate_args(id.as_deref(), has_extra) {
        Ok(id) => id,
        Err(code) => {
            eprintln!("fiber-keeper: a session id is s_ followed by 16 lowercase hex digits");
            return code;
        }
    };
    let clock: Arc<dyn contract::clock::Clock> = Arc::new(support::clock::System);
    ExitCode::from(u8::try_from(keeper_child::run(id, clock)).unwrap_or(1))
}

#[allow(
    clippy::print_stderr,
    reason = "prints the fiber-keeper usage sentence for missing argv"
)]
fn invalid_args() -> ExitCode {
    eprintln!("fiber-keeper: a session id is s_ followed by 16 lowercase hex digits");
    ExitCode::from(2)
}

fn validate_args(id: Option<&str>, has_extra: bool) -> Result<String, ExitCode> {
    if has_extra {
        return Err(ExitCode::from(2));
    }
    session_id::parse(id.ok_or_else(|| ExitCode::from(2))?).map_err(|_| ExitCode::from(2))
}

#[cfg(test)]
mod tests {
    use super::{ExitCode, invalid_args, validate_args};

    #[test]
    fn invalid_args_returns_exit_code_2() {
        assert_eq!(invalid_args(), ExitCode::from(2));
    }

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
            assert_eq!(validate_args(id, has_extra), Err(ExitCode::from(2)));
        }
    }

    #[test]
    fn keeper_argv_validation_accepts_one_valid_session_id() {
        assert_eq!(
            validate_args(Some("s_0123456789abcdef"), false),
            Ok("s_0123456789abcdef".to_owned())
        );
    }
}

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
    let Some(id) = args.next().and_then(|argument| argument.into_string().ok()) else {
        return ExitCode::from(2);
    };
    if !valid_session_id(&id) || args.next().is_some() {
        return ExitCode::from(2);
    }
    let clock: Arc<dyn contract::clock::Clock> = Arc::new(support::clock::System);
    ExitCode::from(u8::try_from(keeper_child::run(id, clock)).unwrap_or(1))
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

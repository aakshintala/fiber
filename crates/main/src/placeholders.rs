//! The placeholder lookup one session fills its hosts from
//! (`docs/invocation.md`, "A session's environment"): built once beside
//! the startup snapshot, before `add_session`, and shared across discovery,
//! filling and the background refresh.

#[cfg(test)]
#[path = "placeholders_tests.rs"]
mod tests;

/// Whether this process is a session the hub started: it carries
/// `hub::HUB_SESSION_MARKER`.
fn hub_session() -> bool {
    std::env::var_os(hub::HUB_SESSION_MARKER).is_some()
}

/// Whose environment an absent placeholder variable is read from, for the
/// wording of its notice: the hub's for a hub-spawned session, else the
/// caller's, as an in-process `fiber ask` reads (`docs/errors.md`,
/// "`model_unconfigured` remedies").
pub(crate) fn environment() -> extensions::Environment {
    if hub_session() {
        extensions::Environment::Hub
    } else {
        extensions::Environment::Caller
    }
}

/// The lookup `routing::lua_providers::add_lua` fills placeholders from:
/// the session process's own environment, with no hub query
/// (`docs/invocation.md`, "A session's environment"). A hub-spawned
/// session's process holds the hub's fixed startup snapshot
/// (`hub::HUB_SESSION_MARKER`), so a `fiber hub refresh` between spawn and
/// here does not move its placeholders. An in-process `fiber ask` reads its
/// caller's environment, as the docs and the notice both say, even when a
/// running hub holds different values.
pub(crate) fn lookup() -> Box<dyn Fn(&str) -> Option<String>> {
    Box::new(|name: &str| std::env::var(name).ok())
}

//! The session's extensions as a door reaches them
//! (`docs/extensions.md`, "Commands and screens").

use super::{SessionExtensions, notice};
use contract::ErrorCode;
use std::sync::Arc;
use support::lock;

impl contract::extension::ExtensionDoor for SessionExtensions {
    fn command(
        &self,
        id: &contract::CommandId,
        name: &str,
        text: &str,
    ) -> Result<Box<dyn FnOnce() + Send>, contract::inbox::Rejection> {
        let admitted = self.commands.admit_with(id, name, text)?;
        let queued = Arc::clone(admitted.wait());
        let lua = Arc::clone(admitted.lua());
        let extension = admitted.extension().to_owned();
        let command = name.to_owned();
        // One waiter thread per admitted command waits for the call's end;
        // an `Err` gives a `notice` naming the extension through the
        // extension's late-bound emitter.
        std::thread::Builder::new()
            .name(format!("command {name}"))
            .spawn(move || {
                if let Err(e) = queued.wait() {
                    // A script's own error names the extension last, so a
                    // clipped row still shows the reason.
                    let reason = match e {
                        crate::Error::Lua { extension, message } => {
                            format!("{message} ({extension})")
                        }
                        other => other.to_string(),
                    };
                    lua.emit(contract::events::Event::Notice(notice(
                        ErrorCode::ExtensionFailed,
                        format!("Command `{command}` failed: {reason}"),
                        Some(&extension),
                    )));
                }
            })
            .map_err(|e| contract::inbox::Rejection {
                code: ErrorCode::IoFailed,
                message: format!("cannot start a thread: {e}"),
            })?;
        let release = Arc::clone(admitted.wait());
        Ok(Box::new(move || release.release()))
    }

    fn seal(&self) {
        lock(&self.emitter).take();
        #[cfg(test)]
        self.at_late(super::LatePoint::Cleared);
        for extension in self.attached_vms() {
            extension.seal();
        }
    }

    fn reply(
        &self,
        mut reply: contract::commands::Reply,
        mut ack: contract::inbox::Ack,
    ) -> Option<(contract::commands::Reply, contract::inbox::Ack)> {
        // In load order: the extension holding the request takes it.
        for extension in &self.lua {
            (reply, ack) = extension.answer(reply, ack)?;
        }
        Some((reply, ack))
    }
}

impl SessionExtensions {
    /// Every session VM, including one started later, logs in through `browser`
    /// while the live `attended` reader returns true.
    pub fn browse_with(
        &self,
        browser: Arc<dyn crate::Browser>,
        attended: Arc<dyn Fn() -> bool + Send + Sync>,
    ) {
        self.browser.set(browser, attended);
    }

    /// Sets whether a client can answer an extension's `host.ask`.
    pub fn answerable(&self, yes: bool) {
        for extension in &self.lua {
            extension.set_answerable(yes);
        }
    }
}

#[cfg(test)]
#[path = "door_tests.rs"]
mod tests;

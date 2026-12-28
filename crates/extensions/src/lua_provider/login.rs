//! Running one provider's `credential()` login (`docs/model-routing.md`,
//! "Logging in"): what `fiber login` runs for a provider whose data marks
//! it as a browser login, and nothing else.

use std::sync::{Arc, Mutex};

use serde_json::{Map, Value};

use crate::lua::CredentialFor;
use crate::oauth::LoginSlot;
use crate::{Error, LuaProvider};

/// How the person logs in: a browser, or a device code they type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginMethod {
    /// A browser, opened at the vendor's authorize URL.
    Browser,
    /// A device code, shown for the person to enter.
    Device,
}

/// A finished login: what to store, and the login's email for the label.
#[derive(Debug)]
pub struct LoggedIn {
    /// The stored value: the token, its expiry, the refresh token and the
    /// account id, as JSON.
    pub stored: StoredLogin,
    /// The login's email, when it revealed one.
    pub email: Option<String>,
}

/// A login's stored value. `Debug` prints no field: it holds the refresh
/// token (`docs/code-quality.md`, "Errors").
pub struct StoredLogin(Value);

impl StoredLogin {
    /// The stored value, as JSON.
    pub fn as_value(&self) -> &Value {
        &self.0
    }
}

impl std::fmt::Debug for StoredLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StoredLogin(..)")
    }
}

impl LuaProvider {
    /// Runs `credential()` as a login for the stored credential `credential`,
    /// passing the `--as` label when one was given and whether the person
    /// chose the browser or a device code, and returns what to store and
    /// the login's email (`docs/model-routing.md`, "Logging in").
    /// `host.oauth.refresh` holds no file during the call: what its function
    /// returns is kept in a slot this reads after the flow, never under a
    /// label lock (a login never holds the label's lock while Lua runs).
    pub fn login(
        self: &Arc<Self>,
        credential: &str,
        label: Option<&str>,
        method: LoginMethod,
    ) -> Result<LoggedIn, Error> {
        if self.process.is_some() {
            // A process provider's login `credential()` runs behind the
            // session's runtime, carrying the slot as its scope: the
            // refresh under it fills the slot, never a file. The
            // arguments match what `provider_login` builds for Lua.
            let slot: LoginSlot = Arc::new(Mutex::new(None));
            let login = match method {
                LoginMethod::Browser => "browser",
                LoginMethod::Device => "device",
            };
            let mut arg = Map::from_iter([
                (
                    "credential".to_owned(),
                    Value::String(credential.to_owned()),
                ),
                ("login".to_owned(), Value::String(login.to_owned())),
            ]);
            if let Some(label) = label {
                arg.insert("label".to_owned(), Value::String(label.to_owned()));
            }
            let inner: Result<LoggedIn, Error> = (|| {
                let returned = self.call(
                    "credential",
                    Value::Object(arg),
                    Some(CredentialFor::Login(Arc::clone(&slot))),
                )?;
                self.finish_login(&returned, &slot)
            })();
            return inner.map_err(Self::refresh_error);
        }
        self.extension.ensure_provider(&self.name)?;
        let slot: LoginSlot = Arc::new(Mutex::new(None));
        let inner: Result<LoggedIn, Error> = (|| {
            let returned = self.extension.provider_login(
                &self.name,
                credential,
                label,
                method,
                Arc::clone(&slot),
            )?;
            self.finish_login(&returned, &slot)
        })();
        inner.map_err(Self::refresh_error)
    }

    /// Finishes a login from what `credential()` returned and what its
    /// refresh stored: the stored value comes from the slot the login's
    /// refresh filled, never from the return: until its `held:write` ran,
    /// `credential()` stored nothing. The login's email rides the return,
    /// for `fiber login` alone; every other call ignores it
    /// (`docs/model-routing.md`, "Logging in").
    fn finish_login(&self, returned: &Value, slot: &LoginSlot) -> Result<LoggedIn, Error> {
        let stored = super::lock(slot).clone().ok_or_else(|| {
            self.bad_return(
                "credential",
                "credential() stored nothing during a login".into(),
            )
        })?;
        self.check_token(&stored)?;
        let email = match returned.get("email") {
            Some(Value::String(email)) if !email.is_empty() => Some(email.clone()),
            // An empty address names no label, so it is no email.
            None | Some(Value::Null) | Some(Value::String(_)) => None,
            _ => {
                return Err(self.bad_return("credential", "`email` is not a string".into()));
            }
        };
        Ok(LoggedIn {
            stored: StoredLogin(stored),
            email,
        })
    }

    /// How long a login waits: the declared `credential()` timeout. `None`
    /// for a process provider or when the registration cannot be read.
    pub fn login_timeout(&self) -> Option<std::time::Duration> {
        if self.process.is_some() {
            return None;
        }
        self.extension.ensure_provider(&self.name).ok()?;
        self.extension.provider_timeout(&self.name, "credential")
    }

    /// Stops this provider's extension: a call waiting in it returns an
    /// error, a later call fails without running, and a parked
    /// `host.oauth.callback` closes its listener. Idempotent.
    pub fn stop(&self) {
        if let Some(process) = &self.process {
            drop(
                process
                    .owner
                    .finish(std::time::Duration::ZERO, &support::cancel::Token::new()),
            );
        }
        self.extension.dispose();
    }
}

#[cfg(test)]
#[path = "login_tests.rs"]
mod tests;

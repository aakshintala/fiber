//! A Lua provider's models and credential in a session
//! (`docs/model-routing.md`, "Model discovery", "Signing a request" and
//! "Keys, tokens and OAuth"): merging each registered provider's `models()`
//! into the installed providers, and sending `credential()`'s token on every
//! request through the signing seam.

use std::sync::Arc;

use config::{Config, ProviderData, Secret};
use contract::events::Notice;
use contract::shapes::Failure;
use contract::signing::{self, Signer};
use extensions::{CredentialPair, LuaProvider, Providers, SessionExtensions};
use provider::LoginAdvice;
use provider::redact::Secrets;

use crate::failure;

/// The key a model's requests carry, or nothing when a Lua `credential()`
/// supplies the token, which rides the signing seam instead; and what signs
/// each request, `Some` when the provider registered `credential` or `sign`.
pub type KeyAndSigner = (Option<Secret>, Option<Arc<dyn Signer>>);

/// What a session reaches one provider with: the key or signer
/// [`session_credential`] gave, and the Lua provider that signs its
/// requests and looks up its costs, if one registered it.
#[derive(Clone)]
pub struct Access {
    /// The read key, or nothing when a Lua `credential()` supplies the token.
    pub key: Option<Secret>,
    /// What signs each request.
    pub signer: Option<Arc<dyn Signer>>,
    /// The Lua provider that signs requests and looks up costs, if one
    /// registered this provider.
    pub lua: Option<Arc<LuaProvider>>,
}

impl Access {
    /// The access a read `credential` and the provider's `lua` give.
    pub fn new(lua: Option<&Arc<LuaProvider>>, (key, signer): KeyAndSigner) -> Self {
        Self {
            key,
            signer,
            lua: lua.cloned(),
        }
    }
}

/// What `add_lua` returns: every model as `(provider, id)` pairs, and
/// the discovery and placeholder notices for the session's startup lines.
pub type AddedLua = (Vec<(String, String)>, Vec<Notice>);

/// A provider-model composition stage reported by [`add_lua_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Lua providers' models have been added.
    LuaAdded,
    /// The caller's catalog hook has run.
    CatalogApplied,
    /// Account-specific host placeholders have been filled.
    PlaceholdersFilled,
}

impl Stage {
    /// The stable stage name written in startup diagnostics.
    pub fn name(self) -> &'static str {
        match self {
            Self::LuaAdded => "lua_add",
            Self::CatalogApplied => "catalog_apply",
            Self::PlaceholdersFilled => "placeholder_fill",
        }
    }
}

/// Merges every Lua provider's models into `providers`
/// (`docs/model-routing.md`, "Model discovery"): with no cached copy
/// `models()` runs synchronously once at startup for a provider with a
/// credential, never on a request; a stale cached list refreshes in the
/// background, once across the processes sharing a Fiber home. Background
/// threads are detached; the cache write is atomic, so an interrupted
/// refresh leaves the old copy. A refresh never touches `providers`, so a
/// running session's tool definitions never change. Then fills per-account
/// host placeholders, so a session chooses from filled URLs.
///
/// Returns every model of every provider as `(provider, id)` pairs, taken
/// after `add_lua` and before placeholders are filled, so a model left out
/// with `model_unconfigured` still counts toward ambiguity, alongside the
/// discovery and placeholder notices for the session's startup lines.
/// The caller builds `lookup` once — `main`'s `placeholders::lookup`, which
/// keeps the hub-spawned decision beside the startup snapshot — and shares
/// it across discovery, filling and the background refresh.
pub fn add_lua(
    extensions: &SessionExtensions,
    providers: &mut Providers,
    config: &Config,
    run: config::Runner<'_>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<AddedLua, Failure> {
    let mut notices = providers.add_session(extensions, config, run, lookup);
    let naming = providers.naming();
    let fill_notices = providers
        .fill_placeholders(config, lookup)
        .map_err(|e| failure(e.code(), e))?;
    notices.extend(fill_notices);
    let started = extensions::refresh_lists(
        &extensions
            .lua_providers()
            .iter()
            .map(|(_, provider)| Arc::clone(provider))
            .collect::<Vec<_>>(),
        providers,
        config,
        Some(config::refresh_after(config)),
        run,
        lookup,
    );
    let _detached = started;
    Ok((naming, notices))
}

/// As [`add_lua`], composing the installed models through
/// [`extensions::models_dev::compose`] and reporting each composition stage
/// through `on_stage`. Catalog notices are returned in the composition, not
/// in the startup notices, so the caller appends them once with its others.
pub fn add_lua_with(
    extensions: &SessionExtensions,
    mut providers: Providers,
    inputs: extensions::models_dev::ComposeInputs<'_>,
    run: config::Runner<'_>,
    on_stage: &mut dyn FnMut(Stage, &Providers, &[Notice]),
) -> Result<(AddedLua, extensions::models_dev::Composition), Failure> {
    let extensions::models_dev::ComposeInputs {
        home,
        config,
        max_age,
        now,
        lookup,
        fill,
    } = inputs;
    let mut notices = providers.add_session(extensions, config, run, lookup);
    let naming = providers.naming();
    on_stage(Stage::LuaAdded, &providers, &notices);
    let composition = extensions::models_dev::compose(
        providers,
        extensions::models_dev::ComposeInputs {
            home,
            config,
            max_age,
            now,
            lookup,
            fill,
        },
        Vec::new(),
        |providers, applied| {
            on_stage(Stage::CatalogApplied, providers, &applied.notices);
            Vec::new()
        },
    )
    .map_err(|error| failure(error.code(), error))?;
    on_stage(
        Stage::PlaceholdersFilled,
        &composition.providers,
        &composition.placeholder_notices,
    );
    notices.extend(composition.placeholder_notices.iter().cloned());
    // Detached: nothing joins them, and `fiber ask` does not wait on them
    // to exit.
    let started = extensions::refresh_lists(
        &extensions
            .lua_providers()
            .iter()
            .map(|(_, provider)| Arc::clone(provider))
            .collect::<Vec<_>>(),
        &composition.providers,
        config,
        Some(config::refresh_after(config)),
        run,
        lookup,
    );
    let _detached = started;
    Ok(((naming, notices), composition))
}

/// The session's key and signer for `provider`, whose Lua provider is
/// `lua`: no key when it registered `credential`, so no key file is
/// needed, else the key `key` reads. The
/// token is read once, so a failing `credential()` fails here with its
/// code: before any session line for a session, and into the loop for a
/// reviewer (`docs/permissions.md`, "How it runs").
pub fn session_credential(
    lua: Option<&Arc<LuaProvider>>,
    provider: &ProviderData,
    label: &str,
    key: impl FnOnce() -> Result<Secret, Failure>,
) -> Result<KeyAndSigner, Failure> {
    let pair = CredentialPair::for_provider(provider, label);
    let key = match lua {
        Some(lua)
            if lua
                .registers("credential")
                .map_err(|e| failure(e.code(), e))? =>
        {
            lua.credential_token(&pair)
                .map(|_| ())
                .map_err(|e| credential_failure(provider, e))?;
            None
        }
        _ => Some(key()?),
    };
    Ok((key, signer(lua, pair)?))
}

/// The startup failure for `provider`'s `credential()` call failing.
pub fn credential_failure(provider: &ProviderData, error: signing::Error) -> Failure {
    provider::Error::Sign(error).failure(
        &provider.name,
        login_advice(true, provider),
        &Secrets::default(),
    )
}

/// Whether `provider`'s credential sentences advise `fiber login`, given
/// whether its Lua registers `credential`: not when it does and its data
/// declares no `login`, since `fiber login` then stores a key nothing reads
/// (`docs/errors.md`, "The shape").
pub fn login_advice(credential: bool, provider: &ProviderData) -> LoginAdvice {
    if credential && provider.credential_from.login().is_none() {
        LoginAdvice::Omitted
    } else {
        LoginAdvice::Advised
    }
}

/// Signs `lua`'s requests; `Some` when it registered `credential` or `sign`.
pub(crate) fn signer(
    lua: Option<&Arc<LuaProvider>>,
    pair: CredentialPair,
) -> Result<Option<Arc<dyn Signer>>, Failure> {
    match lua {
        Some(lua) => lua.signer(pair).map_err(|e| failure(e.code(), e)),
        None => Ok(None),
    }
}

#[cfg(test)]
#[path = "lua_providers_tests.rs"]
mod tests;

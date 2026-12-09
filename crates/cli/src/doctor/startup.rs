//! Data-only startup: the ordered blocker checks `fiber doctor` runs
//! without loading Lua, connecting, or running a credential command.
//! The order is the session's (`parts_in`): configuration, extensions,
//! the model choice and its checks, the selected key, then the required
//! `mcp.servers` entries. It records every blocking line in that order.

use std::path::Path;

use config::{
    Config, ConfigError, CredentialFrom, CredentialLabelSources, Origin, Presence, ProviderData,
    ScriptRead, Sources, mcp_servers, read_script, read_secret,
};
use contract::ErrorCode;
use contract::feedback::{
    DoctorCredential, DoctorCredentialSource, DoctorExtensionSecret, DoctorExtensionSecretStatus,
    DoctorModel, DoctorProvider, DoctorReadiness,
};
use contract::shapes::Failure;
use extensions::{Model, Providers, is_enabled};

use super::files::clean;

#[cfg(test)]
#[path = "startup_tests.rs"]
mod tests;

/// Why the report's exit is 1: the session's code for the same cause, its
/// line, and whether it annotates a fresh session's matching failure.
pub(crate) struct Blocker {
    /// The session's code for the same cause.
    pub code: ErrorCode,
    /// The report line, cleaned.
    pub line: String,
    /// A key error (Ruling 4) or the selected label's error (Ruling 5):
    /// the only blockers `with_fix` annotates with.
    pub key: bool,
}

/// The report's middle: the model, providers, permissions and MCP lines,
/// the first blocker, and the loaded configuration and providers.
pub(crate) struct Startup {
    /// The legacy text projection, retained only for startup unit tests.
    #[cfg(test)]
    pub lines: Vec<String>,
    /// The first blocker, if any.
    pub blocker: Option<Blocker>,
    /// Every startup blocker, in its check order.
    pub blockers: Vec<String>,
    /// The selected model and provider credential.
    pub model: DoctorModel,
    /// Installed providers and their credential labels.
    pub providers: Vec<DoctorProvider>,
    /// Missing or unreadable extension secrets.
    pub extensions: Vec<DoctorExtensionSecret>,
    /// The permission mode, when configuration loaded.
    pub permissions: Option<String>,
    /// The MCP server count, when configuration loaded.
    pub mcp_servers: Option<usize>,
    /// The configuration and extension notices for stderr.
    pub notices: Vec<contract::events::Notice>,
}

impl Startup {
    /// A blocker before the checked groups is the sole blocking line.
    fn blocked(line: String, code: ErrorCode) -> Self {
        Self::failed(
            Blocker {
                code,
                line: line.clone(),
                key: false,
            },
            Vec::new(),
        )
    }

    /// A failure before the checked groups carries its blocker and notices.
    fn failed(blocker: Blocker, notices: Vec<contract::events::Notice>) -> Self {
        let line = blocker.line.clone();
        Startup {
            #[cfg(test)]
            lines: vec![line.clone()],
            blocker: Some(blocker),
            blockers: vec![line],
            model: DoctorModel {
                name: None,
                provider: None,
                credential: None,
            },
            providers: Vec::new(),
            extensions: Vec::new(),
            permissions: None,
            mcp_servers: None,
            notices,
        }
    }
}

/// Loads the configuration, extensions and model choice and checks each
/// blocker in the session's order, reading no key but the selected label's
/// (only to test whether it is blank), running no command and starting
/// nothing.
pub(crate) fn startup(
    home: &Path,
    workspace: &Path,
    overrides: &[String],
    env: &dyn Fn(&str) -> Option<String>,
    has_userinfo: &dyn Fn(&str) -> bool,
    now: std::time::SystemTime,
) -> Startup {
    // A `FIBER_HOME` too long for a session socket stops every session
    // regardless of configuration, so it is the first blocker.
    // `support::mint("s_")` is always the longest session-id form (`s_`
    // plus 16 hex), so a home it passes binds every session id.
    if let Err(failure) =
        doors::check_socket_path(home, &support::mint("s_")).map_err(Failure::from)
    {
        let line = clean(&failure.message);
        return Startup::blocked(line, failure.code);
    }
    let project = match crate::project_key_of(workspace) {
        Ok(project) => project,
        Err(error) => {
            let code = error.code();
            let line = configuration_line(&error.to_string(), code.clone());
            return Startup::blocked(line, code);
        }
    };
    let config = match Config::load(Sources {
        home: home.to_owned(),
        workspace: workspace.to_owned(),
        project,
        overrides: overrides.to_vec(),
    }) {
        Ok(config) => config,
        Err(error) => {
            let line = configuration_line(&error.to_string(), error.code());
            return Startup::blocked(line, error.code());
        }
    };
    let mut notices: Vec<contract::events::Notice> = config.notices().to_vec();
    // The unfiltered inventory is display only; the enabled path below
    // decides the blockers, as the session starts from it. Both loads
    // read the same disabled provider data and secrets, so a malformed
    // provider file fails either one the same way.
    let inventory = Providers::load(home);
    let enabled = match Providers::load_enabled(home, &config) {
        Ok((providers, loaded)) => {
            notices.extend(loaded);
            providers
        }
        Err(error) => {
            let blocker = extension_blocker(&error);
            return Startup::failed(blocker, notices);
        }
    };
    let resolver_base = enabled.clone();
    let composition = match extensions::models_dev::compose(
        enabled,
        extensions::models_dev::ComposeInputs {
            home,
            config: &config,
            max_age: Some(config::refresh_after(&config)),
            now,
            lookup: env,
            fill: extensions::models_dev::PlaceholderFill::Grouped,
        },
        Vec::new(),
        |providers, _| {
            providers.retain_credentialed(&config);
            Vec::new()
        },
    ) {
        Ok(composition) => composition,
        Err(error) => {
            let blocker = extension_blocker(&error);
            return Startup::failed(blocker, notices);
        }
    };
    let extensions::models_dev::Composition {
        applied,
        refresh_notices,
        before_fill_notices,
        placeholder_notices,
        unconfigured,
        ..
    } = composition;
    notices.extend(refresh_notices);
    notices.extend(applied.notices);
    notices.extend(before_fill_notices);
    notices.extend(placeholder_notices);
    notices.extend(
        unconfigured
            .iter()
            .filter_map(|group| group.notice(&|_| true)),
    );
    let resolver = match extensions::models_dev::compose(
        resolver_base,
        extensions::models_dev::ComposeInputs {
            home,
            config: &config,
            max_age: Some(config::refresh_after(&config)),
            now,
            lookup: env,
            fill: extensions::models_dev::PlaceholderFill::Individual,
        },
        Vec::new(),
        |_, _| Vec::new(),
    ) {
        Ok(composition) => composition,
        Err(error) => {
            let blocker = extension_blocker(&error);
            return Startup::failed(blocker, notices);
        }
    };
    let mut providers = resolver.providers;
    if let Some((serde_json::Value::String(typed), _)) = config.get("model", None) {
        providers.add_scripted(&typed);
    }
    let display: &Providers = match &inventory {
        Ok((providers, _)) => providers,
        Err(_) => &providers,
    };
    let mut checked = Checked {
        lines: Vec::new(),
        blocker: None,
        blockers: Vec::new(),
        chosen: None,
        selected_label: None,
        model: DoctorModel {
            name: None,
            provider: None,
            credential: None,
        },
        providers: Vec::new(),
        permissions: None,
        mcp_servers: None,
        workspace,
        config: &config,
        inventory: display,
        enabled: &providers,
        env,
        has_userinfo,
    };
    if let Err(error) = &inventory {
        checked.lines.push(extension_blocker(error).line);
    }
    checked.model();
    checked.providers();
    checked.permissions();
    checked.mcp();
    if config::models_dev_enabled(&config) {
        checked.lines.extend(
            extensions::models_dev::match_counts(home, &providers)
                .iter()
                .filter_map(extensions::models_dev::MatchCount::warning_line)
                .map(|line| clean(&line)),
        );
    }
    let extensions = secrets(home, &config, display);
    Startup {
        #[cfg(test)]
        lines: checked.lines,
        blocker: checked.blocker,
        blockers: checked.blockers,
        model: checked.model,
        providers: checked.providers,
        extensions,
        permissions: checked.permissions,
        mcp_servers: checked.mcp_servers,
        notices,
    }
}

/// The configuration failure's line: the load error, plus the one fix
/// when the error names none. An unreadable file's error says only
/// that it cannot be read; an invalid file's error already says to fix
/// it and try again.
fn configuration_line(message: &str, code: ErrorCode) -> String {
    let message = clean(message);
    if code == ErrorCode::IoFailed {
        format!("configuration does not load: {message} Check that you can read that file.")
    } else {
        format!("configuration does not load: {message}")
    }
}

/// The extension load failure's line: the load error plus the one fix.
fn extension_blocker(error: &extensions::Error) -> Blocker {
    Blocker {
        code: error.code(),
        line: format!(
            "extensions do not load: {} Remove the extension it names with \
             `fiber extension remove <name>`, then install it again.",
            clean(&error.to_string())
        ),
        key: false,
    }
}

/// The model, providers, permissions and MCP lines with the first blocker.
struct Checked<'a> {
    lines: Vec<String>,
    blocker: Option<Blocker>,
    blockers: Vec<String>,
    /// The chosen model's provider, when the model resolved to one in data.
    chosen: Option<String>,
    selected_label: Option<String>,
    model: DoctorModel,
    providers: Vec<DoctorProvider>,
    permissions: Option<String>,
    mcp_servers: Option<usize>,
    workspace: &'a Path,
    config: &'a Config,
    inventory: &'a Providers,
    enabled: &'a Providers,
    env: &'a dyn Fn(&str) -> Option<String>,
    has_userinfo: &'a dyn Fn(&str) -> bool,
}

/// One label's row: its listed origin, or the selected label's missing
/// source, which is not an error.
enum Row {
    /// The origin `credential_origins` listed, possibly an error.
    Listed(Result<Origin, ConfigError>),
    /// The selected label has nothing stored or configured under it.
    Missing,
}

impl Checked<'_> {
    /// The configured model, or the `NoModel` line when none is chosen.
    fn typed(&self) -> Option<String> {
        self.config
            .get("model", None)
            .and_then(|(value, _)| value.as_str().map(str::to_owned))
    }

    /// The model line and its checks: the window, the `:level` suffix and
    /// the scripted script.
    fn model(&mut self) {
        let Some(typed) = self.typed() else {
            let line = clean(&extensions::Error::NoModel.to_string());
            self.block(line.clone(), ErrorCode::NoModel, false);
            self.lines.push(line);
            return;
        };
        let shown = clean(&typed);
        self.model.name = Some(shown.clone());
        match self.enabled.resolve(&typed) {
            Err(extensions::Error::ProviderMissing { provider })
                if self.enabled.could_register(&provider) =>
            {
                self.model.provider = Some(clean(&provider));
                // An enabled extension could register the provider once a
                // session runs its code: not checked, not a blocker. The
                // line prints here: the provider is absent from data, so
                // the label blocks below never list it.
                self.lines.push(format!("model: {shown}"));
                self.lines.push(format!(
                    "{}: registered by extension code, not checked",
                    clean(&provider)
                ));
            }
            Err(error) => {
                self.lines.push(format!("model: {shown}"));
                let line = clean(&error.to_string());
                self.block(line.clone(), error.code(), false);
                self.lines.push(line);
            }
            Ok(model) => {
                let provider = clean(&model.provider.name);
                self.chosen = Some(model.provider.name.clone());
                self.selected_label =
                    Some(self.config.credentials().credential_label(model.provider));
                self.model.provider = Some(provider.clone());
                self.lines
                    .push(format!("model: {shown} (provider {provider})"));
                self.window(&model);
                self.thinking(&model);
                self.script(&model);
            }
        }
    }

    /// The first blocker wins: each later check needs the earlier one.
    fn block(&mut self, line: String, code: ErrorCode, key: bool) {
        self.blockers.push(line.clone());
        if self.blocker.is_none() {
            self.blocker = Some(Blocker { code, line, key });
        }
    }

    /// The model must declare a positive context window. A model without
    /// one never reaches here: the load leaves it out, so resolving it is
    /// `UnknownModel`; this refusal is pinned through the shared function.
    fn window(&mut self, model: &Model<'_>) {
        if let Err(error) = extensions::context_window(model.model, &model.reference()) {
            let line = format!(
                "{} Run `fiber models` and set another with \
                 `fiber config set model <provider/model>`.",
                clean(&error.to_string())
            );
            self.block(line.clone(), ErrorCode::NoModel, false);
            self.lines.push(line);
        }
    }

    /// The `:level` suffix must name a level the model takes.
    fn thinking(&mut self, model: &Model<'_>) {
        let Some(level) = model.thinking else {
            return;
        };
        if let Some(message) = extensions::thinking_refusal(level, model.model, &model.reference())
        {
            let line = format!(
                "{} Drop the `:<level>` suffix from `model`, or use a level it lists.",
                clean(&message)
            );
            self.block(line.clone(), ErrorCode::InvalidArguments, false);
            self.lines.push(line);
        }
    }

    /// A scripted model's file must read. It is never parsed or run, and
    /// a file that is not regular is never waited on.
    fn script(&mut self, model: &Model<'_>) {
        if model.provider.name != "scripted" {
            return;
        }
        let path = self.workspace.join(&model.model.id);
        match read_script(&path) {
            Ok(ScriptRead::Readable | ScriptRead::NotChecked) => {}
            Err(error) => {
                // The `Io` case names the operating system's sentence, as the
                // session's script read does, so the report's first sentence
                // matches the session's failure line byte for byte.
                let mut why = error.to_string();
                if let ConfigError::Io { source, .. } = &error {
                    why = source.to_string();
                }
                let line = format!(
                    "The script `{}` could not be read: {why}. Check that path, \
                     resolved against the workspace, and that you can read the file.",
                    clean(&path.display().to_string())
                );
                self.block(line.clone(), ErrorCode::IoFailed, false);
                self.lines.push(line);
            }
        }
    }

    /// Every installed provider's label block, with the selected key's
    /// check on the chosen model's provider alone.
    fn providers(&mut self) {
        let names: Vec<String> = self.inventory.names().map(str::to_owned).collect();
        for name in names {
            let Some(data) = self.inventory.get(&name) else {
                continue;
            };
            self.lines.push(format!("{}:", clean(&name)));
            let selected = self.config.credentials().credential_label(data);
            let chosen = self.chosen.as_deref() == Some(name.as_str());
            if let CredentialFrom::Function(reads) = &data.credential_from {
                // This provider reads credentials in extension code, which
                // doctor does not run.
                let description = clean(&label_source(reads, &selected));
                let credential = DoctorCredential {
                    label: clean(&selected),
                    source: DoctorCredentialSource::Extension {
                        description: description.clone(),
                    },
                    readiness: DoctorReadiness::NotChecked,
                };
                self.lines.push(format!(
                    "  * {}  {}, read by credential() (not checked)",
                    clean(&selected),
                    description,
                ));
                self.providers.push(DoctorProvider {
                    name: clean(&name),
                    readiness: DoctorReadiness::NotChecked,
                    credentials: vec![credential],
                    is_default: chosen,
                });
                continue;
            }
            let mut rows: Vec<(String, Row)> = self
                .config
                .credentials()
                .credential_origins(data)
                .into_iter()
                .map(|(label, origin)| (label, Row::Listed(origin)))
                .collect();
            if rows.iter().all(|(label, _)| label != &selected) {
                // The selected label has nothing under it: the mark still
                // shows, with no source.
                rows.push((selected.clone(), Row::Missing));
            }
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            let width = rows.iter().map(|(label, _)| label.len()).max().unwrap_or(0);
            let mut credentials = Vec::new();
            for (label, row) in &rows {
                let mark = if label == &selected { "*" } else { " " };
                let (origin, note, credential) =
                    self.label_row(data, &selected, label, row, chosen);
                self.lines.push(format!(
                    "  {mark} {label:<width$}  {origin}{note}",
                    label = clean(label),
                    origin = clean(&origin),
                ));
                credentials.push(credential);
            }
            if chosen
                && let Some(blocker) = self.blocker.as_ref()
                && blocker.key
            {
                self.lines.push(blocker.line.clone());
            }
            let readiness = credentials
                .iter()
                .map(|credential| credential.readiness)
                .min()
                .unwrap_or(DoctorReadiness::Missing);
            self.providers.push(DoctorProvider {
                name: clean(&name),
                readiness,
                credentials,
                is_default: chosen,
            });
        }
        if let Some(selected) = self.selected_label.as_deref() {
            self.model.credential = self
                .providers
                .iter()
                .find(|provider| provider.is_default)
                .and_then(|provider| {
                    provider
                        .credentials
                        .iter()
                        .find(|credential| credential.label == selected)
                })
                .cloned();
        }
        self.providers.sort_by(|left, right| {
            right
                .is_default
                .cmp(&left.is_default)
                .then_with(|| left.readiness.cmp(&right.readiness))
                .then_with(|| left.name.cmp(&right.name))
        });
    }

    /// One label's origin text and presence. Only the selected label of the
    /// default model's provider uses the same empty-key check as startup.
    fn label_row(
        &mut self,
        data: &ProviderData,
        selected: &str,
        label: &str,
        row: &Row,
        chosen: bool,
    ) -> (String, &'static str, DoctorCredential) {
        let mut credential = credential_record(data, label, row, self.env);
        let origin = credential_source_text(&credential.source);
        if !chosen || label != selected {
            return (origin, "", credential);
        }
        match self
            .config
            .credentials()
            .key_presence(data, label, self.env)
        {
            Ok(Presence::Present) => {
                credential.readiness = DoctorReadiness::Found;
                (origin, "", credential)
            }
            Ok(Presence::Absent) => {
                credential.readiness = DoctorReadiness::Missing;
                self.block(
                    missing_line(&data.name, label),
                    ErrorCode::CredentialMissing,
                    true,
                );
                (origin, " (no key)", credential)
            }
            Ok(Presence::Empty) => {
                credential.readiness = DoctorReadiness::Missing;
                // Labels permit newlines and terminal escapes; every
                // interpolation is cleaned, so one line stays one line.
                let shown = clean(label);
                self.block(
                    format!(
                        "the stored key for {} under {shown} is empty: run `fiber logout \
                         {0} --as {shown}`, then `fiber login {0} --as {shown}`.",
                        clean(&data.name)
                    ),
                    ErrorCode::CredentialFailed,
                    true,
                );
                (origin, " (empty)", credential)
            }
            Ok(Presence::Unchecked) => {
                credential.readiness = DoctorReadiness::NotChecked;
                (origin, " (not run)", credential)
            }
            Err(error) => {
                let code = error.code();
                let line = key_error_line(&data.name, label, &error);
                credential.readiness = DoctorReadiness::Missing;
                credential.source = DoctorCredentialSource::Unreadable {
                    reason: clean(&error.to_string()),
                };
                self.block(line, code, true);
                (origin, "", credential)
            }
        }
    }

    /// The constant permission line.
    fn permissions(&mut self) {
        self.permissions = Some("auto".to_owned());
        self.lines.push("permissions: auto".to_owned());
    }

    /// The MCP count and the first required refusal, if any.
    fn mcp(&mut self) {
        let count = match self.config.get("mcp.servers", None) {
            Some((serde_json::Value::Object(servers), _)) => servers.len(),
            _ => 0,
        };
        self.mcp_servers = Some(count);
        self.lines.push(format!("MCP servers: {count}"));
        if let Err(refusal) = mcp_servers(self.config, self.has_userinfo) {
            let line = clean(&refusal.message());
            self.block(line.clone(), ErrorCode::ConfigInvalid, false);
            self.lines.push(line);
        }
    }
}

/// One credential label with source presence, without reading the key value.
fn credential_record(
    data: &ProviderData,
    label: &str,
    row: &Row,
    env: &dyn Fn(&str) -> Option<String>,
) -> DoctorCredential {
    let (source, readiness) = match row {
        Row::Listed(Ok(Origin::Stored)) => {
            let stored = data.credential_name.as_deref().unwrap_or(&data.name);
            (
                DoctorCredentialSource::Stored {
                    path: clean(&format!("credentials/{stored}/{label}")),
                },
                DoctorReadiness::Found,
            )
        }
        Row::Listed(Ok(Origin::Env(name))) => (
            DoctorCredentialSource::Environment { name: clean(name) },
            if env(name).is_some_and(|value| !value.is_empty()) {
                DoctorReadiness::Found
            } else {
                DoctorReadiness::Missing
            },
        ),
        Row::Listed(Ok(Origin::File(path))) => (
            DoctorCredentialSource::File {
                path: clean(&path.display().to_string()),
            },
            if std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
                DoctorReadiness::Found
            } else {
                DoctorReadiness::Missing
            },
        ),
        Row::Listed(Ok(Origin::Command(program))) => (
            DoctorCredentialSource::Command {
                program: clean(program),
            },
            DoctorReadiness::NotChecked,
        ),
        Row::Listed(Err(error)) => (
            DoctorCredentialSource::Unreadable {
                reason: clean(&error.to_string()),
            },
            DoctorReadiness::Missing,
        ),
        Row::Missing => (DoctorCredentialSource::Missing, DoctorReadiness::Missing),
    };
    DoctorCredential {
        label: clean(label),
        source,
        readiness,
    }
}

/// The credential source as plain text, used by the CLI projection.
fn credential_source_text(source: &DoctorCredentialSource) -> String {
    match source {
        DoctorCredentialSource::Stored { path } => format!("stored in {path}"),
        DoctorCredentialSource::Environment { name } => format!("environment variable {name}"),
        DoctorCredentialSource::File { path } => format!("file {path}"),
        DoctorCredentialSource::Command { program } => format!("command {program} (not run)"),
        DoctorCredentialSource::Extension { description } => {
            format!("read by credential() (not checked): {description}")
        }
        DoctorCredentialSource::Missing => "nothing stored or configured".to_owned(),
        DoctorCredentialSource::Unreadable { reason } => format!("cannot be read: {reason}"),
    }
}

/// Each secret an enabled extension declares that is not stored, with
/// the login that stores it. A missing secret is information, never a
/// blocker, and neither line changes the exit code. A name that is also
/// an installed provider's is skipped, as `fiber login` skips it.
fn secrets(home: &Path, config: &Config, inventory: &Providers) -> Vec<DoctorExtensionSecret> {
    let mut secrets = Vec::new();
    for (extension, name) in inventory.declared_secrets() {
        if !is_enabled(config, extension) {
            continue;
        }
        if inventory.get(name).is_some() {
            continue;
        }
        let shown = (clean(extension), clean(name));
        match read_secret(home, name) {
            Ok(Some(_)) => {}
            Ok(None) => {
                let login = format!("fiber login {}", shown.1);
                secrets.push(DoctorExtensionSecret {
                    extension: shown.0,
                    name: shown.1,
                    status: DoctorExtensionSecretStatus::Missing { login },
                });
            }
            Err(error) => {
                let reason = clean(&error.to_string());
                secrets.push(DoctorExtensionSecret {
                    extension: shown.0,
                    name: shown.1,
                    status: DoctorExtensionSecretStatus::Unreadable { reason },
                });
            }
        }
    }
    secrets
}

/// What `label` reads for a provider whose `credential()` reads nothing
/// stored: its `default` source, or the thing a label names, such as
/// `AWS profile work`.
fn label_source(reads: &CredentialLabelSources, label: &str) -> String {
    if label == "default" {
        reads.default.clone()
    } else {
        format!("{} {label}", reads.names)
    }
}

/// The missing-key line: the plain default wording, or the `--as` one.
fn missing_line(provider: &str, label: &str) -> String {
    let provider = clean(provider);
    if label == "default" {
        format!("no key for {provider}: run `fiber login {provider}`")
    } else {
        format!(
            "no key for {provider} under {}: run `fiber login {provider} --as {}`",
            clean(label),
            clean(label)
        )
    }
}

/// The selected label's read error: the invalid label, the unusable
/// stored path, or the unreadable key, each with its fix.
fn key_error_line(provider: &str, label: &str, error: &ConfigError) -> String {
    let provider = clean(provider);
    let label = clean(label);
    let login = if label == "default" {
        format!("`fiber login {provider}`")
    } else {
        format!("`fiber login {provider} --as {label}`")
    };
    match error {
        ConfigError::SecretName { .. } => format!(
            "the credential label {label} for {provider} is not a valid label: set another \
             with `fiber config set providers.\"{provider}\".credential {label}`"
        ),
        ConfigError::NotPlain { .. } => format!(
            "the stored key for {provider} under {label} cannot be used: {} Remove that \
             path, then run {login}.",
            clean(&error.to_string())
        ),
        ConfigError::Json { .. }
        | ConfigError::WrongType { .. }
        | ConfigError::Io { .. }
        | ConfigError::Unsynced { .. }
        | ConfigError::FiberHome(_)
        | ConfigError::Override { .. }
        | ConfigError::Refused { .. }
        | ConfigError::ProjectKey { .. }
        | ConfigError::Shape { .. }
        | ConfigError::CredentialMissing { .. }
        | ConfigError::CredentialFailed { .. }
        | ConfigError::DuplicateExtension { .. }
        | ConfigError::BadThemeName
        | ConfigError::ThemeRead(_) => format!(
            "the key for {provider} under {label} cannot be read: {} Check that you can \
             read that file, or run {login}.",
            clean(&error.to_string())
        ),
    }
}

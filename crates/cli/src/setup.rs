//! `fiber setup`: one guided run through the install questions
//! (`docs/user/install.md`, "Installing Fiber"): each answered step runs its command
//! as the flags do, and each unanswered step names its command. On a
//! terminal the five questions are asked in the documented order with the
//! current answers preselected; without one only the flags apply.

use std::ffi::OsString;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use config::{Config, ImportSource, ProviderData};
use contract::clock::Clock;
use contract::files::PathLock;
use extensions::{Providers, SessionExtensions};
use serde_json::Value;

use crate::model_lists::model_lists_apart;
use crate::{CliError, ModelLists, ModelListsError, login_targets};

/// `fiber setup [provider...] [--model <model>] [--reviewer-model <provider/model>]
/// [--thinking <level>] [--import <source>...] [--completions <shell> | --no-completions]
/// [--hub | --no-hub]`: the install questions in one command.
#[derive(Debug, Default)]
pub struct SetupFlags {
    /// Providers to log in to, each as `fiber login <name>` does.
    pub provider: Vec<String>,
    /// The default model, written with
    /// `fiber setup --model <model> --thinking <level>`.
    pub model: Option<String>,
    /// The model that reviews calls, written verbatim to global `reviewer.model`.
    pub reviewer_model: Option<String>,
    /// Its thinking level, written with the default model.
    pub thinking: Option<String>,
    /// Sources whose configuration to import, each as `fiber import`
    /// does.
    pub import: Vec<ImportSource>,
    /// Whether to install shell completions, and for which shell.
    pub completions: Completions,
    /// Whether to register the hub as a login service.
    pub hub: Hub,
}

/// The `--completions <shell> | --no-completions` answer.
#[derive(Debug, Default)]
pub enum Completions {
    /// No `--completions` flag: ask on a terminal, skip without one.
    #[default]
    Unset,
    /// Install completions for the shell, as `fiber completion` prints.
    Yes(String),
    /// Leave the startup files alone.
    No,
}

/// The `--hub | --no-hub` answer.
#[derive(Debug, Default)]
pub enum Hub {
    /// No `--hub` flag: ask on a terminal, skip without one.
    #[default]
    Unset,
    /// Register the hub as a login service.
    Yes,
    /// Leave the hub unregistered.
    No,
}

/// One installed provider row the first question offers, with its live
/// signed-in mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProviderOffer {
    /// The provider's name.
    pub(crate) name: String,
    /// Whether any label is stored for it.
    pub(crate) signed_in: bool,
}

/// One model reference the third question offers, with its thinking
/// levels by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelOffer {
    /// The `provider/model` reference.
    pub(crate) reference: String,
    /// Its thinking levels, in the provider data's order.
    pub(crate) levels: Vec<String>,
    /// Whether its provider's data recommends it.
    pub(crate) recommended: bool,
}

/// The installed providers as rows, in login-menu order with each live
/// signed-in mark; declared secrets are never offered.
pub(crate) fn provider_offers(
    home: &Path,
    providers: &Providers,
) -> Result<Vec<ProviderOffer>, CliError> {
    let workspace = std::env::current_dir().map_err(CliError::CurrentDirectory)?;
    let (_, project) = crate::project_of(home, &workspace)?;
    let config = Config::load(config::Sources {
        home: home.to_path_buf(),
        workspace,
        project,
        overrides: Vec::new(),
    })?;
    let env = |name: &str| std::env::var(name).ok();
    provider_offers_with_config(home, providers, &config, &env)
}

fn provider_offers_with_config(
    home: &Path,
    providers: &Providers,
    config: &Config,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<ProviderOffer>, CliError> {
    let mut offers = Vec::new();
    for target in login_targets(home)? {
        let name = match target {
            crate::login::LoginName::Provider(name) | crate::login::LoginName::Browser(name) => {
                name
            }
            crate::login::LoginName::Secret(_) => continue,
        };
        let Some(data) = providers.get(&name) else {
            continue;
        };
        offers.push(ProviderOffer {
            name,
            signed_in: config.credentials().has_credential(data, env),
        });
    }
    Ok(offers)
}

/// Whether setup or doctor should report a missing reviewer model: at
/// least one provider is signed in, and none has a reviewer source. Sources
/// follow the global, provider, then package order of `routing::reviewer::reference`.
pub(crate) fn reviewer_model_missing(
    home: &Path,
    providers: &Providers,
    config: &Config,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<bool, CliError> {
    let offers = provider_offers_with_config(home, providers, config, env)?;
    let mut signed_in = false;
    for offer in offers.iter().filter(|offer| offer.signed_in) {
        signed_in = true;
        if providers
            .get(&offer.name)
            .is_some_and(|provider| reviewer_reference(config, provider).is_some())
        {
            return Ok(false);
        }
    }
    Ok(signed_in)
}

fn reviewer_reference(config: &Config, provider: &ProviderData) -> Option<String> {
    if let Some(typed) = config
        .get("reviewer.model", None)
        .and_then(|(value, _)| value.as_str().map(str::to_owned))
    {
        return Some(typed);
    }
    let local = [
        "providers".to_owned(),
        provider.name.clone(),
        "reviewer_model".to_owned(),
    ];
    if let Some((value, _)) = config.get_segments(&local, None)
        && let Some(id) = value.as_str()
    {
        return Some(format!("{}/{}", provider.name, id));
    }
    provider
        .reviewer_model
        .as_ref()
        .map(|id| format!("{}/{}", provider.name, id))
}

/// The switched-on providers' model references, one group per provider in
/// provider-name order, each in its provider's model order. Presence does
/// not acquire credentials.
pub(crate) fn model_groups(providers: &Providers, config: &Config) -> Vec<Vec<ModelOffer>> {
    providers
        .switched_on(config)
        .filter_map(|name| {
            let data = providers.get(name)?;
            Some(
                data.models
                    .iter()
                    .map(|model| ModelOffer {
                        reference: format!("{}/{}", name, model.id),
                        levels: model
                            .thinking_levels
                            .iter()
                            .map(ToString::to_string)
                            .collect(),
                        recommended: data.recommended.contains(&model.id),
                    })
                    .collect(),
            )
        })
        .collect()
}

/// What the numbers of a model prompt name (`docs/model-routing.md`,
/// "Recommended models"): each provider's recommended models, or all of
/// its models when it recommends none or every one, then one `Other…` row
/// while any model waits behind it. Naming a model, or typing text that
/// matches some, reaches every model whether or not a row shows it. Setup
/// and the login reviewer prompt share it.
pub(crate) struct ModelList {
    /// Every model, the rows first and then the ones behind `Other…`.
    full: Vec<String>,
    /// The models the numbers name now, in order.
    shown: Vec<String>,
    /// Whether the `Other…` row follows `shown`.
    other: bool,
}

/// What an answer to a model prompt did.
pub(crate) enum Answer {
    /// It named this model.
    Picked(String),
    /// It changed the numbered rows: print them again.
    Listed,
    /// It named nothing the prompt offers.
    Unknown,
}

impl ModelList {
    /// The list over `groups`, one per provider in order, each in the
    /// provider's model order; `recommended` marks a model its provider
    /// recommends. `pinned` names a model that keeps its row once a
    /// provider's list splits, as the saved reviewer does.
    pub(crate) fn new(
        groups: Vec<Vec<String>>,
        recommended: impl Fn(&str) -> bool,
        pinned: Option<&str>,
    ) -> Self {
        let mut shown = Vec::new();
        let mut hidden = Vec::new();
        for group in groups {
            let splits = contract::provider::split_recommended(group.clone(), |id| recommended(id))
                .is_some();
            let rows = |id: &str| recommended(id) || (splits && pinned == Some(id));
            match contract::provider::split_recommended(group.clone(), |id| rows(id)) {
                Some((rows, rest)) => {
                    shown.extend(rows);
                    hidden.extend(rest);
                }
                None => shown.extend(group),
            }
        }
        let other = !hidden.is_empty();
        let mut full = shown.clone();
        full.extend(hidden);
        Self { full, shown, other }
    }

    /// The numbered rows, in order: the models, then `Other…` when it
    /// stands.
    pub(crate) fn rows(&self) -> impl Iterator<Item = &str> {
        self.shown
            .iter()
            .map(String::as_str)
            .chain(self.other.then_some(contract::provider::OTHER_ROW))
    }

    /// Takes one typed answer: a model's whole name, a row's number,
    /// `Other…` while it stands, else text matching part of a model's name
    /// without regard to case, which narrows the rows to those models.
    pub(crate) fn answer(&mut self, text: &str) -> Answer {
        if let Some(id) = self.full.iter().find(|id| *id == text) {
            return Answer::Picked(id.clone());
        }
        if let Ok(number) = text.parse::<usize>() {
            return match number.checked_sub(1) {
                Some(at) if at < self.shown.len() => self
                    .shown
                    .get(at)
                    .map_or(Answer::Unknown, |id| Answer::Picked(id.clone())),
                Some(at) if self.other && at == self.shown.len() => self.open(),
                _ => Answer::Unknown,
            };
        }
        let lower = text.to_lowercase();
        if self.other && matches!(lower.trim_end_matches('…'), "other") {
            return self.open();
        }
        let found: Vec<String> = self
            .full
            .iter()
            .filter(|id| id.to_lowercase().contains(&lower))
            .cloned()
            .collect();
        if found.is_empty() {
            return Answer::Unknown;
        }
        self.shown = found;
        self.other = false;
        Answer::Listed
    }

    /// Shows every model.
    fn open(&mut self) -> Answer {
        self.shown.clone_from(&self.full);
        self.other = false;
        Answer::Listed
    }
}

/// Whether the terminal import question offers `source`: its directory
/// exists and no completed receipt names it. A receipt that fails to
/// parse as JSON is no receipt: the offer stands.
pub(crate) fn import_offered(home_env: &Path, home: &Path, source: ImportSource) -> bool {
    config::source_home(home_env, source).is_dir() && !receipt_completed(home, source)
}

/// Whether Fiber home holds a completed receipt for `source`: the
/// documented file parses as JSON and its `source` names the source
/// (`docs/configuration.md`, "Importing").
pub(crate) fn receipt_completed(home: &Path, source: ImportSource) -> bool {
    let file = home.join(format!("import-{}.json", source.name()));
    let Ok(text) = std::fs::read_to_string(&file) else {
        return false;
    };
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|receipt| {
            receipt
                .get("source")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .is_some_and(|name| name == source.name())
}

/// The shell `$SHELL` names: zsh, bash or fish by its basename. Anything
/// else, and a missing `$SHELL`, is no shell: the completions question
/// has nothing to install into.
pub(crate) fn shell_from_env(var: &dyn Fn(&str) -> Option<OsString>) -> Option<String> {
    let shell = var("SHELL")?;
    let base = Path::new(&shell).file_name()?.to_str()?;
    let base = base.strip_prefix('-').unwrap_or(base);
    match base {
        "zsh" | "bash" | "fish" => Some(base.to_owned()),
        _ => None,
    }
}

/// Whether the startup file for `shell` already holds its completion
/// line: a missing or unreadable file holds nothing, so the question
/// asks again and the write reports an unreadable file.
pub(crate) fn completions_installed(home_env: &Path, shell: &str) -> bool {
    let Ok((file, line)) = startup_line(home_env, shell) else {
        return false;
    };
    std::fs::read_to_string(&file)
        .map(|previous| previous.lines().any(|held| held == line))
        .unwrap_or(false)
}

/// Runs the five setup steps in order against the process terminal. Each
/// answered step runs its command; each unanswered step prints its skipped
/// line on stderr. A failed step keeps the finished steps, runs no later
/// step, and exits non-zero naming the failed step.
pub fn setup(
    flags: &SetupFlags,
    check: &dyn contract::skills::PersonalSourceCheck,
    clock: Arc<dyn Clock>,
    locks: Arc<dyn PathLock>,
    run: config::Runner<'_>,
) -> i32 {
    crate::with_dirs_code(|home, workspace| {
        self::run(home, workspace, flags, check, &clock, &locks, run)
    })
}

/// The steps in their documented order, so a failure stops the later ones.
/// Without a terminal each step applies its flag, and each step no flag
/// answers prints its skip line: the same flag handling the terminal
/// questions share.
fn run(
    home: &Path,
    workspace: &Path,
    flags: &SetupFlags,
    check: &dyn contract::skills::PersonalSourceCheck,
    clock: &Arc<dyn Clock>,
    locks: &Arc<dyn PathLock>,
    run: config::Runner<'_>,
) -> Result<i32, CliError> {
    if let Some(model) = flags.model.as_deref() {
        let (_, project) = crate::project_of(home, workspace)?;
        let mut sink = io::sink();
        let _notices = crate::config::check_model(
            home,
            workspace,
            &project,
            model,
            &mut sink,
            clock.as_ref(),
        )?;
    }
    if let Some(thinking) = flags.thinking.as_deref() {
        if let Err(message) = thinking.parse::<contract::ThinkingLevel>() {
            writeln!(io::stderr(), "fiber: setup model failed: {message}")
                .map_err(CliError::StandardError)?;
            return Ok(1);
        }
        if flags.model.is_none()
            && !matches!(config::get_global(home, "model")?, Some(Value::String(_)))
        {
            writeln!(
                io::stderr(),
                "fiber: setup model failed: --thinking needs a model: pass --model <model> first"
            )
            .map_err(CliError::StandardError)?;
            return Ok(1);
        }
    }
    if io::stdin().is_terminal() {
        let mut stdin = io::stdin().lock();
        let mut err = io::stderr();
        run_terminal(
            home, workspace, flags, check, clock, locks, run, &mut stdin, &mut err,
        )
    } else {
        let mut err = io::stderr();
        let code = step_providers(home, None, flags, clock, None, &mut err)?;
        if code != 0 {
            return Ok(code);
        }
        let code = step_import(home, flags, check, clock, None, &mut err)?;
        if code != 0 {
            return Ok(code);
        }
        let code = step_model(home, None, flags, None, &mut err)?;
        if code != 0 {
            return Ok(code);
        }
        let code = step_completions(flags, None, &mut err)?;
        if code != 0 {
            return Ok(code);
        }
        let code = step_hub(home, flags, clock, None, &mut err)?;
        finish_setup(home, workspace, clock, code, &mut err)
    }
}

/// One cached model-list read serves the provider and model questions.
/// The notices of models left out for a missing per-account host
/// (`model_unconfigured`) are not printed: those models are out of the
/// model question, and a provider's login asks for the missing value.
/// Every other notice prints once on standard error, as `fiber models`
/// prints it (one line each), before the first question.
#[allow(
    clippy::too_many_arguments,
    reason = "one call of the terminal run: inputs, writers and the effects' context"
)]
fn run_terminal(
    home: &Path,
    workspace: &Path,
    flags: &SetupFlags,
    check: &dyn contract::skills::PersonalSourceCheck,
    clock: &Arc<dyn Clock>,
    locks: &Arc<dyn PathLock>,
    run: config::Runner<'_>,
    stdin: &mut dyn BufRead,
    err: &mut dyn Write,
) -> Result<i32, CliError> {
    let load = |config: &Config| {
        SessionExtensions::load(home, config, Arc::clone(clock), Arc::clone(locks), None)
    };
    // Provider-login offers come from the unfiltered installed
    // inventory: a logged-out provider stays available to log in. The
    // model-choice catalogue below is filtered, and is read after the
    // login step so a newly stored credential applies in the same run.
    let (installed, _, _, _) =
        crate::models::providers_config_and_set(home, workspace, Arc::clone(clock))?;
    let (_, _, notices, _) =
        model_lists_apart(home, workspace, ModelLists::Cached, &load, run, &**clock).map_err(
            |error| match error {
                ModelListsError::Load(error) => error,
                ModelListsError::Config(error) => CliError::Config(error),
                ModelListsError::Placeholders(error) => CliError::Extensions(error),
            },
        )?;
    for notice in &notices {
        writeln!(err, "{}", notice.message).map_err(CliError::StandardError)?;
    }
    let code = step_providers(home, Some(&installed), flags, clock, Some(&mut *stdin), err)?;
    if code != 0 {
        return Ok(code);
    }
    let code = step_import(home, flags, check, clock, Some(&mut *stdin), err)?;
    if code != 0 {
        return Ok(code);
    }
    // Rebuilt after login: the catalogue above may miss a provider the
    // login step just switched on. Its notices already printed.
    let (providers, _, _, _) =
        model_lists_apart(home, workspace, ModelLists::Cached, &load, run, &**clock).map_err(
            |error| match error {
                ModelListsError::Load(error) => error,
                ModelListsError::Config(error) => CliError::Config(error),
                ModelListsError::Placeholders(error) => CliError::Extensions(error),
            },
        )?;
    let code = step_model(home, Some(&providers), flags, Some(&mut *stdin), err)?;
    if code != 0 {
        return Ok(code);
    }
    let code = step_completions(flags, Some(&mut *stdin), err)?;
    if code != 0 {
        return Ok(code);
    }
    let code = step_hub(home, flags, clock, Some(&mut *stdin), err)?;
    finish_setup(home, workspace, clock, code, err)
}

/// The first step: the installed providers in login-menu order with each
/// live signed-in mark. Its flag logs in as `fiber login <name>` does; a
/// terminal is asked, and anything else prints the step's skip line. A
/// blank line signs in to none. A failed login keeps the finished steps
/// and ends the setup with its code.
fn step_providers(
    home: &Path,
    providers: Option<&Providers>,
    flags: &SetupFlags,
    clock: &Arc<dyn Clock>,
    mut stdin: Option<&mut dyn BufRead>,
    err: &mut dyn Write,
) -> Result<i32, CliError> {
    // Each login reads setup's reader: on a terminal setup holds the
    // standard input lock, and a second lock never returns.
    if !flags.provider.is_empty() {
        for name in &flags.provider {
            let reader = stdin
                .as_mut()
                .map(|reader| &mut **reader as &mut dyn BufRead);
            let code =
                crate::login::run_login_with(Some(name), None, false, Arc::clone(clock), reader);
            if code != 0 {
                writeln!(err, "fiber: setup providers failed").map_err(CliError::StandardError)?;
                return Ok(code);
            }
        }
        return Ok(0);
    }
    let (Some(stdin), Some(providers)) = (stdin, providers) else {
        skipped_to(err, "providers", "run fiber login");
        return Ok(0);
    };
    let offers = provider_offers(home, providers)?;
    if offers.is_empty() {
        skipped_to(err, "providers", "run fiber login");
        return Ok(0);
    }
    writeln!(err, "Providers:").map_err(CliError::StandardError)?;
    for (index, offer) in offers.iter().enumerate() {
        writeln!(
            err,
            "  {}) {}{}",
            index + 1,
            offer.name,
            if offer.signed_in { " (signed in)" } else { "" }
        )
        .map_err(CliError::StandardError)?;
    }
    let names: Vec<String> = offers.iter().map(|offer| offer.name.clone()).collect();
    for name in pick_many(
        stdin,
        err,
        "Sign in to providers by number or name, separated by commas (blank skips): ",
        &names,
    )? {
        let code = crate::login::run_login_with(
            Some(&name),
            None,
            false,
            Arc::clone(clock),
            Some(&mut *stdin),
        );
        if code != 0 {
            writeln!(err, "fiber: setup providers failed").map_err(CliError::StandardError)?;
            return Ok(code);
        }
    }
    Ok(0)
}

/// The second step: each source whose directory exists and has no
/// completed receipt is offered as `fiber import` runs it. Its flag
/// imports as the flag names; a terminal is asked, and anything else
/// prints the step's skip line. Completed receipts are shown as done,
/// never asked.
fn step_import(
    home: &Path,
    flags: &SetupFlags,
    check: &dyn contract::skills::PersonalSourceCheck,
    clock: &Arc<dyn Clock>,
    stdin: Option<&mut dyn BufRead>,
    err: &mut dyn Write,
) -> Result<i32, CliError> {
    if !flags.import.is_empty() {
        for source in &flags.import {
            let code = crate::import(*source, check, clock.as_ref());
            if code != 0 {
                writeln!(err, "fiber: setup import failed").map_err(CliError::StandardError)?;
                return Ok(code);
            }
        }
        return Ok(0);
    }
    let Some(stdin) = stdin else {
        skipped_to(err, "import", "run fiber import");
        return Ok(0);
    };
    let home_env = std::env::var_os("HOME").map(PathBuf::from);
    let pending: Vec<ImportSource> = [ImportSource::ClaudeCode, ImportSource::Codex]
        .into_iter()
        .filter(|source| {
            home_env
                .as_ref()
                .is_some_and(|dir| import_offered(dir, home, *source))
        })
        .collect();
    let mut completed = false;
    for source in [ImportSource::ClaudeCode, ImportSource::Codex] {
        if receipt_completed(home, source) {
            completed = true;
            writeln!(err, "{}: already imported (done)", display_source(source))
                .map_err(CliError::StandardError)?;
        }
    }
    if pending.is_empty() {
        if !completed {
            skipped_to(err, "import", "run fiber import");
        }
        return Ok(0);
    }
    for source in pending {
        let Some(dir) = home_env
            .as_ref()
            .map(|root| config::source_home(root, source))
        else {
            continue;
        };
        let prompt = format!(
            "Import {}'s configuration ({})? [y/N]: ",
            display_source(source),
            display_home(&dir)
        );
        if ask_yes(stdin, err, &prompt)? {
            let code = crate::import(source, check, clock.as_ref());
            if code != 0 {
                writeln!(err, "fiber: setup import failed").map_err(CliError::StandardError)?;
                return Ok(code);
            }
        }
    }
    Ok(0)
}

/// The third step: the default model and its thinking level, from the
/// signed-in providers' models, with the current global values
/// preselected. Its flags write as the flags name; a terminal is asked,
/// and anything else prints the step's skip line. A blank model keeps the
/// current one, or leaves it unset when there is none; a failed write
/// keeps the finished steps.
fn step_model(
    home: &Path,
    providers: Option<&Providers>,
    flags: &SetupFlags,
    stdin: Option<&mut dyn BufRead>,
    err: &mut dyn Write,
) -> Result<i32, CliError> {
    if let Some(reviewer_model) = flags.reviewer_model.as_deref()
        && let Err(error) = config::replace_global(
            home,
            "reviewer.model",
            Some(Value::String(reviewer_model.to_owned())),
        )
    {
        writeln!(
            err,
            "fiber: setup model failed: writing the reviewer model: {error}"
        )
        .map_err(CliError::StandardError)?;
        return Ok(1);
    }
    if flags.model.is_some() || flags.thinking.is_some() {
        if let Err(message) = write_model(home, flags.model.as_deref(), flags.thinking.as_deref()) {
            writeln!(err, "fiber: setup model failed: {message}")
                .map_err(CliError::StandardError)?;
            return Ok(1);
        }
        return Ok(0);
    }
    let current = config::get_global(home, "model")
        .map_err(CliError::Config)?
        .and_then(|value| value.as_str().map(str::to_owned));
    let (Some(stdin), Some(providers)) = (stdin, providers) else {
        if current.is_none() {
            skipped_to(err, "model", "run fiber setup --model <model>");
        }
        return Ok(0);
    };
    let workspace = std::env::current_dir().map_err(CliError::CurrentDirectory)?;
    let (_, project) = crate::project_of(home, &workspace)?;
    let config = Config::load(config::Sources {
        home: home.to_path_buf(),
        workspace,
        project,
        overrides: Vec::new(),
    })?;
    let groups = model_groups(providers, &config);
    let models = groups.concat();
    if models.is_empty() {
        if current.is_none() {
            skipped_to(err, "model", "run fiber setup --model <model>");
        }
        return Ok(0);
    }
    match &current {
        Some(model) => {
            writeln!(err, "Default model (current: {model}):").map_err(CliError::StandardError)?
        }
        None => writeln!(err, "Default model:").map_err(CliError::StandardError)?,
    }
    let mut list = ModelList::new(
        groups
            .iter()
            .map(|group| group.iter().map(|offer| offer.reference.clone()).collect())
            .collect(),
        |reference| {
            models
                .iter()
                .any(|offer| offer.recommended && offer.reference == reference)
        },
        None,
    );
    write_rows(err, &list)?;
    let picked = pick_model(
        stdin,
        err,
        "Pick the default model by number or name (blank keeps current): ",
        &mut list,
    )?;
    let Some(reference) = picked.clone().or(current) else {
        return Ok(0);
    };
    let levels: Vec<String> = models
        .iter()
        .find(|offer| offer.reference == reference)
        .map(|offer| offer.levels.clone())
        .unwrap_or_default();
    let thinking = if levels.is_empty() {
        None
    } else {
        let current = config::get_global(home, &format!("models.\"{reference}\".thinking"))
            .map_err(CliError::Config)?
            .and_then(|value| value.as_str().map(str::to_owned));
        match &current {
            Some(level) => writeln!(
                err,
                "Thinking for {reference} (current: {level}): {}",
                levels.join(", ")
            )
            .map_err(CliError::StandardError)?,
            None => writeln!(
                err,
                "Thinking for {reference} (current: unset): {}",
                levels.join(", ")
            )
            .map_err(CliError::StandardError)?,
        }
        pick_one(
            stdin,
            err,
            "Pick a thinking level by number or name (blank keeps current): ",
            &levels,
        )?
    };
    if picked.is_none() && thinking.is_none() {
        return Ok(0);
    }
    if let Err(message) = write_model(
        home,
        picked.as_deref().or(Some(&reference)),
        thinking.as_deref(),
    ) {
        writeln!(err, "fiber: setup model failed: {message}").map_err(CliError::StandardError)?;
        return Ok(1);
    }
    Ok(0)
}

/// The fourth step: whether to install shell completions for the shell
/// `$SHELL` names. Its flag installs as the flag names; a terminal is
/// asked, and anything else prints the step's skip line. A step already
/// done is shown as done and asked again, so answering yes reruns its
/// command.
fn step_completions(
    flags: &SetupFlags,
    stdin: Option<&mut dyn BufRead>,
    err: &mut dyn Write,
) -> Result<i32, CliError> {
    match &flags.completions {
        Completions::Unset => {}
        Completions::Yes(shell) => {
            return finish_completions(shell, err);
        }
        Completions::No => return Ok(0),
    }
    let Some(stdin) = stdin else {
        skipped_to(err, "completions", "run fiber setup --completions <shell>");
        return Ok(0);
    };
    let Some(shell) = shell_from_env(&|key| std::env::var_os(key)) else {
        skipped_to(err, "completions", "run fiber setup --completions <shell>");
        return Ok(0);
    };
    let home_env = std::env::var_os("HOME").map(PathBuf::from);
    let done = home_env
        .as_ref()
        .is_some_and(|dir| completions_installed(dir, &shell));
    if done {
        writeln!(err, "Completions for {shell} are installed (done).")
            .map_err(CliError::StandardError)?;
    }
    let shown = home_env.as_ref().and_then(|dir| {
        let (file, _) = startup_line(dir, &shell).ok()?;
        file.strip_prefix(dir)
            .ok()
            .map(|rest| format!("~/{}", rest.display()))
    });
    let prompt = match (done, shown) {
        (true, _) => format!("Install completions for {shell} again? [y/N]: "),
        (false, Some(file)) => format!("Install completions for {shell} ({file})? [y/N]: "),
        (false, None) => format!("Install completions for {shell}? [y/N]: "),
    };
    if !ask_yes(stdin, err, &prompt)? {
        return Ok(0);
    }
    finish_completions(&shell, err)
}

/// Installs completions for `shell` and says in one line where they went,
/// or that they were already there. A failure is that line instead, and
/// exit 1.
fn finish_completions(shell: &str, err: &mut dyn Write) -> Result<i32, CliError> {
    let (line, code) = match install_completions(shell) {
        Ok((file, true)) => (
            format!("Added {shell} completions to {}.", file.display()),
            0,
        ),
        Ok((file, false)) => (
            format!("{shell} completions are already in {}.", file.display()),
            0,
        ),
        Err(message) => (format!("fiber: setup completions failed: {message}"), 1),
    };
    writeln!(err, "{line}").map_err(CliError::StandardError)?;
    Ok(code)
}

/// The fifth step: whether to register the hub as a login service. Its
/// flag registers as the flag names; a terminal is asked, and anything
/// else prints the step's skip line. A hub already registered is named,
/// not asked.
fn step_hub(
    home: &Path,
    flags: &SetupFlags,
    clock: &Arc<dyn Clock>,
    stdin: Option<&mut dyn BufRead>,
    err: &mut dyn Write,
) -> Result<i32, CliError> {
    match &flags.hub {
        Hub::Unset => {}
        Hub::Yes => {
            let code = crate::hub_install(None, clock.as_ref());
            if code != 0 {
                writeln!(err, "fiber: setup hub failed").map_err(CliError::StandardError)?;
                return Ok(code);
            }
            return Ok(0);
        }
        Hub::No => return Ok(0),
    }
    let Some(stdin) = stdin else {
        skipped_to(err, "hub", "run fiber setup --hub");
        return Ok(0);
    };
    let manager = crate::hub_service::manager();
    match crate::hub_status::installed(manager, home, &|key| std::env::var_os(key)) {
        Ok(true) => {
            let name = crate::hub_unit::name(home)?;
            writeln!(err, "The hub login service {name} is installed.")
                .map_err(CliError::StandardError)?;
        }
        Ok(false) => {
            if ask_yes(stdin, err, "Register the hub as a login service? [y/N]: ")? {
                let code = crate::hub_install(None, clock.as_ref());
                if code != 0 {
                    writeln!(err, "fiber: setup hub failed").map_err(CliError::StandardError)?;
                    return Ok(code);
                }
            }
        }
        Err(error) => return Err(error),
    }
    Ok(0)
}

/// Prints `prompt` on standard error and reads one trimmed line; end of
/// input reads as a blank line, which every question takes as skip.
fn ask_line(
    stdin: &mut dyn BufRead,
    err: &mut dyn Write,
    prompt: &str,
) -> Result<String, CliError> {
    err.write_all(prompt.as_bytes())
        .and_then(|()| err.flush())
        .map_err(CliError::Terminal)?;
    let mut line = String::new();
    stdin
        .read_line(&mut line)
        .map_err(CliError::StandardInput)?;
    Ok(line.trim().to_owned())
}

/// A yes-or-no answer: `y` or `yes` against anything else, blank for no.
/// Anything else names the problem and asks again.
fn ask_yes(stdin: &mut dyn BufRead, err: &mut dyn Write, prompt: &str) -> Result<bool, CliError> {
    loop {
        match ask_line(stdin, err, prompt)?.to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(true),
            "" | "n" | "no" => return Ok(false),
            _ => writeln!(err, "Please answer y or n.").map_err(CliError::StandardError)?,
        }
    }
}

/// One of `names` by 1-based number or exact name; a blank line picks
/// nothing. Anything else names the problem and asks again.
fn pick_one(
    stdin: &mut dyn BufRead,
    err: &mut dyn Write,
    prompt: &str,
    names: &[String],
) -> Result<Option<String>, CliError> {
    loop {
        let answer = ask_line(stdin, err, prompt)?;
        if answer.is_empty() {
            return Ok(None);
        }
        if let Some(name) = parse_pick(&answer, names) {
            return Ok(Some(name));
        }
        writeln!(err, "`{answer}` is not listed; choose a number or name.")
            .map_err(CliError::StandardError)?;
    }
}

/// The numbered rows of `list`, one per line.
fn write_rows(err: &mut dyn Write, list: &ModelList) -> Result<(), CliError> {
    for (index, row) in list.rows().enumerate() {
        writeln!(err, "  {}) {row}", index + 1).map_err(CliError::StandardError)?;
    }
    Ok(())
}

/// One model of `list`: asks until an answer names one or is blank, which
/// picks none. A row's number, `Other…` and typed text change what the
/// numbers name, and the rows print again.
fn pick_model(
    stdin: &mut dyn BufRead,
    err: &mut dyn Write,
    prompt: &str,
    list: &mut ModelList,
) -> Result<Option<String>, CliError> {
    loop {
        let answer = ask_line(stdin, err, prompt)?;
        if answer.is_empty() {
            return Ok(None);
        }
        match list.answer(&answer) {
            Answer::Picked(id) => return Ok(Some(id)),
            Answer::Listed => write_rows(err, list)?,
            Answer::Unknown => writeln!(err, "`{answer}` is not listed; choose a number or name.")
                .map_err(CliError::StandardError)?,
        }
    }
}

/// Any of `names` by 1-based number or exact name, comma- or
/// space-separated; a blank line picks none. Anything else names the
/// problem and asks again.
fn pick_many(
    stdin: &mut dyn BufRead,
    err: &mut dyn Write,
    prompt: &str,
    names: &[String],
) -> Result<Vec<String>, CliError> {
    loop {
        let answer = ask_line(stdin, err, prompt)?;
        if answer.is_empty() {
            return Ok(Vec::new());
        }
        let mut picked = Vec::new();
        let mut bad = None;
        for token in answer
            .split([',', ' ', '\t'])
            .filter(|token| !token.is_empty())
        {
            match parse_pick(token, names) {
                Some(name) => {
                    if !picked.contains(&name) {
                        picked.push(name);
                    }
                }
                None => {
                    bad = Some(token.to_owned());
                    break;
                }
            }
        }
        if let Some(token) = bad {
            writeln!(err, "`{token}` is not listed; choose numbers or names.")
                .map_err(CliError::StandardError)?;
            continue;
        }
        return Ok(picked);
    }
}

/// An exact name first, then a 1-based number into `names`.
fn parse_pick(answer: &str, names: &[String]) -> Option<String> {
    if names.iter().any(|name| name == answer) {
        return Some(answer.to_owned());
    }
    answer
        .parse::<usize>()
        .ok()?
        .checked_sub(1)
        .and_then(|index| names.get(index))
        .cloned()
}

/// `skipped <step>: <cmd>` on `err`: the step with nothing to ask and
/// the command that does it later.
fn skipped_to(err: &mut dyn Write, step: &str, cmd: &str) {
    writeln!(err, "skipped {step}: {cmd}").unwrap_or(());
}

/// The source's display name in the import question.
fn display_source(source: ImportSource) -> &'static str {
    match source {
        ImportSource::ClaudeCode => "Claude Code",
        ImportSource::Codex => "Codex",
    }
}

/// The source directory as `~/.claude`: the question shows where the
/// import reads, whatever the test's home is.
fn display_home(dir: &Path) -> String {
    match dir.file_name().and_then(|name| name.to_str()) {
        Some(name) => format!("~/{name}"),
        None => dir.display().to_string(),
    }
}

/// Writes the picked model and thinking level to the global `config.json`,
/// the same two keys the model picker saves, in the same order: root
/// `model`, then `models."<reference>".thinking`. A `--thinking` flag with
/// no `--model` flag rides on the stored global model; with none stored
/// there is nothing to attach it to.
fn finish_setup(
    home: &Path,
    workspace: &Path,
    clock: &Arc<dyn Clock>,
    code: i32,
    err: &mut dyn Write,
) -> Result<i32, CliError> {
    if code != 0 {
        return Ok(code);
    }
    let (providers, config, _, _) =
        crate::models::providers_config_and_set(home, workspace, Arc::clone(clock))?;
    let env = |name: &str| std::env::var(name).ok();
    if reviewer_model_missing(home, &providers, &config, &env)? {
        writeln!(
            err,
            "no reviewer model is set: run fiber setup --reviewer-model <provider/model>"
        )
        .map_err(CliError::StandardError)?;
    }
    Ok(code)
}

fn write_model(home: &Path, model: Option<&str>, thinking: Option<&str>) -> Result<(), String> {
    let thinking = thinking
        .map(|level| {
            level
                .parse::<contract::ThinkingLevel>()
                .map_err(|error| error.to_string())
        })
        .transpose()?;
    let reference = match model {
        Some(reference) => reference.to_owned(),
        None => match config::get_global(home, "model")
            .map_err(|e| format!("reading the default model: {e}"))?
        {
            Some(Value::String(reference)) => reference,
            _ => {
                return Err("--thinking needs a model: pass --model <model> first".to_owned());
            }
        },
    };
    if let Some(model) = model {
        config::replace_global(home, "model", Some(Value::String(model.to_owned())))
            .map_err(|e| format!("writing the default model: {e}"))?;
    }
    if let Some(level) = thinking {
        let key = format!("models.\"{reference}\".thinking");
        config::replace_global(home, &key, Some(Value::String(level.as_str().to_owned())))
            .map_err(|e| format!("writing the thinking level: {e}"))?;
    }
    Ok(())
}

/// Appends the one line that runs `fiber completion <shell>` to the
/// shell's startup file, unless it is already there. The startup file is
/// picked by the shell name, the same rule `install.sh` uses for `PATH`.
/// Returns the startup file and whether this call added the line.
fn install_completions(shell: &str) -> Result<(PathBuf, bool), String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| "HOME must be an absolute path to install completions".to_owned())?;
    let (file, line) = startup_line(&home, shell)?;
    // The home is absolute, so a parent is a real directory to create.
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    let previous = match std::fs::read_to_string(&file) {
        Ok(previous) => previous,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("reading {}: {error}", file.display())),
    };
    if previous.lines().any(|held| held == line) {
        return Ok((file, false));
    }
    let mut text = previous;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&line);
    text.push('\n');
    std::fs::write(&file, text).map_err(|e| format!("writing {}: {e}", file.display()))?;
    Ok((file, true))
}

/// The startup file and the one line that runs `fiber completion` for the
/// named shell: `zsh`, `bash` or `fish`, as the parser validates them.
fn startup_line(home: &Path, shell: &str) -> Result<(PathBuf, String), String> {
    let line = format!("eval \"$(fiber completion {shell})\"");
    match shell {
        "zsh" => Ok((home.join(".zshrc"), line)),
        "bash" => Ok((home.join(".bashrc"), line)),
        "fish" => Ok((home.join(".config/fish/config.fish"), line)),
        _ => Err(format!(
            "--completions takes bash, zsh or fish, not {shell}"
        )),
    }
}

#[cfg(test)]
#[path = "setup_tests.rs"]
mod tests;

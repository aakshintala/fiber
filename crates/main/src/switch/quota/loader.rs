use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

use config::{Config, ProviderData, Secret};
use contract::ErrorCode;
use contract::events::{QuotaCredit, QuotaInfo, QuotaWindow};
use contract::shapes::{Failure, True};
use extensions::{CredentialPair, LuaProvider, Quota, QuotaEntry, WindowUse};

use super::super::*;
use super::super::{Reloadable, StartLock, Switching};
use super::*;

/// How long the fetch path waits for a cold loader to check every
/// provider: comfortably above the key reads' own timeouts, which bound
/// the loader's work. Past it the fetch path answers `unreachable` for
/// every startup label instead of hanging a `/quota`.
const LOADER_BUDGET: Duration = Duration::from_secs(30);

/// How long one loader wait parks between predicate rechecks: a missed
/// exit is rechecked instead of slept through, and a fake-clock advance
/// past the budget is noticed at most this late.
const LOADER_POLL: Duration = Duration::from_millis(50);

#[derive(Clone)]
pub(super) struct Label {
    pub(super) provider: String,
    pub(super) label: String,
    pub(super) lua: Arc<LuaProvider>,
    pub(super) pair: CredentialPair,
    pub(super) key: Option<Secret>,
}

#[derive(Default)]
pub(super) struct Held {
    pub(super) started: bool,
    /// The loader has checked every provider for `quota()`: a reader seeing
    /// false answers `loading`. Set once after the loop, never on shutdown.
    pub(super) checked: bool,
    pub(super) labels: Vec<Label>,
    pub(super) failed: Vec<QuotaInfo>,
    /// Labels of providers that register no `quota()`: listed without
    /// reading their keys.
    pub(super) silent: Vec<Silent>,
    /// Each provider's labels with a key, published before any provider
    /// starts: the fetch path's fallback answers from it without touching
    /// the disk.
    pub(super) startup: Vec<(String, Vec<String>)>,
}

impl Held {
    /// Whether `label` of `provider` already has a row.
    fn knows(&self, provider: &str, label: &str) -> bool {
        let is = |p: &str, l: &str| p == provider && l == label;
        self.labels.iter().any(|row| is(&row.provider, &row.label))
            || self
                .failed
                .iter()
                .any(|row| is(&row.provider, &row.credential))
            || self
                .silent
                .iter()
                .any(|row| is(&row.provider, &row.credential))
    }
}

/// A label of a provider that registers no `quota()`: the model sees it as
/// `no quota reported`.
#[derive(Clone)]
pub(super) struct Silent {
    pub(super) provider: String,
    pub(super) credential: String,
}

type LoadRows = (Vec<Label>, Vec<QuotaInfo>, Vec<Silent>);

/// The labels of `data` that have a key to read. `labels` lists the
/// `default` label of a declared source whether or not anything is there, so
/// a label with no key (nothing stored, configured or set in the environment)
/// is left out: it is never read and gets no row. Presence is tested from
/// metadata alone, so no key is read before its provider is checked for
/// `quota()`. A label whose presence cannot be tested stays, so its read
/// says why it failed.
fn labels_with_key(config: &Config, data: &ProviderData) -> Vec<String> {
    config
        .credentials()
        .labels(data)
        .into_iter()
        .filter(|label| !known_absent(config, data, label))
        .collect()
}

/// Whether `label` is known to have no key: nothing stored, configured or set
/// in the environment. A label whose presence cannot be tested is not known
/// absent, so it stays and its read says why it failed.
fn known_absent(config: &Config, data: &ProviderData, label: &str) -> bool {
    let env = |var: &str| std::env::var(var).ok();
    matches!(
        config.credentials().key_exists(data, label, &env),
        Ok(false)
    )
}

fn failed(provider: &str, label: &str) -> QuotaInfo {
    QuotaInfo {
        provider: provider.into(),
        credential: label.into(),
        windows: None,
        credit: None,
        unreachable: Some(True),
        reason: Some("provider or credential could not be read".into()),
    }
}

/// One provider's loader outcome folded into the held rows, under one hold:
/// a loaded provider's labels, failures and silent labels all at once. A
/// shutdown (`Closing`) stops the loader with later providers unchecked;
/// any other failed read records that provider's labels as failed and
/// continues, while the other labels still answer (`docs/tools.md`,
/// "Fetching"). Returns whether to keep loading, with the just-held
/// labels to fetch.
fn apply_outcome(
    state: &mut Held,
    provider: &str,
    labels: &[String],
    outcome: Result<LoadRows, Failure>,
) -> (bool, Vec<Label>) {
    match outcome {
        Ok((held, failed, silent)) => {
            state.labels.extend(held.clone());
            state.failed.extend(failed);
            state.silent.extend(silent);
            (true, held)
        }
        Err(failure) if failure.code == ErrorCode::Closing => (false, Vec::new()),
        Err(_) => {
            state
                .failed
                .extend(labels.iter().map(|label| failed(provider, label)));
            (true, Vec::new())
        }
    }
}

/// Labels of a provider that registers no `quota()`: named without reading
/// any key.
fn silent(provider: &str, labels: &[String]) -> Vec<Silent> {
    labels
        .iter()
        .map(|label| Silent {
            provider: provider.to_owned(),
            credential: label.clone(),
        })
        .collect()
}

/// Converts one cached or fetched quota entry to its answer row.
pub(super) fn info(provider: &str, label: &str, entry: QuotaEntry) -> Option<QuotaInfo> {
    let unreachable_fields = |last: Option<(Quota, Duration)>, reason| {
        (last.map(|(value, _)| value), Some(True), reason)
    };
    let (value, unreachable, reason) = match entry {
        QuotaEntry::Reported(value) => (Some(value), None, None),
        QuotaEntry::Unreachable { last } => unreachable_fields(last, None),
        QuotaEntry::UnreachableWithReason { last, reason } => {
            unreachable_fields(last, Some(reason))
        }
        QuotaEntry::NoQuota => return None,
    };
    let Some(value) = value else {
        let reason = reason?;
        return Some(QuotaInfo {
            provider: provider.into(),
            credential: label.into(),
            windows: None,
            credit: None,
            unreachable,
            reason: Some(reason),
        });
    };
    let mut info = QuotaInfo {
        provider: provider.into(),
        credential: label.into(),
        windows: None,
        credit: None,
        unreachable,
        reason,
    };
    match value {
        Quota::Windows(windows) => {
            if windows.is_empty() {
                return None;
            }
            info.windows = Some(
                windows
                    .into_iter()
                    .map(|window| {
                        let (percent_used, reset, resets_at) = match window.used {
                            WindowUse::Percent { used, resets_at } => {
                                (Some(used), None, resets_at.map(contract::clock::wall_ms))
                            }
                            WindowUse::Reset => (None, Some(True), None),
                        };
                        QuotaWindow {
                            name: window.name,
                            percent_used,
                            reset,
                            resets_at,
                            window_ms: window.window_ms,
                        }
                    })
                    .collect(),
            );
        }
        Quota::Credit { remaining, limit } => info.credit = Some(QuotaCredit { remaining, limit }),
    }
    Some(info)
}

pub(super) struct Store {
    providers: Vec<(String, ProviderData)>,
    /// Credential labels and sources remain fixed across reloads.
    startup_config: Config,
    now: Arc<Mutex<Reloadable>>,
    started: Weak<StartLock>,
    reads: Arc<Reads>,
    state: Mutex<Held>,
    /// Signalled at every `load()` exit, success or shutdown: the fetch
    /// path waits on it while the loader has not checked every provider.
    loaded: Condvar,
    /// Held while labels added since the loader ran are loaded, so two
    /// fetches at once add each label once.
    adding: Mutex<()>,
    #[cfg(test)]
    labels_pause: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    /// Holds the loader after it starts a provider and before it checks
    /// whether the provider registers `quota()`: the loading test's hold.
    #[cfg(test)]
    register_pause: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    /// Holds the model view between its `quota_pending` read and its
    /// `quota_now` read: the read-order test's hold, so a fetch landing
    /// there is deterministic instead of a microsecond race.
    #[cfg(test)]
    between_pause: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    #[cfg(test)]
    loaded_note: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    /// Forces one provider's loader pass to fail its read: the
    /// non-closing `reads.run` error test's seam. Never set outside tests.
    #[cfg(test)]
    fail_reads: Mutex<Option<String>>,
}
impl Switching {
    /// Three quota readers over one store: commands and model snapshots
    /// share the loader; notices read only what is already cached.
    pub(crate) fn quota_readers(&self) -> QuotaReaders {
        let store = self.quota_store();
        let doors = Arc::clone(&store);
        let model = Arc::clone(&store);
        QuotaReaders {
            door: Arc::new(move |fetch| {
                if fetch {
                    doors.answer_fetch()
                } else {
                    doors.answer()
                }
            }),
            model: Arc::new(move || model.entries()),
            notice: Arc::new(move || store.cached()),
        }
    }

    fn quota_store(&self) -> Arc<Store> {
        let loader = self.reloadable().loader;
        let providers = loader
            .owners
            .iter()
            .filter_map(|(name, extension)| {
                self.registry.get(name).map(|data| {
                    let mut data = data.clone();
                    data.models.clear();
                    (extension.clone(), data)
                })
            })
            .collect();
        Arc::new(Store {
            providers,
            startup_config: self.startup_config.clone(),
            now: self.now.clone(),
            started: Arc::downgrade(&self.started),
            reads: self.reads.clone(),
            state: Mutex::default(),
            loaded: Condvar::new(),
            adding: Mutex::default(),
            #[cfg(test)]
            labels_pause: Mutex::default(),
            #[cfg(test)]
            register_pause: Mutex::default(),
            #[cfg(test)]
            between_pause: Mutex::default(),
            #[cfg(test)]
            loaded_note: Mutex::default(),
            #[cfg(test)]
            fail_reads: Mutex::default(),
        })
    }
}
impl Store {
    /// Starts the loader once, named for the quota waits: the one spawn
    /// behind the cached, model and fetch readers.
    pub(super) fn spawn_loader(store: Arc<Self>) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("fiber-quota-load".into())
            .spawn(move || store.load())
            .map(|_| ())
    }

    fn answer(self: &Arc<Self>) -> (Vec<QuotaInfo>, f64) {
        self.answer_with_spawn(Self::spawn_loader)
    }

    /// The model-facing snapshot: every held, silent and failed label from
    /// cache, without waiting. Loading until the loader has checked every
    /// provider; afterwards one row per credential label. The pending flag
    /// is read before the entry, so a value landing between the two reads
    /// shows the value. Neither lock is held across a `quota_now` call.
    fn entries(self: &Arc<Self>) -> QuotaView {
        let (checked, labels, failed, silent) = self.snapshot_starting(Self::spawn_loader);
        if !checked {
            return QuotaView::Loading;
        }
        let mut rows: Vec<LabelQuota> = Vec::new();
        for label in &labels {
            let pending = label.lua.quota_pending(&label.pair);
            #[cfg(test)]
            self.wait_between_reads();
            let entry = label.lua.quota_now(&label.pair, label.key.as_ref());
            rows.push(LabelQuota {
                provider: label.provider.clone(),
                credential: label.label.clone(),
                entry,
                pending,
            });
        }
        for silent in &silent {
            rows.push(LabelQuota {
                provider: silent.provider.clone(),
                credential: silent.credential.clone(),
                entry: QuotaEntry::NoQuota,
                pending: false,
            });
        }
        for failed in &failed {
            rows.push(LabelQuota {
                provider: failed.provider.clone(),
                credential: failed.credential.clone(),
                entry: QuotaEntry::Unreachable { last: None },
                pending: false,
            });
        }
        QuotaView::Loaded(rows)
    }

    /// Snapshots the cached rows, starting the loader once when it has not
    /// run: the one start-and-retry behind both readers. `checked` is copied
    /// in the same hold that claims the start, before any spawn, so a first
    /// call always sees loading. A failed spawn resets the claim, so the
    /// next call retries.
    pub(super) fn snapshot_starting(
        self: &Arc<Self>,
        spawn: impl FnOnce(Arc<Self>) -> std::io::Result<()>,
    ) -> (bool, Vec<Label>, Vec<QuotaInfo>, Vec<Silent>) {
        let (start, checked, mut labels, mut failed, mut silent) = {
            let mut state = support::lock(&self.state);
            let start = !state.started;
            state.started = true;
            (
                start,
                state.checked,
                state.labels.clone(),
                state.failed.clone(),
                state.silent.clone(),
            )
        };
        if start && spawn(Arc::clone(self)).is_err() {
            support::lock(&self.state).started = false;
        }
        self.keep_keyed(&mut labels, &mut failed);
        silent.retain(|row| self.keyed(&row.provider, &row.credential));
        (checked, labels, failed, silent)
    }

    /// Whether `label` of `provider` still has a key, from metadata alone. A
    /// provider the store does not hold keeps its rows.
    fn keyed(&self, provider: &str, label: &str) -> bool {
        self.providers
            .iter()
            .find(|(_, data)| data.name == provider)
            .is_none_or(|(_, data)| !known_absent(&self.startup_config, data, label))
    }

    /// Drops held and failed rows whose label has lost its key, so a logout
    /// shows at the next read rather than at a reload (`docs/tools.md`,
    /// "What the model sees"). Runs on clones taken outside the state lock.
    fn keep_keyed(&self, labels: &mut Vec<Label>, failed: &mut Vec<QuotaInfo>) {
        labels.retain(|label| self.keyed(&label.provider, &label.label));
        failed.retain(|row| self.keyed(&row.provider, &row.credential));
    }

    fn cached(self: &Arc<Self>) -> (Vec<QuotaInfo>, f64) {
        let (mut labels, mut quota) = {
            let state = support::lock(&self.state);
            (state.labels.clone(), state.failed.clone())
        };
        self.keep_keyed(&mut labels, &mut quota);
        quota.extend(labels.into_iter().filter_map(|label| {
            info(
                &label.provider,
                &label.label,
                label.lua.quota_cached(&label.pair),
            )
        }));
        self.with_threshold(quota)
    }

    fn answer_with_spawn(
        self: &Arc<Self>,
        spawn: impl FnOnce(Arc<Self>) -> std::io::Result<()>,
    ) -> (Vec<QuotaInfo>, f64) {
        let (_, labels, mut quota, _) = self.snapshot_starting(spawn);
        quota.extend(labels.into_iter().filter_map(|label| {
            info(
                &label.provider,
                &label.label,
                label.lua.quota_now(&label.pair, label.key.as_ref()),
            )
        }));
        self.with_threshold(quota)
    }

    /// Waits for the loader to check every provider. False when the
    /// `LOADER_BUDGET` expired or the session shut down while still
    /// unchecked. The predicate rechecks `checked`
    /// under the lock, so a notify that landed before the wait and a
    /// spurious wakeup both resnapshot harmlessly.
    pub(super) fn wait_loaded(self: &Arc<Self>) -> bool {
        let clock = support::lock(&self.now).loader.clock.clone();
        let start = clock.now();
        let end = start.checked_add(LOADER_BUDGET).unwrap_or(start);
        let mut guard = support::lock(&self.state);
        loop {
            if guard.checked {
                return true;
            }
            // A dropped session ends the wait: the loader already exited
            // unchecked, so its labels answer `unreachable`.
            if self.started.upgrade().is_none() {
                return false;
            }
            if clock.now() >= end {
                return false;
            }
            let parked = support::clock::park(
                clock.as_ref(),
                Some(end),
                Some(LOADER_POLL),
                &self.loaded,
                guard,
                |held| held.checked,
            );
            let Some(next) = parked else {
                // The clock never parks without invoking the wait; ending
                // the wait answers instead of spinning past it.
                return false;
            };
            guard = next;
        }
    }

    /// Every startup credential label the loader found with a key, as
    /// `unreachable`: the loader never resolved any of them, so none may
    /// answer a value and none may go missing. Reads only the snapshot the
    /// loader took before starting any provider, never the disk, so the
    /// fallback returns at its deadline. Providers with no such labels
    /// contribute none, as in loading.
    pub(super) fn startup_unreachable(&self) -> Vec<QuotaInfo> {
        let state = support::lock(&self.state);
        state
            .startup
            .iter()
            .flat_map(|(provider, labels)| labels.iter().map(|label| failed(provider, label)))
            .collect()
    }

    #[allow(
        clippy::expect_used,
        reason = "Config validates quota.notice_at and supplies its numeric default"
    )]
    pub(super) fn with_threshold(&self, mut quota: Vec<QuotaInfo>) -> (Vec<QuotaInfo>, f64) {
        quota.sort_by(|a, b| (&a.provider, &a.credential).cmp(&(&b.provider, &b.credential)));
        let config = support::lock(&self.now).config.clone();
        let notice_at = config
            .get("quota.notice_at", None)
            .and_then(|(value, _)| value.as_f64())
            .expect("quota.notice_at has a numeric configured default");
        (quota, notice_at)
    }

    fn load(self: &Arc<Self>) {
        // Notified at every exit, success or shutdown: the fetch path's
        // loader wait ends with the loader, never past it.
        let _loaded = NotifyLoaded(self);
        #[cfg(test)]
        let _ended = Loaded(self);
        let loader = support::lock(&self.now).loader.clone();
        // Pass 1: every provider's keyed labels, found before any provider
        // starts, so the fallback snapshot covers all of them.
        let keyed: Vec<Vec<String>> = self
            .providers
            .iter()
            .map(|(_, data)| labels_with_key(&self.startup_config, data))
            .collect();
        support::lock(&self.state).startup = self
            .providers
            .iter()
            .zip(&keyed)
            .map(|((_, data), labels)| (data.name.clone(), labels.clone()))
            .collect();
        for ((extension, data), labels) in self.providers.iter().zip(keyed) {
            if !self.load_labels(&loader, extension, data, labels) {
                return;
            }
        }
        // Every provider checked without a shutdown: later readers list
        // labels instead of loading. A dropped session leaves it false.
        if self.started.upgrade().is_some() {
            support::lock(&self.state).checked = true;
        }
    }

    /// Loads the labels that gained a key since the loader ran: a login
    /// during the session. Labels already held, failed or silent are left
    /// as they are, so each key is still read once. Call it only once the
    /// loader has checked every provider.
    pub(super) fn load_added(self: &Arc<Self>) {
        let _adding = support::lock(&self.adding);
        let loader = support::lock(&self.now).loader.clone();
        for (extension, data) in &self.providers {
            let mut labels = labels_with_key(&self.startup_config, data);
            {
                let state = support::lock(&self.state);
                labels.retain(|label| !state.knows(&data.name, label));
            }
            if !self.load_labels(&loader, extension, data, labels) {
                return;
            }
        }
    }

    /// Checks one provider for `quota()`, reads the keys of `labels`, holds
    /// the outcome and starts their fetches. False once the session is
    /// shutting down.
    fn load_labels(
        self: &Arc<Self>,
        loader: &Loader,
        extension: &str,
        data: &ProviderData,
        labels: Vec<String>,
    ) -> bool {
        if labels.is_empty() {
            return true;
        }
        let names = labels.clone();
        let provider = data.name.clone();
        let this = Arc::clone(self);
        let extension = extension.to_owned();
        let data = data.clone();
        // The non-closing `reads.run` error test's flag: read before
        // the read closure moves the provider's name away.
        #[cfg(test)]
        let fail = self.fail_reads.lock().unwrap().as_deref() == Some(data.name.as_str());
        let loader = loader.clone();
        let read = move || {
            let Some(started) = this.started.upgrade() else {
                return (Vec::new(), Vec::new(), Vec::new());
            };
            let failures = labels
                .iter()
                .map(|label| failed(&data.name, label))
                .collect();
            let lua = started.start(&loader, &this.startup_config, &data.name, &extension);
            drop(started);
            let lua = match lua {
                Ok(lua) => lua,
                Err(_) => return (Vec::new(), failures, Vec::new()),
            };
            #[cfg(test)]
            this.pause_before_register();
            match lua.registers("quota") {
                Ok(false) => {
                    return (Vec::new(), Vec::new(), silent(&data.name, &labels));
                }
                Err(_) => return (Vec::new(), failures, Vec::new()),
                Ok(true) => {}
            }
            #[cfg(test)]
            this.pause_before_labels();
            let mut held = Vec::new();
            let mut failures = Vec::new();
            for label in labels {
                let run = |command: &mut std::process::Command, timeout| {
                    this.reads.credential(command, timeout, &*loader.clock)
                };
                let key =
                    crate::lua_providers::session_credential(Some(&lua), &data, &label, || {
                        crate::credential::switch_credential(
                            &this.startup_config,
                            &data,
                            &label,
                            &run,
                        )
                        .map(|read| read.secret)
                    });
                match key {
                    Ok((key, _)) => held.push(Label {
                        provider: data.name.clone(),
                        pair: CredentialPair::for_provider(&data, &label),
                        label,
                        lua: lua.clone(),
                        key,
                    }),
                    Err(_) => failures.push(failed(&data.name, &label)),
                }
            }
            (held, failures, Vec::new())
        };
        // A forced failure stands in for the `reads.run` spawn error
        // no test can produce on purpose: the loader still records
        // that provider's labels as failed and checks the rest.
        #[cfg(test)]
        let outcome = if fail {
            Err(doors::failure(ErrorCode::IoFailed, "the read failed"))
        } else {
            self.reads.run("credential read", read)
        };
        #[cfg(not(test))]
        let outcome = self.reads.run("credential read", read);
        let (keep_going, held) = {
            let mut state = support::lock(&self.state);
            apply_outcome(&mut state, &provider, &names, outcome)
        };
        for label in held {
            label.lua.refresh_quota(&label.pair, label.key.as_ref());
        }
        keep_going
    }

    #[cfg(test)]
    fn pause_before_register(&self) {
        Self::wait_on(&self.register_pause);
    }

    /// Fails one provider's next loader pass with a non-closing read
    /// error: the loader records that provider's labels as failed and
    /// checks the rest.
    #[cfg(test)]
    fn fail_reads_for(&self, provider: &str) {
        *self.fail_reads.lock().unwrap() = Some(provider.to_owned());
    }

    #[cfg(test)]
    fn pause_at_register(
        &self,
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        Self::hold_on(&self.register_pause, entered, release);
    }

    #[cfg(test)]
    fn pause_between_reads(
        &self,
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        Self::hold_on(&self.between_pause, entered, release);
    }

    #[cfg(test)]
    fn wait_between_reads(&self) {
        Self::wait_on(&self.between_pause);
    }

    /// One test hold over a pause channel: the loader signals it reached
    /// the hold and blocks until the test releases it.
    #[cfg(test)]
    fn wait_on(
        pause: &Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    ) {
        let pause = pause.lock().unwrap().take();
        if let Some((entered, release)) = pause {
            let _sent = entered.send(());
            let _released = release.recv();
        }
    }

    /// Arms one test hold over a pause channel.
    #[cfg(test)]
    fn hold_on(
        pause: &Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        *pause.lock().unwrap() = Some((entered, release));
    }

    #[cfg(test)]
    fn pause_at_labels(
        &self,
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        *self.labels_pause.lock().unwrap() = Some((entered, release));
    }

    #[cfg(test)]
    fn pause_before_labels(&self) {
        let pause = self.labels_pause.lock().unwrap().take();
        if let Some((entered, release)) = pause {
            let _sent = entered.send(());
            let _released = release.recv();
        }
    }

    #[cfg(test)]
    fn note_loaded(&self, sender: std::sync::mpsc::Sender<()>) {
        *self.loaded_note.lock().unwrap() = Some(sender);
    }

    #[cfg(test)]
    fn held_instance(&self, name: &str) -> Arc<LuaProvider> {
        self.state
            .lock()
            .unwrap()
            .labels
            .iter()
            .find(|label| label.provider == name)
            .unwrap()
            .lua
            .clone()
    }
}
#[cfg(test)]
struct Loaded<'a>(&'a Store);
/// Signals the loader's end at every `load()` exit, success or shutdown:
/// the fetch path's loader wait ends with the loader, never past it.
struct NotifyLoaded<'a>(&'a Store);
impl Drop for NotifyLoaded<'_> {
    // Exempted: without the notify the 50ms poll still ends the loader
    // wait, so no consumer-visible behaviour changes; pinning the prompt
    // wake would need a real-clock timing assertion, which
    // (`docs/testing.md`, "Waits and timeouts") bans, and the wait's own budget bounds it.
    #[cfg_attr(false, mutants::skip)]
    fn drop(&mut self) {
        self.0.loaded.notify_all();
    }
}
#[cfg(test)]
impl Drop for Loaded<'_> {
    fn drop(&mut self) {
        let sender = self.0.loaded_note.lock().unwrap().clone();
        if let Some(sender) = sender {
            let _sent = sender.send(());
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod spawn_tests;

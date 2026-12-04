use std::sync::Arc;
use std::time::Duration;

use contract::ErrorCode;
use contract::events::{QuotaCredit, QuotaInfo, QuotaWindow};
use contract::shapes::{Failure, True};
use extensions::{Quota, QuotaEntry, WindowUse};

use super::loader::{Held, Label, Silent, Store};

impl Store {
    /// The fetch path: one fetch per label whose key read succeeded,
    /// whatever the cache's age, answering once every fetch it started
    /// has ended (`docs/invocation.md`, "What each command does",
    /// `quota`). A label whose fetch failed or timed out answers
    /// `unreachable`; with zero labels it answers empty at once. Neither
    /// lock is held across a fetch or a wait: labels are cloned under the
    /// lock like the cached path clones them.
    pub(super) fn answer_fetch(self: &Arc<Self>) -> (Vec<QuotaInfo>, f64) {
        let (checked, labels, failed, _) = self.snapshot_starting(Self::spawn_loader);
        let (labels, mut quota) = match checked {
            true => (labels, failed),
            // A cold cache: wait for the loader's label list instead of
            // answering the partial snapshot as complete.
            false => match self.wait_loaded() {
                Some((labels, failed)) => (labels, failed),
                // The budget expired or the session shut down with the
                // loader still unchecked: no label resolved, so every
                // startup label answers `unreachable` through the failure
                // mapper, never partial and never empty as complete.
                None => return self.with_threshold(self.startup_unreachable()),
            },
        };
        // Every flight starts before any wait: the flights share one
        // deadline, so the sequential waits still end ~8 s after the
        // fetches start instead of staggering a fresh 8 s per label.
        let waits = labels
            .iter()
            .map(|label| {
                let wait = label.lua.force_start_quota(&label.pair, label.key.as_ref());
                (label, wait)
            })
            .collect::<Vec<_>>();
        quota.extend(waits.into_iter().filter_map(|(label, wait)| {
            fetch_row(
                &label.provider,
                &label.label,
                label.lua.wait_quota(&label.pair, wait),
            )
        }));
        self.with_threshold(quota)
    }
}

pub(super) fn failed(provider: &str, label: &str) -> QuotaInfo {
    QuotaInfo {
        provider: provider.into(),
        credential: label.into(),
        windows: None,
        credit: None,
        unreachable: Some(True),
        reason: Some("provider or credential could not be read".into()),
    }
}

/// One provider's loaded rows: its held labels, its failed rows and its
/// silent labels.
pub(super) type LoadRows = (Vec<Label>, Vec<QuotaInfo>, Vec<Silent>);

/// One provider's loader outcome folded into the held rows, under one hold:
/// a loaded provider's labels, failures and silent labels all at once. A
/// shutdown (`Closing`) stops the loader with later providers unchecked;
/// any other failed read records that provider's labels as failed and
/// continues, while the other labels still answer (`docs/tools.md`,
/// "Fetching"). Returns whether to keep loading, with the just-held
/// labels to fetch.
pub(super) fn apply_outcome(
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
pub(super) fn silent(provider: &str, labels: &[String]) -> Vec<Silent> {
    labels
        .iter()
        .map(|label| Silent {
            provider: provider.to_owned(),
            credential: label.clone(),
        })
        .collect()
}

/// One awaited fetch as its answer row: the value where the fetch
/// resolved one, `unreachable` with no value where the fetch failed or
/// timed out with nothing ever fetched. A label reporting no quota stays
/// absent, as in the cached path.
fn fetch_row(provider: &str, label: &str, entry: QuotaEntry) -> Option<QuotaInfo> {
    info(provider, label, entry)
}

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

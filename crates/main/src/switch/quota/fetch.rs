use std::sync::Arc;

use contract::events::QuotaInfo;
use extensions::QuotaEntry;

use super::loader::{Store, info};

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
                // loader still unchecked: no label resolved, so every label
                // the loader found with a key answers `unreachable` from its
                // startup snapshot, never partial and never empty as
                // complete. The request path reads no disk here.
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

/// One awaited fetch as its answer row: the value where the fetch
/// resolved one, `unreachable` with no value where the fetch failed or
/// timed out with nothing ever fetched. A label reporting no quota stays
/// absent, as in the cached path.
fn fetch_row(provider: &str, label: &str, entry: QuotaEntry) -> Option<QuotaInfo> {
    info(provider, label, entry)
}

//! Non-waiting client quota, sharing providers and credential reads with
//! model switches (`docs/tools.md`, "Fetching").
//!
//! Timing bounds: the fetch path answers within 8 s of its fetches
//! starting, plus loading.
//!
//! | Wait | Bound |
//! |---|---|
//! | Loader wait | `LOADER_BUDGET` on the loader clock |
//! | One label's fetch | its flight's own deadline (start + 8 s) |
//! | Sequential label waits | still ~8 s after fetch start: every flight
//! started together shares one deadline |
//! | Loader and key reads | the existing read timeouts, unchanged |

use std::sync::Arc;

use contract::events::QuotaInfo;
use extensions::QuotaEntry;

mod fetch;
mod loader;

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;

/// The driver quota reader: without `fetch` it answers from the caches at
/// once; with `fetch` it starts one fetch per key-read label, whatever
/// the cache's age, and answers once every fetch it started has ended.
/// The cached path ignores the flag. One reader map per flag value is not
/// needed: the fetch path shares flights label-wise underneath.
pub(crate) type QuotaRead = Arc<dyn Fn(bool) -> (Vec<QuotaInfo>, f64) + Send + Sync>;

/// The notice reader: only what is already cached, never fetching. The
/// loop's notice path takes this shape, so it stays as it is.
type NoticeQuotaRead = Arc<dyn Fn() -> (Vec<QuotaInfo>, f64) + Send + Sync>;

/// The model-facing quota reader: one snapshot per call, answering from
/// the caches at once without waiting for loading, key reads or fetches
/// (`docs/tools.md`, "Fetching").
pub(crate) type ModelQuotaRead = Arc<dyn Fn() -> QuotaView + Send + Sync>;

/// One credential label the model sees: its entry, and whether its first
/// fetch is still in flight with no last value (`no value yet`). `pending`
/// is read before the entry, so a value landing between the two reads
/// shows the value, never `unreachable`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LabelQuota {
    /// The provider that owns the label.
    pub provider: String,
    /// The credential label.
    pub credential: String,
    /// What the model sees for the label.
    pub entry: QuotaEntry,
    /// The first fetch is in flight and nothing was ever fetched.
    pub pending: bool,
}

/// The model-facing quota snapshot: loading until the loader has checked
/// every provider, then one row per credential label.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum QuotaView {
    /// The loader has not checked every provider yet.
    Loading,
    /// One row per credential label, sorted by provider then credential.
    Loaded(Vec<LabelQuota>),
}

pub(crate) struct QuotaReaders {
    pub(crate) door: QuotaRead,
    pub(crate) model: ModelQuotaRead,
    pub(crate) notice: NoticeQuotaRead,
}

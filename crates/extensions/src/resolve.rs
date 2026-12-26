//! Which version of an extension to install (`docs/extensions.md`,
//! "Versions"): the lowest tag that meets every stated minimum.

use std::collections::BTreeMap;

use crate::{ConflictContext, ConflictRequirer, ConflictSide, Error};

/// `0.3.0` or `v0.3.0` as three numbers compared in order
/// (`docs/dependencies.md`, "Written ourselves").
pub fn version(text: &str) -> Result<[u64; 3], Error> {
    parse(text, 3)
}

/// A nightly tag's base version and date: `v0.3.0-nightly.20240101` is
/// `([0, 3, 0], "20240101"`). The suffix is a literal `-nightly.` plus
/// exactly 8 ASCII digits; anything else is [`Error::BadVersion`], as is
/// a base [`version`] refuses.
pub fn nightly_parts(text: &str) -> Result<([u64; 3], String), Error> {
    let bad = || Error::BadVersion { text: text.into() };
    let (base, date) = text.rsplit_once("-nightly.").ok_or_else(bad)?;
    if date.len() != 8 || !date.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    Ok((version(base).map_err(|_| bad())?, date.to_owned()))
}

/// Whether `have` meets the `need` minimum: a version parses as a stable
/// triple, a nightly tag as its base and date, a candidate as its base and
/// number (`docs/extensions.md`, "Versions"). `need` is a manifest's own
/// statement, so a candidate is refused there. Anything else is
/// [`Error::BadVersion`].
pub(crate) fn at_least(need: &str, have: &str) -> Result<bool, Error> {
    Ok(declared_key(need)? <= version_key(have)?)
}

/// Where a release stands among those on one base, lowest first: nightlies
/// by date, then candidates by number, then the stable release.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum VersionStage {
    /// A nightly, with its eight-digit date.
    Nightly(String),
    /// A candidate, `-rc.<n>`, with its number.
    Candidate(u64),
    /// The stable release.
    Stable,
}

/// A version or minimum as an orderable key: the base triple, then where
/// the release stands on that base. Shared by the resolver's ordering and
/// the record validation, so a record accepts exactly the floors the
/// resolver can order.
pub type VersionKey = ([u64; 3], VersionStage);

/// A candidate's base version and number: `v1.2.0-rc.10` is
/// `([1, 2, 0], 10)`. The base is a full triple and the number is ASCII
/// digits that fit a `u64`; anything else is no candidate.
pub(crate) fn candidate_parts(text: &str) -> Option<([u64; 3], u64)> {
    let (base, number) = text.rsplit_once("-rc.")?;
    if !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((version(base).ok()?, number.parse().ok()?))
}

/// Whether `text` is a candidate version.
pub(crate) fn is_candidate(text: &str) -> bool {
    candidate_parts(text).is_some()
}

/// The version of a running or installed release as an orderable key: a
/// nightly-form version keeps its date and a candidate its number,
/// anything else parses as a stable triple.
pub fn version_key(text: &str) -> Result<VersionKey, Error> {
    if let Some((base, number)) = candidate_parts(text) {
        return Ok((base, VersionStage::Candidate(number)));
    }
    match nightly_parts(text) {
        Ok((base, date)) => Ok((base, VersionStage::Nightly(date))),
        Err(_) => version(text).map(|base| (base, VersionStage::Stable)),
    }
}

/// [`version_key`] for a version a manifest states, such as the Fiber
/// version it needs: the same forms, but never a candidate.
pub(crate) fn declared_key(text: &str) -> Result<VersionKey, Error> {
    if is_candidate(text) {
        return Err(Error::BadVersion { text: text.into() });
    }
    version_key(text)
}

/// A minimum as an orderable key: a correctly shaped nightly form
/// orders with its base triple; a short stable form such as `1.2` fills
/// missing numbers with 0. Anything else is [`Error::BadVersion`]. This
/// is the parser both the resolver and the record validation use: a
/// record floor counts exactly when it orders here.
pub fn minimum(text: &str) -> Result<VersionKey, Error> {
    if let Ok((base, date)) = nightly_parts(text) {
        return Ok((base, VersionStage::Nightly(date)));
    }
    parse(text, 1).map(|base| (base, VersionStage::Stable))
}

/// One minimum on an extension, by where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Want {
    /// A manifest dependency or a record's floor: never a candidate.
    Declared(String),
    /// A version already installed or being installed: may be a candidate.
    Installed(String),
}

impl Want {
    fn text(&self) -> &str {
        match self {
            Self::Declared(text) | Self::Installed(text) => text,
        }
    }

    fn key(&self) -> Result<VersionKey, Error> {
        match self {
            Self::Declared(text) => minimum(text),
            Self::Installed(text) if is_candidate(text) => version_key(text),
            Self::Installed(text) => minimum(text),
        }
    }
}

fn parse(text: &str, least: usize) -> Result<[u64; 3], Error> {
    let bad = || Error::BadVersion { text: text.into() };
    let mut out = [0; 3];
    let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
    let mut seen = 0;
    for slot in &mut out {
        match parts.next() {
            Some(p) => *slot = p.parse().map_err(|_| bad())?,
            None => break,
        }
        seen += 1;
    }
    if seen < least || parts.next().is_some() {
        return Err(bad());
    }
    Ok(out)
}

/// The tags that are versions, lowest first; equal versions by tag text.
fn versions(tags: &[String]) -> Vec<([u64; 3], &String)> {
    let mut found: Vec<_> = tags
        .iter()
        .filter_map(|t| version(t).ok().map(|v| (v, t)))
        .collect();
    found.sort();
    found
}

/// The newest tag that is a version, for an install or update that names no
/// minimum.
pub(crate) fn newest(tags: &[String]) -> Option<String> {
    versions(tags).last().map(|(_, t)| (*t).clone())
}

/// The tags a minimum can select, lowest first; equal keys by tag text. A
/// nightly tag counts only when some minimum on that extension is itself a
/// nightly, and sorts below the stable release on its base. A candidate tag
/// never counts, nor anything that is no version at all.
fn selectable<'t>(
    wants: &BTreeMap<String, Want>,
    tags: &'t [String],
) -> Vec<(VersionKey, &'t String)> {
    let nightly_floor = wants.values().any(|min| nightly_parts(min.text()).is_ok());
    let mut found: Vec<_> = tags
        .iter()
        .filter_map(|tag| version_key(tag).ok().map(|key| (key, tag)))
        .filter(|((_, stage), _)| match stage {
            VersionStage::Stable => true,
            VersionStage::Nightly(_) => nightly_floor,
            VersionStage::Candidate(_) => false,
        })
        .collect();
    found.sort();
    found
}

fn conflict_side(requirer: &str, minimum: &str) -> ConflictSide {
    let requirer = match requirer {
        "this request" => ConflictRequirer::ThisRequest,
        "your install" => ConflictRequirer::YourInstall,
        "your update" => ConflictRequirer::YourUpdate,
        name => ConflictRequirer::Extension(name.to_owned()),
    };
    ConflictSide {
        requirer,
        minimum: minimum.to_owned(),
    }
}

/// The highest minimum in `wants` (requirer to minimum), as an orderable
/// key. Minimums of two major versions
/// stop with both named.
fn floor(name: &str, wants: &BTreeMap<String, Want>) -> Result<VersionKey, Error> {
    // The empty floor sorts below every valid minimum: a nightly sorts
    // below every other release on the same base, and the empty date
    // sorts below any eight-digit one, so the first minimum
    // always wins the `max` below, including `0.0.0-nightly.YYYYMMDD`.
    let mut floor = ([0; 3], VersionStage::Nightly(String::new()));
    let mut first: Option<(&String, &str, u64)> = None;
    for (requirer, want) in wants {
        let v = want.key()?;
        let min = want.text();
        match first {
            Some((a, a_min, major)) if major != v.0[0] => {
                return Err(Error::MajorConflict {
                    name: name.into(),
                    a: Box::new(conflict_side(a, a_min)),
                    b: Box::new(conflict_side(requirer, min)),
                    context: ConflictContext::Resolution,
                });
            }
            Some(_) => {}
            None => first = Some((requirer, min, v.0[0])),
        }
        floor = floor.max(v);
    }
    Ok(floor)
}

/// Whether the version `have` meets every minimum in `wants`: a
/// correctly shaped nightly form orders below the stable release on
/// its base, exactly as the minima do. A `have` that is no version at
/// all stays a miss, so the update restages it.
pub(crate) fn meets(name: &str, have: &str, wants: &BTreeMap<String, Want>) -> Result<bool, Error> {
    let floor = floor(name, wants)?;
    let Ok(have) = version_key(have) else {
        return Ok(false);
    };
    Ok(have >= floor && have.0[0] == floor.0[0])
}

/// Whether the version being installed, `have`, meets every minimum
/// installed extensions state for it: a different major version stops with
/// both named, and a lower one is an error too.
pub(crate) fn root_meets(
    name: &str,
    have: &str,
    wants: &BTreeMap<String, Want>,
) -> Result<(), Error> {
    let mut all = wants.clone();
    all.insert("this request".into(), Want::Installed(have.into()));
    floor(name, &all)?;
    if meets(name, have, wants)? {
        return Ok(());
    }
    Err(no_version(name, wants))
}

/// No tag, or the version at hand, meets the highest minimum in `wants`.
fn no_version(name: &str, wants: &BTreeMap<String, Want>) -> Error {
    Error::NoVersion {
        name: name.into(),
        needs: wants
            .values()
            .max_by_key(|m| m.key().ok())
            .map(|m| m.text().to_owned())
            .unwrap_or_default(),
    }
}

/// The newest tag within the major version every minimum in `wants`
/// accepts: the update-everything choice for one installed extension.
/// No constraints means the newest tag, as for an install that names no
/// minimum. A minimum no tag meets, or two major versions, fails as for
/// an ordinary dependency.
pub(crate) fn newest_within(
    name: &str,
    wants: &BTreeMap<String, Want>,
    tags: &[String],
) -> Result<String, Error> {
    if wants.is_empty() {
        return newest(tags).ok_or_else(|| Error::NoTag { name: name.into() });
    }
    let floor = floor(name, wants)?;
    selectable(wants, tags)
        .into_iter()
        .rev()
        .find(|(key, _)| *key >= floor && key.0[0] == floor.0[0])
        .map(|(_, t)| t.clone())
        .ok_or_else(|| no_version(name, wants))
}

/// The lowest tag at or above every minimum in `wants`; the newest tag is
/// not taken unless a minimum asks for it.
pub(crate) fn pick(
    name: &str,
    wants: &BTreeMap<String, Want>,
    tags: &[String],
) -> Result<String, Error> {
    let floor = floor(name, wants)?;
    selectable(wants, tags)
        .into_iter()
        .find(|(key, _)| *key >= floor && key.0[0] == floor.0[0])
        .map(|(_, t)| t.clone())
        .ok_or_else(|| no_version(name, wants))
}

/// The tag an update may move an extension installed at `have` to, given
/// what its tag search `found`. No tag search picks a candidate, so for an
/// installed candidate the search can find nothing, or only something no
/// newer: then it stays as it is (`None`). Every other result, and every
/// result for any other installed version, passes through.
pub(crate) fn moves_to(have: &str, found: Result<String, Error>) -> Result<Option<String>, Error> {
    if !is_candidate(have) {
        return found.map(Some);
    }
    match found {
        Ok(tag) => Ok(version_key(&tag)?
            .cmp(&version_key(have)?)
            .is_gt()
            .then_some(tag)),
        Err(Error::NoTag { .. } | Error::NoVersion { .. }) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[path = "resolve_tests.rs"]
mod tests;

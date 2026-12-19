//! Putting a release's docs and first-party extensions in place in Fiber
//! home: the internal step `install.sh` runs (`docs/releasing.md`,
//! "Installing"). Every download and check finishes, in a scratch
//! directory, before anything in Fiber home is created, written or removed.
//! Then, under the extensions lock, each extension is staged beside
//! `extensions/` and the docs beside `docs/`, the extensions are renamed into
//! place, then the docs.

mod unpack;

use std::fs::{self, DirBuilder};
use std::io::{self, ErrorKind};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use contract::clock::Clock;

use crate::Error;
use crate::install::{
    Provenance, Record, Scratch, check, commit_all, copy, io, remove, remove_stale_dirs,
    stage_under_short, unique_name,
};
use crate::installed::lock;
use crate::prepare::{Observe, download_observed};
use unpack::{LIMITS, unpack};

/// The release's docs archive.
pub(crate) const DOCS: &str = "fiber-docs.tar.gz";
/// The release's first-party extensions archive.
pub(crate) const EXTENSIONS: &str = "fiber-extensions.tar.gz";

/// The release whose docs and first-party extensions are put in place.
#[derive(Debug, Clone)]
pub struct Release {
    /// Where releases are published, such as
    /// `https://github.com/aakshintala/fiber/releases`.
    pub base: String,
    /// The release's version, which is the running binary's own, such as
    /// `0.3.0`.
    pub version: String,
    /// The commit the binary was built from, recorded as each extension's
    /// `source.commit`.
    pub commit: String,
}

/// Downloads `file` from the release and its `.sha256`, checks the bytes
/// against the checksum file, and returns the bytes. A download failure
/// names the file; a mismatch is [`Error::ArchiveChecksum`] naming the
/// archive. The observed entry writes one `extension_release` line per
/// GET on `observe`.
pub(crate) fn fetch_verified_observed(
    release: &Release,
    file: &str,
    observe: &Observe<'_>,
) -> Result<Vec<u8>, Error> {
    let fetched = fetch_observed(release, file, observe)?;
    verify(release, file, &fetched)?;
    Ok(fetched.bytes)
}

/// Unpacks the release archive `archive` into `into`, an empty directory
/// the caller made, holding the unpack to [`unpack`]'s limits. A refusal
/// is [`Error::BadArchive`] naming the archive.
pub(crate) fn unpack_release_archive(archive: &[u8], into: &Path, name: &str) -> Result<(), Error> {
    unpack(archive, into, name, &LIMITS)
}

/// Unpacks the release's docs archive into the scratch directory and
/// copies it to a fresh staging directory beside `docs/`, returning the
/// fresh directory. An archive holding no entries is [`Error::BadArchive`]
/// naming the docs archive, before anything in Fiber home is created.
pub(crate) fn stage_docs_from(
    home: &Path,
    archive: &[u8],
    scratch: &Path,
) -> Result<PathBuf, Error> {
    let into = scratch.join("docs");
    let mut builder = DirBuilder::new();
    builder.mode(0o700).create(&into).map_err(io(&into))?;
    unpack(archive, &into, DOCS, &LIMITS)?;
    if into.read_dir().map_err(io(&into))?.next().is_none() {
        return Err(bad(DOCS, "holds no entries".into()));
    }
    let fresh = home.join(format!("{}.new", unique_name(".docs")));
    remove(&fresh)?;
    copy(&into, &fresh)?;
    Ok(fresh)
}

/// Swaps staged docs `fresh` into `docs/` in Fiber home, keeping the
/// previous docs when the swap cannot be finished.
pub(crate) fn swap_docs_in(home: &Path, fresh: &Path) -> Result<(), Error> {
    let old = home.join(format!("{}.old", unique_name(".docs")));
    swap_docs(fresh, &config::docs_dir(home), &old, &|from, to| {
        fs::rename(from, to)
    })
}

/// Puts the release's docs at `docs/` when it is absent: downloads and
/// checks the docs archive, unpacks it and swaps it in. A present `docs/`
/// is left alone without any download. The observed entry carries the
/// downloads' lines; [`install_docs_if_missing`] stays silent.
pub fn install_docs_if_missing(home: &Path, release: &Release) -> Result<(), Error> {
    install_docs_if_missing_observed(
        home,
        release,
        &Observe {
            debug: None,
            clock: &support::clock::System,
        },
    )
}

/// As [`install_docs_if_missing`], writing the downloads' lines on
/// `observe`.
pub fn install_docs_if_missing_observed(
    home: &Path,
    release: &Release,
    observe: &Observe<'_>,
) -> Result<(), Error> {
    if fs::symlink_metadata(config::docs_dir(home)).is_ok() {
        return Ok(());
    }
    let scratch = Scratch::in_fetch_dir(home, "fiber-release-docs")?;
    let archive = fetch_verified_observed(release, DOCS, observe)?;
    let fresh = stage_docs_from(home, &archive, scratch.path())?;
    swap_docs_in(home, &fresh)
}

/// The newest stable release tag: the tag `releases/latest` redirects
/// to. Returns `None` when that redirect path matches the configured
/// `web_base` path joined to `/releases`, with no tag. A fetch failure is
/// [`Error::Download`] naming the URL. The redirect target is read, never
/// the body. The observed entry carries one line per actual request,
/// including each redirect; [`latest_stable_tag`] stays silent.
pub fn latest_stable_tag(web_base: &str) -> Result<Option<String>, Error> {
    latest_stable_tag_observed(
        web_base,
        &Observe {
            debug: None,
            clock: &support::clock::System,
        },
    )
}

/// As [`latest_stable_tag`], writing one line per actual request on `observe`.
pub fn latest_stable_tag_observed(
    web_base: &str,
    observe: &Observe<'_>,
) -> Result<Option<String>, Error> {
    let url = format!("{}/releases/latest", web_base.trim_end_matches('/'));
    let agent = crate::prepare::agent(ureq::Proxy::try_from_env(), net::LIMITS);
    let observed = crate::prepare::get_observed("stable", &url, &agent, observe, true)?;
    observe.line(
        &observed.url.to_string(),
        observed.start,
        observed.headers,
        Some(observed.response.status().as_u16()),
        0,
        true,
    );
    let path = observed.url.path();
    let no_release_path = web_base
        .parse::<ureq::http::Uri>()
        .ok()
        .map(|base| format!("{}/releases", base.path().trim_end_matches('/')));
    if no_release_path.as_deref() == Some(path.trim_end_matches('/')) {
        return Ok(None);
    }
    Ok(Some(path.rsplit('/').next().unwrap_or_default().to_owned()))
}

/// The exact commit behind the release tag `tag`, fetched from GitHub's
/// repository API. The endpoint and response failures are
/// [`Error::Download`]s named by their URL; `observe` records the GET.
pub(crate) fn fetch_tag_commit_observed(
    api_base: &str,
    tag: &str,
    observe: &Observe<'_>,
) -> Result<String, Error> {
    let url = format!("{}/commits/{tag}", api_base.trim_end_matches('/'));
    let invalid = |why: String| Error::Download {
        name: "release commit".into(),
        why: format!("{url}: {why}"),
    };
    let bytes = download_observed("release commit", &url, observe)?;
    let response: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|error| invalid(error.to_string()))?;
    let Some(commit) = response.get("sha").and_then(serde_json::Value::as_str) else {
        return Err(invalid("the response has no string `sha`".into()));
    };
    if ![40, 64].contains(&commit.len()) {
        return Err(invalid("the `sha` is not 40 or 64 characters".into()));
    }
    if !commit
        .bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(invalid("the `sha` is not lowercase hexadecimal".into()));
    }
    Ok(commit.to_owned())
}

/// The commit behind a selected Fiber release tag, writing the lookup to
/// `observe`.
pub fn fetch_release_tag_commit_observed(
    api_base: &str,
    tag: &str,
    observe: &Observe<'_>,
) -> Result<String, Error> {
    fetch_tag_commit_observed(api_base, tag, observe)
}

/// The newest nightly release tag the release list names: the maximum
/// over (base version, date) across entries whose tag matches
/// `vMAJOR.MINOR.PATCH-nightly.YYYYMMDD` with `prerelease` true and
/// `draft` false. Anything else in the list is skipped; no match is
/// [`Error::NoNightly`] naming the channel, and a list that cannot be
/// fetched or read is [`Error::Download`] naming the nightly list's URL.
/// The observed entry carries the list's line; [`fetch_nightly_tag`]
/// stays silent.
pub fn fetch_nightly_tag(api_base: &str) -> Result<String, Error> {
    fetch_nightly_tag_observed(
        api_base,
        &Observe {
            debug: None,
            clock: &support::clock::System,
        },
    )
}

/// As [`fetch_nightly_tag`], writing the list's line on `observe`.
pub fn fetch_nightly_tag_observed(api_base: &str, observe: &Observe<'_>) -> Result<String, Error> {
    use crate::resolve::nightly_parts;
    let url = format!("{}/releases?per_page=100", api_base.trim_end_matches('/'));
    let bytes = download_observed("nightly", &url, observe)?;
    let list: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|err| Error::Download {
            name: "nightly".into(),
            why: format!("{url}: {err}"),
        })?;
    let Some(entries) = list.as_array() else {
        return Err(Error::Download {
            name: "nightly".into(),
            why: format!("{url}: the release list is not an array"),
        });
    };
    let mut best: Option<([u64; 3], String, String)> = None;
    for entry in entries {
        let (Some(tag), Some(true), Some(false)) = (
            entry.get("tag_name").and_then(|tag| tag.as_str()),
            entry.get("prerelease").and_then(|flag| flag.as_bool()),
            entry.get("draft").and_then(|flag| flag.as_bool()),
        ) else {
            continue;
        };
        let Ok((base, date)) = nightly_parts(tag) else {
            continue;
        };
        let newer = best.as_ref().is_none_or(|(held_base, held_date, _)| {
            (base, date.clone()) > (*held_base, held_date.clone())
        });
        if newer {
            best = Some((base, date, tag.to_owned()));
        }
    }
    best.map(|(_, _, tag)| tag).ok_or_else(|| Error::NoNightly {
        url,
        why: "the release list holds no matching pre-release".into(),
    })
}
/// SHA-256, unpacks and checks them, then puts each first-party extension
/// in place under `extensions/` and the docs at `docs/` in Fiber home,
/// creating Fiber home if it is missing. Returns each extension installed,
/// by full name, sorted. A failure before the first rename leaves Fiber
/// home as it was.
pub fn install_release(
    home: &Path,
    release: &Release,
    clock: &dyn Clock,
) -> Result<Vec<String>, Error> {
    install_release_observed(
        home,
        release,
        clock,
        &Observe {
            debug: None,
            clock: &support::clock::System,
        },
    )
}

/// As [`install_release`], writing the downloads' lines on `observe`.
pub fn install_release_observed(
    home: &Path,
    release: &Release,
    clock: &dyn Clock,
    observe: &Observe<'_>,
) -> Result<Vec<String>, Error> {
    install_release_with(
        home,
        release,
        clock,
        &|from, to| fs::rename(from, to),
        observe,
    )
}

/// [`install_release`], with the rename the extensions commit and the docs
/// swap use.
pub(crate) fn install_release_with(
    home: &Path,
    release: &Release,
    clock: &dyn Clock,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
    observe: &Observe<'_>,
) -> Result<Vec<String>, Error> {
    let missing = missing_dirs(&config::fetch_scratch_dir(home));
    let mut reached_home = false;
    let result = install_release_checked(home, release, clock, rename, observe, &mut reached_home);
    if !reached_home {
        // `docs/releasing.md`, "Updating": a failure before the first
        // rename changes nothing, so the empty directories the fetch scratch
        // made go too. The scratch itself was dropped when the checked
        // install returned.
        remove_empty_dirs(&missing);
    }
    result
}

/// The directories from `dir` up to the topmost one that does not exist,
/// deepest first. An existing directory, or a path that cannot be read, ends
/// the list.
fn missing_dirs(dir: &Path) -> Vec<PathBuf> {
    dir.ancestors()
        .take_while(|path| {
            matches!(
                fs::symlink_metadata(path),
                Err(e) if e.kind() == ErrorKind::NotFound
            )
        })
        .map(Path::to_path_buf)
        .collect()
}

/// Removes each of `dirs` in order with `remove_dir`, never recursively. A
/// directory already gone is skipped; a directory that is not empty, or any
/// other failure, ends the walk: a concurrent first install owns what is
/// left, and the caller's own error is the one to report.
fn remove_empty_dirs(dirs: &[PathBuf]) {
    for dir in dirs {
        match fs::remove_dir(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => return,
        }
    }
}

fn install_release_checked(
    home: &Path,
    release: &Release,
    clock: &dyn Clock,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
    observe: &Observe<'_>,
    reached_home: &mut bool,
) -> Result<Vec<String>, Error> {
    let docs = fetch_observed(release, DOCS, observe)?;
    let extensions = fetch_observed(release, EXTENSIONS, observe)?;
    verify(release, DOCS, &docs)?;
    verify(release, EXTENSIONS, &extensions)?;
    let scratch = Scratch::in_fetch_dir(home, "fiber-release")?;
    let docs_dir = unpack_into(&scratch, &docs.bytes, DOCS, "docs")?;
    if fs::read_dir(&docs_dir)
        .map_err(io(&docs_dir))?
        .next()
        .is_none()
    {
        return Err(bad(DOCS, "holds no entries".into()));
    }
    let extensions_dir = unpack_into(&scratch, &extensions.bytes, EXTENSIONS, "extensions")?;
    let members = layout(&extensions_dir, &release.version)?;

    *reached_home = true;
    config::create_fiber_home(home)?;
    let _lock = lock(home, clock)?;
    let mut staging = Staging(Vec::new());
    let mut staged = Vec::new();
    let mut names = Vec::new();
    for (short, name) in &members {
        let record = Record {
            name: name.clone(),
            provenance: Provenance::Git {
                commit: release.commit.clone(),
            },
            version: release.version.clone(),
            requested: true,
            floor: None,
        };
        let source = extensions_dir.join(short);
        let (_, _, paths) = stage_under_short(home, &source, short, &record)?;
        staging.0.push(paths.fresh.clone());
        staged.push(paths);
        names.push(name.clone());
    }
    let stem = unique_name(".docs");
    let fresh = home.join(format!("{stem}.new"));
    let old = home.join(format!("{stem}.old"));
    remove(&fresh)?;
    staging.0.push(fresh.clone());
    copy(&docs_dir, &fresh)?;
    commit_all(&staged, rename, |_, _| Ok(()))?;
    swap_docs(&fresh, &config::docs_dir(home), &old, rename)?;
    // A newly named member commits under its short, so the slugged
    // directory an older install used is stale. A stale directory that
    // cannot be removed fails the install, so success leaves one
    // directory.
    remove_stale_dirs(home, &members)?;
    names.sort();
    Ok(names)
}

/// The staging directories this call made, removed when it ends. A
/// successful rename has already moved each one away.
struct Staging(Vec<PathBuf>);

impl Drop for Staging {
    fn drop(&mut self) {
        for dir in &self.0 {
            remove(dir).unwrap_or(());
        }
    }
}

/// One release file and its `.sha256` file, downloaded: one
/// `extension_release` line per GET on `observe`.
struct Fetched {
    bytes: Vec<u8>,
    sha256: Vec<u8>,
}

fn fetch_observed(release: &Release, file: &str, observe: &Observe<'_>) -> Result<Fetched, Error> {
    let sum = format!("{file}.sha256");
    Ok(Fetched {
        bytes: download_observed(file, &url(&release.base, &release.version, file), observe)?,
        sha256: download_observed(&sum, &url(&release.base, &release.version, &sum), observe)?,
    })
}

/// Checks a downloaded archive against its `.sha256` file.
fn verify(release: &Release, file: &str, fetched: &Fetched) -> Result<(), Error> {
    let sum = format!("{file}.sha256");
    let expected = std::str::from_utf8(&fetched.sha256)
        .ok()
        .and_then(expected_digest)
        .ok_or_else(|| {
            bad(
                &sum,
                "does not start with a SHA-256 of 64 hex digits".into(),
            )
        })?;
    let got = support::sha256_hex(&fetched.bytes);
    if got != expected {
        return Err(Error::ArchiveChecksum {
            archive: file.into(),
            url: url(&release.base, &release.version, file),
        });
    }
    Ok(())
}

/// Where a release file is: `<base>/download/v<version>/<file>`.
pub(crate) fn url(base: &str, version: &str, file: &str) -> String {
    format!("{}/download/v{version}/{file}", base.trim_end_matches('/'))
}

/// The digest a `.sha256` file holds: its first whitespace-separated field,
/// which must be exactly 64 hex digits in either case, lowercased. That
/// reads a bare digest and `sha256sum`'s `<digest>  <name>`.
pub(crate) fn expected_digest(text: &str) -> Option<String> {
    let field = text.split_whitespace().next()?;
    (field.len() == 64 && field.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| field.to_ascii_lowercase())
}

fn bad(archive: &str, why: String) -> Error {
    Error::BadArchive {
        archive: archive.into(),
        why,
    }
}

/// The first-party address the archive member `short` must name exactly
/// (`docs/extensions.md`, "Names"): every package under `providers/` or
/// `extensions/` in Fiber's own repository has one.
fn first_party_name(kind: &str, short: &str) -> String {
    format!("github.com/aakshintala/fiber/{kind}/{short}")
}

/// Whether `short` can name an archive member: the characters the short
/// names this binary knows use, with no path separator, leading dot or
/// parent.
fn is_valid_short(short: &str) -> bool {
    !short.is_empty()
        && short
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Checks the extensions archive's top level: only directories, each a
/// first-party member whose manifest names that member, declares no
/// binaries and no install step, and passes every check staging makes.
/// Returns each member's short directory name with its manifest's full
/// name, sorted by directory name. A member the running binary does not
/// know counts as first-party when its name is valid and its manifest
/// names exactly the first-party address of its directory, so a release
/// can add one without the binary knowing its name.
pub(crate) fn layout(dir: &Path, fiber_version: &str) -> Result<Vec<(String, String)>, Error> {
    let mut members = Vec::new();
    for entry in fs::read_dir(dir).map_err(io(dir))? {
        let entry = entry.map_err(io(dir))?;
        let path = entry.path();
        let short = entry.file_name().to_string_lossy().into_owned();
        let refuse = |why: &str| bad(EXTENSIONS, format!("`{short}` {why}"));
        if !fs::symlink_metadata(&path).map_err(io(&path))?.is_dir() {
            return Err(refuse("at the top level is not a directory"));
        }
        let name = config::full_name(&short);
        if name != short {
            let (manifest, _) = check(&path, fiber_version)?;
            if manifest.name != name {
                return Err(refuse(&format!(
                    "holds a manifest that names `{}`",
                    manifest.name
                )));
            }
            if !manifest.binaries.is_empty() || manifest.install.is_some() {
                return Err(refuse("declares binaries or an install step"));
            }
            members.push((short, name));
            continue;
        }
        if !is_valid_short(&short) {
            return Err(refuse("is not a first-party extension's short name"));
        }
        // Only the archive's own manifest can say an unknown member is
        // first-party, and a manifest that cannot be read says nothing.
        if config::read_manifest(&path).is_err() {
            return Err(refuse("is not a first-party extension's short name"));
        }
        let (manifest, _) = check(&path, fiber_version)?;
        if manifest.name != first_party_name("extensions", &short)
            && manifest.name != first_party_name("providers", &short)
        {
            return Err(refuse("is not a first-party extension's short name"));
        }
        if !manifest.binaries.is_empty() || manifest.install.is_some() {
            return Err(refuse("declares binaries or an install step"));
        }
        members.push((short, manifest.name.clone()));
    }
    if members.is_empty() {
        return Err(bad(EXTENSIONS, "holds no extension".into()));
    }
    members.sort();
    Ok(members)
}

/// Moves `fresh` to `target`. A previous `target` is moved to `old` first,
/// moved back if `fresh` cannot take its place, and removed once it has. If
/// it cannot be moved back either, it stays at `old`, and the error names
/// it.
fn swap_docs(
    fresh: &Path,
    target: &Path,
    old: &Path,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> Result<(), Error> {
    let replacing = match fs::symlink_metadata(target) {
        Ok(_) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(io(target)(e)),
    };
    if replacing {
        rename(target, old).map_err(io(target))?;
    }
    if let Err(e) = rename(fresh, target) {
        let error = io(target)(e);
        if replacing && rename(old, target).is_err() {
            return Err(Error::Rollback {
                why: error.to_string(),
                stuck: vec![old.to_path_buf()],
            });
        }
        return Err(error);
    }
    if replacing {
        remove(old)?;
    }
    Ok(())
}

/// Unpacks `archive` into a new `<scratch>/<sub>/`.
fn unpack_into(scratch: &Scratch, archive: &[u8], name: &str, sub: &str) -> Result<PathBuf, Error> {
    let into = scratch.path().join(sub);
    let mut builder = DirBuilder::new();
    builder.mode(0o700).create(&into).map_err(io(&into))?;
    unpack(archive, &into, name, &LIMITS)?;
    Ok(into)
}

#[cfg(test)]
#[path = "release_tests.rs"]
mod tests;

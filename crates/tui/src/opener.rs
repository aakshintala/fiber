//! Opening links (`docs/tui.md`, "Links"): which destinations a click may
//! open, and which program opens them. A web destination names `http`,
//! `https` or `mailto` and carries no whitespace or control character. A
//! file destination is a path or a local `file://` URL ending in one of
//! [`DOCUMENTS`]; only its form is read here, and `app::links` checks the
//! file itself at the click. Either fits in 2,048 bytes; anything else draws
//! as text with no target. A click runs `open` or `xdg-open` on the
//! terminal's machine ([`command`] gives the order); over SSH or with no
//! opener it copies instead.

use std::ffi::OsString;
use std::path::Path;

/// The longest destination a click opens.
const MAX_URL: usize = 2_048;

/// Whether `url` may open on click: scheme `http`, `https` or `mailto` in
/// any case, no whitespace or control character, at most 2,048 bytes.
pub(crate) fn valid(url: &str) -> bool {
    if url.is_empty() || url.len() > MAX_URL {
        return false;
    }
    if url.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return false;
    }
    let Some((scheme, _)) = url.split_once(':') else {
        return false;
    };
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "mailto"
    )
}

/// The extensions of the files a link may open, in any case. A link is the
/// model's text and an opener can run a script or an app, so nothing else.
const DOCUMENTS: &[&str] = &[
    "html", "htm", "pdf", "png", "jpg", "jpeg", "gif", "webp", "svg", "txt", "md",
];

/// Whether a link to `dest` draws as a link.
pub(crate) fn opens(dest: &str) -> bool {
    valid(dest) || file_path(dest).is_some()
}

/// Whether `path` ends in one of [`DOCUMENTS`].
pub(crate) fn document(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            DOCUMENTS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

/// The file a destination names, as written: an absolute, `~/` or relative
/// path, or a `file://` URL with an empty or `localhost` host, less any
/// `#fragment` and `:line` or `:line:column`, percent-decoded. None for
/// another scheme or a file not in [`DOCUMENTS`]. Reads no disk.
pub(crate) fn file_path(dest: &str) -> Option<String> {
    if dest.len() > MAX_URL {
        return None;
    }
    let mut path = dest.split_once('#').map_or(dest, |(path, _)| path);
    for _ in 0..2 {
        if let Some((head, line)) = path.rsplit_once(':')
            && !line.is_empty()
            && line.bytes().all(|byte| byte.is_ascii_digit())
        {
            path = head;
        }
    }
    if let Some((scheme, rest)) = path.split_once(':')
        && scheme.eq_ignore_ascii_case("file")
    {
        let rest = rest.strip_prefix("//")?;
        let (host, _) = rest.split_once('/')?;
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            return None;
        }
        path = rest.strip_prefix(host)?;
    } else if path.split_once(':').is_some_and(|(scheme, _)| {
        scheme
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "+-.".contains(ch))
    }) {
        return None;
    }
    let path = decode(path)?;
    if path.chars().any(char::is_control) || !document(Path::new(&path)) {
        return None;
    }
    Some(path)
}

/// `text` with each `%xx` decoded; a `%` not followed by two hex digits
/// stays. None when the bytes are not UTF-8.
fn decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        let escaped = tail
            .split_at_checked(2)
            .filter(|(hex, _)| first == b'%' && hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|(hex, after)| {
                let hex = std::str::from_utf8(hex).ok()?;
                Some((u8::from_str_radix(hex, 16).ok()?, after))
            });
        let (byte, after) = escaped.unwrap_or((first, tail));
        out.push(byte);
        rest = after;
    }
    String::from_utf8(out).ok()
}

/// The program that opens a URL: none over SSH, else on macOS `open` then
/// `xdg-open`, elsewhere `xdg-open` then `open` (on Ubuntu `open` can be
/// run-mailcap, which does not open links), else none. It runs as
/// [`crate::helper::spawn_detached`] runs a copy: its own thread and process
/// group, never a shell, never waited on.
pub(crate) fn command(
    env: impl Fn(&str) -> Option<OsString>,
    exists: impl Fn(&str) -> bool,
) -> Option<Vec<&'static str>> {
    command_for(env, exists, cfg!(target_os = "macos"))
}

/// [`command`] for macOS or not, so a test reaches both orders on one host.
fn command_for(
    env: impl Fn(&str) -> Option<OsString>,
    exists: impl Fn(&str) -> bool,
    macos: bool,
) -> Option<Vec<&'static str>> {
    if env("SSH_CONNECTION").is_some() || env("SSH_TTY").is_some() {
        return None;
    }
    let order = if macos {
        ["open", "xdg-open"]
    } else {
        ["xdg-open", "open"]
    };
    order
        .into_iter()
        .find(|name| exists(name))
        .map(|name| vec![name])
}

#[cfg(test)]
#[path = "opener_tests.rs"]
mod tests;

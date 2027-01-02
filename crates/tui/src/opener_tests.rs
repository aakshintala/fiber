//! Tests for which destinations open and which program opens them
//! (`docs/tui.md`, "Links").

use std::ffi::OsString;

use super::{MAX_URL, command, command_for, valid};

/// No environment variable set.
fn no_env(_: &str) -> Option<OsString> {
    None
}

#[test]
fn valid_names_its_schemes() {
    for url in [
        "http://example.com",
        "https://example.com/a?b=c#d",
        "mailto:someone@example.com",
        "HTTP://EXAMPLE.COM",
        "HTTPS://example.com",
        "MAILTO:someone@example.com",
        "HtTp://example.com",
    ] {
        assert!(valid(url), "{url:?}");
    }
    for url in [
        "ftp://example.com",
        "file:///etc/hosts",
        "javascript:alert(1)",
        "example.com",
        "/relative/path",
        "relative",
        "",
        "http//example.com",
        "://example.com",
    ] {
        assert!(!valid(url), "{url:?}");
    }
}

#[test]
fn valid_refuses_whitespace_and_controls() {
    for url in [
        "http://example.com/a b",
        "http://example.com/\tleading",
        "http://example.com\n",
        "mailto:some one@example.com",
        "http://example.com/\u{7f}",
        "http://example.com/\u{0}",
    ] {
        assert!(!valid(url), "{url:?}");
    }
}

#[test]
fn valid_caps_the_length_at_2048_bytes() {
    let base = "http://example.com/";
    let exact = format!("{base}{}", "a".repeat(MAX_URL - base.len()));
    assert_eq!(exact.len(), MAX_URL);
    assert!(valid(&exact));
    let over = format!("{exact}a");
    assert_eq!(over.len(), MAX_URL + 1);
    assert!(!valid(&over));
}

#[test]
fn the_opener_prefers_each_platforms_own_program() {
    for (macos, first, other) in [(true, "open", "xdg-open"), (false, "xdg-open", "open")] {
        assert_eq!(command_for(no_env, |_| true, macos), Some(vec![first]));
        assert_eq!(
            command_for(no_env, |name| name == other, macos),
            Some(vec![other])
        );
        assert_eq!(command_for(no_env, |_| false, macos), None);
    }
}

#[test]
fn the_opener_picks_the_order_of_the_platform_it_was_built_for() {
    let own = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    assert_eq!(command(no_env, |_| true), Some(vec![own]));
}

#[test]
fn a_session_over_ssh_opens_nothing() {
    for var in ["SSH_CONNECTION", "SSH_TTY"] {
        let env = |name: &str| (name == var).then(|| OsString::from("x"));
        assert_eq!(command_for(env, |_| true, true), None, "{var}");
    }
    let other = |name: &str| (name == "TERM").then(|| OsString::from("x"));
    assert_eq!(command_for(other, |_| true, true), Some(vec!["open"]));
}

#[test]
fn a_file_destination_names_a_document_by_its_form() {
    for (dest, path) in [
        ("/a/b.pdf", "/a/b.pdf"),
        ("~/notes.MD", "~/notes.MD"),
        ("docs/shot.Png:4", "docs/shot.Png"),
        ("file:///a/b%20c.txt", "/a/b c.txt"),
        ("FILE://LocalHost/a.svg", "/a.svg"),
        ("a%23b.htm#part", "a#b.htm"),
    ] {
        assert_eq!(super::file_path(dest).as_deref(), Some(path), "{dest}");
    }
    for dest in [
        "run.command",
        "tool.app",
        "file://elsewhere/a.html",
        "ftp://example.com/a.html",
        "javascript:a.html",
        "a%00.html",
        "a.html?x=1",
        "src/main.rs",
    ] {
        assert_eq!(super::file_path(dest), None, "{dest}");
    }
}

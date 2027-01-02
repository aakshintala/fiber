//! Checks that the code matches the rules and tables in the docs: the
//! 800-line report (`docs/code-quality.md`, "Size"), the `unsafe` table in
//! `docs/code-quality.md`, the crate list in `docs/dependencies.md`, and
//! that process signals stay in the guarded helpers, and that child processes
//! start through one function.

use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::durations::{is_ident, is_punct};
use crate::select::is_test_file;

const LINE_CAP: usize = 800;

/// A Rust file in a workspace member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RustFile {
    pub(crate) krate: String,
    /// Relative to the repository.
    pub(crate) path: String,
    /// Relative to the crate.
    pub(crate) rel: String,
    pub(crate) source: String,
}

pub(crate) fn over_cap(files: &[RustFile]) -> Vec<String> {
    files
        .iter()
        .filter(|f| !is_test_file(&f.rel))
        .filter_map(|f| {
            let lines = f.source.matches('\n').count();
            (lines > LINE_CAP).then(|| format!("{}: {lines} lines, over {LINE_CAP}", f.path))
        })
        .collect()
}

/// The ordered-assertion literals the kinds ratchet counts: the literal
/// `assert_eq!(kinds(` and the direct-support `assert_eq!(support::kinds`.
/// Occurrences count, not matching lines, so two call sites on one line
/// both count. Only files under `crates/` count.
const KINDS_LITERAL: &str = "assert_eq!(kinds(";
const SUPPORT_KINDS_LITERAL: &str = "assert_eq!(support::kinds";

/// Every crate may depend on `support`, which holds no domain knowledge.
pub(crate) const SUPPORT_QUOTE: &str = "`support` depends on nothing in the workspace, and every crate may depend on it; the rules below leave it out because it holds no domain knowledge.";

/// Occurrences of each ordered-assertion literal in `files` under `crates/`,
/// as `(kinds, support)`.
pub(crate) fn kinds_counts(files: &[RustFile]) -> (usize, usize) {
    let mut kinds = 0;
    let mut support = 0;
    for f in files.iter().filter(|f| f.path.starts_with("crates/")) {
        kinds += f.source.matches(KINDS_LITERAL).count();
        support += f.source.matches(SUPPORT_KINDS_LITERAL).count();
    }
    (kinds, support)
}

/// Each committed maximum the counts exceed: a converted call site lowers
/// the count, so adding a literal site fails until the maximum is lowered
/// beside the `scripts/check` step with it.
pub(crate) fn kinds_ratchet(files: &[RustFile], max: usize, support_max: usize) -> Vec<String> {
    let (kinds, support) = kinds_counts(files);
    let mut failures = Vec::new();
    if kinds > max {
        failures.push(format!(
            "{kinds} `{KINDS_LITERAL}` occurrences under crates/, above the committed maximum {max}"
        ));
    }
    if support > support_max {
        failures.push(format!(
            "{support} `{SUPPORT_KINDS_LITERAL}` occurrences under crates/, above the committed maximum {support_max}"
        ));
    }
    failures
}

/// Crates only some workspace members may link.
pub(crate) struct Isolation {
    /// The crates kept out of every other member's normal dependency tree.
    pub(crate) crates: &'static [&'static str],
    /// The members that may link them.
    pub(crate) members: &'static [&'static str],
    /// What a failure says after the crate it found.
    pub(crate) why: &'static str,
}

/// The crates only the image child links (`docs/dependencies.md`, "Admitting a crate").
pub(crate) const IMAGE: Isolation = Isolation {
    crates: &["image", "fast_image_resize", "lopdf"],
    members: &["picture", "main"],
    why: "only the image child links image code",
};

/// The crates admitted only for `tui` (`docs/dependencies.md`, "Admitting
/// a crate"): no other Fiber crate depends on them.
pub(crate) const TUI: Isolation = Isolation {
    crates: &["ratatui", "crossterm"],
    members: &["tui", "main"],
    why: "only the terminal links terminal UI code",
};

const CONTRACT_QUOTE: &str = "`contract` depends only on `support`. Every crate except `picture`, `support`, `fakes`, `bench` and `xtask` depends on it.";
const PICTURE_QUOTE: &str = "`picture` depends on nothing in the workspace.";
const CONTRACT_ONLY_QUOTE: &str = "`config` depends only on `contract`.";
const DIAG_CONTRACT_QUOTE: &str = "`diag` depends only on `contract`.";
const LOG_DEPS_QUOTE: &str = "`log` depends on `contract` and `diag`.";
const CORE_DEPENDENTS_QUOTE: &str = "`provider`, `tools`, `mcp`, `jobs` and `extensions` depend on `contract` and never on `loop`, on each other, or on `tui`.";
const EXTENSIONS_CONFIG_QUOTE: &str =
    "`extensions` also depends on `config`, for what an extension reads while it runs";
const TOOLS_CONFIG_QUOTE: &str = "`tools` also depends on `config`, for where a project's protected-path state lives in Fiber home.";
const EXTENSIONS_LOG_QUOTE: &str = "`extensions` also depends on `log`'s reading side, to replay the log to watchers at session end and to derive the project key.";
const LOOP_QUOTE: &str = "`loop` depends on `contract`, `log` and the three seams, and never on `tui`, `doors` or `main`.";
const SHARED_LOG_READ_QUOTE: &str =
    "`hub` and `doors` depend on `contract` and on `log`'s reading side";
const DOORS_CONFIG_NET_QUOTE: &str =
    "`doors` also depends on `config` and `net` for the hub client.";
const TUI_DIAG_QUOTE: &str =
    "`tui` depends on `contract` and on `diag`, which holds the diagnostic writer";
const CLI_QUOTE: &str =
    "`cli` depends on `contract`, `log`, `config`, `doors` and `extensions`, and never on `loop`.";
const WORKTREE_QUOTE: &str = "`worktree` depends only on `contract`";
const WORKTREE_USERS_QUOTE: &str = "`jobs`, `doors` and `cli` may depend on it.";
const NET_QUOTE: &str = "`net` depends only on `contract` and ureq's TLS stack, the crates already in its tree through ureq included";
const NET_USERS_QUOTE: &str =
    "`provider`, `tools`, `mcp`, `extensions` and `doors` may depend on it";
const ROUTING_QUOTE: &str = "`routing` depends on `contract`, `config`, `extensions` and `provider`, and is the only crate that depends on both `extensions` and `provider`; only `main` depends on it.";
const MAIN_QUOTE: &str = "`main` depends on everything, and nothing depends on `main`.";
const FAKES_QUOTE: &str = "`fakes` depends only on `support` in the workspace.";
const FAKES_CONTRACT_QUOTE: &str = "`fakes-contract` depends on `contract`, `support` and `fakes`.";
const BENCH_QUOTE: &str =
    "It takes the Fiber crates it measures through, plus `fakes`, as dev-dependencies only";

/// A direct workspace dependency the architecture doc grants.
pub(crate) struct Calls {
    pub(crate) krate: &'static str,
    pub(crate) depends_on: &'static [&'static str],
    pub(crate) quote: &'static str,
}

/// Test-only workspace crates; additions need a surveyor ruling.
#[cfg(test)]
pub(crate) const TEST_ONLY_CRATES: &[&str] = &["support", "fakes", "xtask", "fakes-contract"];

/// The quoted rules that grant each first-party crate's normal dependencies.
pub(crate) const CALLS: &[Calls] = &[
    Calls {
        krate: "support",
        depends_on: &[],
        quote: SUPPORT_QUOTE,
    },
    Calls {
        krate: "contract",
        depends_on: &[],
        quote: CONTRACT_QUOTE,
    },
    Calls {
        krate: "picture",
        depends_on: &[],
        quote: PICTURE_QUOTE,
    },
    Calls {
        krate: "diag",
        depends_on: &["contract"],
        quote: DIAG_CONTRACT_QUOTE,
    },
    Calls {
        krate: "log",
        depends_on: &["contract"],
        quote: LOG_DEPS_QUOTE,
    },
    Calls {
        krate: "log",
        depends_on: &["diag"],
        quote: LOG_DEPS_QUOTE,
    },
    Calls {
        krate: "config",
        depends_on: &["contract"],
        quote: CONTRACT_ONLY_QUOTE,
    },
    Calls {
        krate: "provider",
        depends_on: &["contract"],
        quote: CORE_DEPENDENTS_QUOTE,
    },
    Calls {
        krate: "tools",
        depends_on: &["contract"],
        quote: CORE_DEPENDENTS_QUOTE,
    },
    Calls {
        krate: "mcp",
        depends_on: &["contract"],
        quote: CORE_DEPENDENTS_QUOTE,
    },
    Calls {
        krate: "jobs",
        depends_on: &["contract"],
        quote: CORE_DEPENDENTS_QUOTE,
    },
    Calls {
        krate: "extensions",
        depends_on: &["contract"],
        quote: CORE_DEPENDENTS_QUOTE,
    },
    Calls {
        krate: "extensions",
        depends_on: &["config"],
        quote: EXTENSIONS_CONFIG_QUOTE,
    },
    Calls {
        krate: "tools",
        depends_on: &["config"],
        quote: TOOLS_CONFIG_QUOTE,
    },
    Calls {
        krate: "extensions",
        depends_on: &["log"],
        quote: EXTENSIONS_LOG_QUOTE,
    },
    Calls {
        krate: "loop",
        depends_on: &["contract", "log"],
        quote: LOOP_QUOTE,
    },
    Calls {
        krate: "tui",
        depends_on: &["contract"],
        quote: TUI_DIAG_QUOTE,
    },
    Calls {
        krate: "hub",
        depends_on: &["contract", "log"],
        quote: SHARED_LOG_READ_QUOTE,
    },
    Calls {
        krate: "doors",
        depends_on: &["contract", "log"],
        quote: SHARED_LOG_READ_QUOTE,
    },
    Calls {
        krate: "doors",
        depends_on: &["config", "net"],
        quote: DOORS_CONFIG_NET_QUOTE,
    },
    Calls {
        krate: "tui",
        depends_on: &["diag"],
        quote: TUI_DIAG_QUOTE,
    },
    Calls {
        krate: "cli",
        depends_on: &["contract", "log", "config", "doors", "extensions"],
        quote: CLI_QUOTE,
    },
    Calls {
        krate: "worktree",
        depends_on: &["contract"],
        quote: WORKTREE_QUOTE,
    },
    Calls {
        krate: "jobs",
        depends_on: &["worktree"],
        quote: WORKTREE_USERS_QUOTE,
    },
    Calls {
        krate: "doors",
        depends_on: &["worktree"],
        quote: WORKTREE_USERS_QUOTE,
    },
    Calls {
        krate: "cli",
        depends_on: &["worktree"],
        quote: WORKTREE_USERS_QUOTE,
    },
    Calls {
        krate: "net",
        depends_on: &["contract"],
        quote: NET_QUOTE,
    },
    Calls {
        krate: "provider",
        depends_on: &["net"],
        quote: NET_USERS_QUOTE,
    },
    Calls {
        krate: "tools",
        depends_on: &["net"],
        quote: NET_USERS_QUOTE,
    },
    Calls {
        krate: "mcp",
        depends_on: &["net"],
        quote: NET_USERS_QUOTE,
    },
    Calls {
        krate: "extensions",
        depends_on: &["net"],
        quote: NET_USERS_QUOTE,
    },
    Calls {
        krate: "doors",
        depends_on: &["net"],
        quote: NET_USERS_QUOTE,
    },
    Calls {
        krate: "routing",
        depends_on: &["contract", "config", "extensions", "provider"],
        quote: ROUTING_QUOTE,
    },
    Calls {
        krate: "main",
        depends_on: &[
            "cli",
            "config",
            "contract",
            "doors",
            "extensions",
            "hub",
            "jobs",
            "log",
            "loop",
            "mcp",
            "net",
            "picture",
            "provider",
            "routing",
            "tools",
            "tui",
            "worktree",
        ],
        quote: MAIN_QUOTE,
    },
    Calls {
        krate: "fakes",
        depends_on: &[],
        quote: FAKES_QUOTE,
    },
    Calls {
        krate: "fakes-contract",
        depends_on: &["contract", "fakes"],
        quote: FAKES_CONTRACT_QUOTE,
    },
    Calls {
        krate: "bench",
        depends_on: &[],
        quote: BENCH_QUOTE,
    },
];

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn section_body_start_line(markdown: &str, heading: &str) -> Option<usize> {
    for (line_number, line) in markdown.lines().enumerate() {
        if !line.starts_with('#') {
            continue;
        }
        let hashes = line
            .chars()
            .take_while(|character| *character == '#')
            .count();
        let Some(rest) = line.get(hashes..) else {
            continue;
        };
        if !rest.starts_with(' ') {
            continue;
        }
        if rest.trim() != heading {
            continue;
        }
        return Some(line_number + 2);
    }
    None
}

/// Each normal workspace edge not granted by a quoted call rule.
pub(crate) fn crate_edges(
    edges: &BTreeSet<(String, String)>,
    calls: &[Calls],
    architecture: &str,
) -> Result<Vec<String>, String> {
    const HEADING: &str = "The call rules";
    let rules = section(architecture, HEADING)
        .ok_or("docs/architecture.md has no \"The call rules\" section")?;
    let body_start = section_body_start_line(architecture, HEADING)
        .ok_or("docs/architecture.md has no \"The call rules\" section")?;
    let mut folded_section = String::new();
    let mut line_starts = Vec::new();
    for (offset, line) in rules.iter().enumerate() {
        let line = collapse_whitespace(line);
        if line.is_empty() {
            continue;
        }
        if !folded_section.is_empty() {
            folded_section.push(' ');
        }
        line_starts.push((folded_section.len(), body_start + offset));
        folded_section.push_str(&line);
    }

    let quotes: BTreeSet<&str> = calls
        .iter()
        .map(|call| call.quote)
        .chain(std::iter::once(SUPPORT_QUOTE))
        .collect();
    let mut quote_lines = BTreeMap::new();
    let mut failures = BTreeSet::new();
    for quote in quotes {
        let folded_quote = collapse_whitespace(quote);
        if let Some(offset) = folded_section.find(&folded_quote) {
            if let Some((_, line)) = line_starts.iter().rev().find(|(start, _)| *start <= offset) {
                quote_lines.insert(quote, *line);
            }
        } else {
            failures.insert(format!(
                "table quote not in docs/architecture.md, \"{HEADING}\": \"{quote}\""
            ));
        }
    }

    for (from, to) in edges {
        let source_rows: Vec<&Calls> = calls.iter().filter(|call| call.krate == from).collect();
        let granted = (to == "support" && from != "support")
            || source_rows
                .iter()
                .any(|call| call.depends_on.contains(&to.as_str()));
        if granted {
            continue;
        }
        if source_rows.is_empty() {
            failures.insert(format!(
                "{from} → {to}: docs/architecture.md, \"{HEADING}\", has no sentence for {from}"
            ));
            continue;
        }

        let mut seen_quotes = BTreeSet::new();
        let row_quotes: Vec<&str> = source_rows
            .iter()
            .filter_map(|call| seen_quotes.insert(call.quote).then_some(call.quote))
            .collect();
        let location = row_quotes
            .iter()
            .find_map(|quote| quote_lines.get(quote))
            .map(|line| format!("docs/architecture.md:{line}"))
            .unwrap_or_else(|| "docs/architecture.md".to_owned());
        let quotes = row_quotes
            .iter()
            .map(|quote| format!("\"{quote}\""))
            .collect::<Vec<_>>()
            .join(" ");
        failures.insert(format!(
            "{from} → {to}: {location}, \"{HEADING}\", does not grant it: {quotes}"
        ));
    }
    Ok(failures.into_iter().collect())
}

/// Each failure where a workspace member's normal dependency tree names
/// one of `rule`'s crates. `trees` pairs a member with the output of `cargo
/// tree -p MEMBER -e normal --prefix none`: one line per crate, the crate's
/// name first. `rule`'s members are exempt.
pub(crate) fn leaks(trees: &[(String, String)], rule: &Isolation) -> Vec<String> {
    let mut failures = BTreeSet::new();
    for (member, tree) in trees {
        if rule.members.contains(&member.as_str()) {
            continue;
        }
        for name in tree
            .lines()
            .filter_map(|line| line.split_whitespace().next())
        {
            if rule.crates.contains(&name) {
                failures.insert(format!(
                    "{member}: its normal dependency tree holds {name}; {}",
                    rule.why
                ));
            }
        }
    }
    failures.into_iter().collect()
}

/// The feature node `cargo tree --prefix depth -e features` prints for
/// serde_json's `preserve_order`, without a deduplication marker.
const PRESERVE_ORDER: &str = "serde_json feature \"preserve_order\"";

/// Each failure where the workspace build enables serde_json's
/// `preserve_order` feature, which `docs/prompt-cache.md` never allows.
/// `tree` is the output of `cargo tree --workspace --target all
/// --all-features -e features,no-build --prefix depth -i serde_json`:
/// every line starts with its depth, so the package lines
/// directly under a `preserve_order` node, one level deeper, are the
/// crates that enabled it. Deeper crates only depend on an enabler.
/// A bare node with no crate under it still fails: the feature is on,
/// so the build is already poisoned.
pub(crate) fn preserve_order(tree: &str) -> Vec<String> {
    let mut enablers = BTreeSet::new();
    let mut nodes = 0;
    let mut depth: Option<usize> = None;
    for line in tree.lines() {
        let digits = line.chars().take_while(|c| c.is_numeric()).count();
        let (line_depth, text) = match line[..digits].parse::<usize>() {
            Ok(line_depth) => (line_depth, line[digits..].trim_end().to_owned()),
            Err(_) => {
                depth = None;
                continue;
            }
        };
        let text = text.strip_suffix("(*)").unwrap_or(&text).trim_end();
        if text == PRESERVE_ORDER {
            nodes += 1;
            depth = Some(line_depth);
            continue;
        }
        if depth.is_some_and(|d| line_depth <= d) {
            depth = None;
        }
        if depth.is_some_and(|d| line_depth == d + 1)
            && let Some(name) = text.split_whitespace().next()
        {
            enablers.insert(format!(
                "{name}: enables serde_json feature \"preserve_order\"; serde_json's preserve_order feature is never enabled (docs/prompt-cache.md)"
            ));
        }
    }
    if !enablers.is_empty() {
        return enablers.into_iter().collect();
    }
    if nodes > 0 {
        return vec![
            "serde_json feature \"preserve_order\" is enabled but no crate in the tree names it; serde_json's preserve_order feature is never enabled (docs/prompt-cache.md)"
                .to_owned(),
        ];
    }
    Vec::new()
}

/// Whether Rust `source` uses the `unsafe` keyword. proc-macro2 tokenises
/// it, so comments, literals and doc comments are never read as code.
pub(crate) fn uses_unsafe(source: &str) -> Result<bool, proc_macro2::LexError> {
    fn walk(stream: TokenStream) -> bool {
        stream.into_iter().any(|tree| match tree {
            TokenTree::Ident(ident) => ident == "unsafe",
            TokenTree::Group(group) => walk(group.stream()),
            TokenTree::Punct(_) | TokenTree::Literal(_) => false,
        })
    }
    Ok(walk(source.parse()?))
}

/// The body of the section under `heading`, up to the next heading of the
/// same or a higher level.
pub(crate) fn section<'a>(markdown: &'a str, heading: &str) -> Option<Vec<&'a str>> {
    let level = |line: &str| {
        let hashes = line.chars().take_while(|c| *c == '#').count();
        (hashes > 0 && line.get(hashes..).is_some_and(|rest| rest.starts_with(' ')))
            .then_some(hashes)
    };
    let mut lines = markdown.lines();
    let start = lines.by_ref().find_map(|line| {
        let hashes = level(line)?;
        (line.get(hashes..).map(str::trim) == Some(heading)).then_some(hashes)
    })?;
    Some(
        lines
            .take_while(|line| level(line).is_none_or(|l| l > start))
            .collect(),
    )
}

fn is_separator(line: &str) -> bool {
    line.contains('-')
        && line.starts_with('|')
        && line.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

/// The cells of every table body row in `lines`.
pub(crate) fn table_rows(lines: &[&str]) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    for line in lines.iter().map(|l| l.trim()) {
        if is_separator(line) {
            rows.pop(); // the header row
        } else if let Some(inner) = line.strip_prefix('|') {
            let inner = inner.strip_suffix('|').unwrap_or(inner);
            rows.push(
                inner
                    .split('|')
                    .map(|cell| cell.trim().to_owned())
                    .collect(),
            );
        }
    }
    rows
}

fn unticked(cell: &str) -> String {
    cell.trim_matches('`').to_owned()
}

/// (crate, file) pairs the `unsafe` table lists.
pub(crate) fn unsafe_table(code_quality: &str) -> Result<BTreeSet<(String, String)>, String> {
    let lines =
        section(code_quality, "`unsafe`").ok_or("docs/code-quality.md has no `unsafe` section")?;
    Ok(table_rows(&lines)
        .iter()
        .filter_map(|cells| match cells.as_slice() {
            [krate, file, ..] if krate != "none yet" => Some((unticked(krate), unticked(file))),
            _ => None,
        })
        .collect())
}

pub(crate) fn unsafe_mismatches(
    files: &[RustFile],
    code_quality: &str,
) -> Result<Vec<String>, String> {
    let mut used = BTreeSet::new();
    for f in files {
        // A file that does not tokenise could hide `unsafe`, so it fails the
        // check rather than being skipped.
        if uses_unsafe(&f.source)
            .map_err(|e| format!("{}: does not tokenise as Rust: {e}", f.path))?
        {
            used.insert((f.krate.clone(), f.path.clone()));
        }
    }
    let listed = unsafe_table(code_quality)?;
    let mut failures: Vec<String> = used
        .difference(&listed)
        .map(|(_, path)| {
            format!("{path}: uses unsafe, but the table in docs/code-quality.md does not list it")
        })
        .collect();
    failures.extend(listed.difference(&used).map(|(krate, path)| {
        format!("{path}: listed for {krate} in docs/code-quality.md, but uses no unsafe")
    }));
    Ok(failures)
}

/// Files that may send a process signal: a trust list, not a per-file
/// test seam. An entry must refuse an id of 1 or less before anything
/// runs: group -1 reaches every process the user owns.
const SIGNAL_ALLOWLIST: &[&str] = &[
    "crates/fakes/src/process_group.rs",
    "crates/main/src/switch/read.rs",
    "crates/support/src/group.rs",
];

pub(crate) fn signal_sites(files: &[RustFile]) -> Vec<String> {
    let mut failures = Vec::new();
    for f in files {
        if SIGNAL_ALLOWLIST.contains(&f.path.as_str()) {
            continue;
        }
        // A file that does not tokenise could hide a signal, so it fails
        // the check rather than being skipped.
        let stream: TokenStream = match f.source.parse() {
            Ok(stream) => stream,
            Err(e) => {
                failures.push(format!("{}: does not tokenise as Rust: {e}", f.path));
                continue;
            }
        };
        let trees: Vec<TokenTree> = stream.into_iter().collect();
        walk_tokens(&f.path, &trees, &mut failures);
    }
    failures
}

/// The one file that starts a child process itself.
const SPAWN_OWNER: &str = "crates/support/src/spawn.rs";

/// Files whose `.status()` is not a process's: each names a process command
/// and also reads a session's status.
const STATUS_ALLOWLIST: &[&str] = &[
    "crates/loop/src/status.rs",
    "crates/tui/src/app/session_views.rs",
];

/// Each direct start of a child process in production code under `crates/`:
/// `.spawn()` with no argument, which a thread's spawn never is, and
/// `.output()` or `.status()` in a file that names a process command.
pub(crate) fn spawn_sites(files: &[RustFile]) -> Vec<String> {
    let production = match production_files(files) {
        Ok(production) => production,
        Err(failure) => return vec![failure],
    };
    let mut failures = Vec::new();
    for file in production {
        if !file.path.starts_with("crates/")
            || file.path.starts_with("crates/fakes-contract/")
            || file.path == SPAWN_OWNER
        {
            continue;
        }
        match direct_starts(file) {
            Ok(starts) => failures.extend(starts),
            Err(failure) => failures.push(failure),
        }
    }
    failures
}

/// Calls that make a pipe, a socket pair or a terminal.
const DESCRIPTOR_CALLS: &[&str] = &[
    "pipe",
    "pipe_with",
    "openpt",
    "posix_openpt",
    "openpty",
    "forkpty",
    "socketpair",
];

/// Whether the token at `i` makes a pipe, a socket pair or a terminal:
/// `io::pipe` and a Unix socket's `pair`, named at all so a function passed
/// by value counts, or a call in [`DESCRIPTOR_CALLS`]. A method, a
/// definition, a type's own function and `support::spawn`'s are not one.
fn creates_descriptor(tokens: &[SourceToken], i: usize) -> bool {
    let path = |qualifier: &str, name: &str| {
        ident(tokens.get(i), qualifier)
            && punct(tokens.get(i + 1), ':')
            && punct(tokens.get(i + 2), ':')
            && ident(tokens.get(i + 3), name)
    };
    if path("io", "pipe") || path("UnixStream", "pair") || path("UnixDatagram", "pair") {
        return true;
    }
    let call = DESCRIPTOR_CALLS
        .iter()
        .any(|name| ident(tokens.get(i), name))
        && punct(tokens.get(i + 1), '(');
    let back = |n: usize| i.checked_sub(n).and_then(|at| tokens.get(at));
    if !call || punct(back(1), '.') || ident(back(1), "fn") {
        return false;
    }
    if !punct(back(1), ':') {
        return true;
    }
    // `io::pipe(` was reported at its `io`.
    let owned = |token: &SourceToken| {
        matches!(&token.kind, SourceKind::Ident(word)
            if word == "io" || word == "spawn" || word.starts_with(char::is_uppercase))
    };
    !back(3).is_some_and(owned)
}

/// The direct starts in one file's production code.
fn direct_starts(file: &RustFile) -> Result<Vec<String>, String> {
    let mut tokens = file_tokens(file)?;
    let tests = test_only_tokens(&tokens);
    let mut tests = tests.into_iter();
    tokens.retain(|_| !tests.next().unwrap_or(false));
    let names = |word: &str| (0..tokens.len()).any(|i| ident(tokens.get(i), word));
    let git_command = (0..tokens.len()).any(|i| {
        ident(tokens.get(i), "git")
            && punct(tokens.get(i + 1), ':')
            && punct(tokens.get(i + 2), ':')
            && ident(tokens.get(i + 3), "command")
    });
    let runs_commands = (names("process") && names("Command")) || git_command;
    let reads_status = runs_commands && !STATUS_ALLOWLIST.contains(&file.path.as_str());
    let mut starts = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        let descriptor = creates_descriptor(&tokens, i);
        if descriptor {
            starts.push(format!(
                "{}:{}: direct descriptor creation: use `support::spawn`",
                file.path, token.line
            ));
        }
        if !punct(Some(token), '.')
            || !punct(tokens.get(i + 2), '(')
            || !punct(tokens.get(i + 3), ')')
        {
            continue;
        }
        let method = if ident(tokens.get(i + 1), "spawn") {
            "spawn"
        } else if runs_commands && ident(tokens.get(i + 1), "output") {
            "output"
        } else if reads_status && ident(tokens.get(i + 1), "status") {
            "status"
        } else {
            continue;
        };
        let line = tokens.get(i + 1).map_or(token.line, |name| name.line);
        starts.push(format!(
            "{}:{line}: `.{method}()` starts a child process: use `support::spawn::spawn`",
            file.path
        ));
    }
    Ok(starts)
}

/// A support helper file's own tests, and the test binaries compiling
/// them: a support file reached by more than one test binary holds no
/// `#[test]`, so each test runs once. Counts test-binary declarers, not
/// text matches.
pub(crate) fn support_tests(files: &[RustFile]) -> Vec<String> {
    let by_path: BTreeMap<&str, &RustFile> = files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut failures = Vec::new();
    for f in files {
        let Some(tests_dir) = support_tests_dir(f) else {
            continue;
        };
        // A file that does not tokenise could hide a `#[test]`, so it
        // fails the check rather than being skipped.
        let count = match test_attr_count(&f.source) {
            Ok(count) => count,
            Err(error) => {
                failures.push(format!("{}: does not tokenise as Rust: {error}", f.path));
                continue;
            }
        };
        if count == 0 {
            continue;
        }
        let declarers = support_declarers(&f.path, tests_dir, &by_path);
        if declarers > 1 {
            failures.push(format!(
                "{} holds {count} #[test] collected by {declarers} binaries; move it to crates/main/tests/hub_daemon/support_helpers.rs",
                f.path
            ));
        }
    }
    failures
}

/// The repo-relative `tests` directory holding `f`, when `f` is a file
/// under a crate's `tests/support/` tree.
fn support_tests_dir(f: &RustFile) -> Option<&str> {
    let rel = f.rel.strip_prefix("tests/support/")?;
    if rel.is_empty() || !f.path.starts_with("crates/") {
        return None;
    }
    f.path
        .strip_suffix(&format!("support/{rel}"))
        .map(|dir| dir.strip_suffix('/').unwrap_or(dir))
}

/// Every test binary compiling `support`, as module declarations name
/// them: each top-level `tests/*.rs` file and each `tests/<dir>/main.rs`
/// area root is one binary, and the lib's own test harness is one more. `mod support;` compiles the support root with
/// its declared children, and each `#[path]` declaration compiles its
/// target with its children. Counts files, so a binary declaring both
/// counts once; the harness counts once, however many `#[cfg(test)]`
/// modules reach the file.
fn support_declarers(support: &str, tests_dir: &str, by_path: &BTreeMap<&str, &RustFile>) -> usize {
    let prefix = format!("{tests_dir}/");
    let binaries = by_path
        .values()
        .filter(|t| {
            let rel = t.path.strip_prefix(&prefix).unwrap_or_default();
            let area_root = rel
                .strip_suffix("/main.rs")
                .is_some_and(|dir| !dir.is_empty() && !dir.contains('/'));
            area_root || (!rel.contains('/') && rel.ends_with(".rs"))
        })
        .filter(|t| compiled_modules(t, by_path).contains(support))
        .count();
    // The lib test harness compiles the lib root with `#[cfg(test)]`, so
    // reaching the support file from there means the harness collects it.
    // `compiled_modules` follows declarations without regard to `cfg`.
    let krate = tests_dir.strip_suffix("/tests").unwrap_or(tests_dir);
    let harness = by_path
        .get(format!("{krate}/src/lib.rs").as_str())
        .is_some_and(|root| compiled_modules(root, by_path).contains(support));
    binaries + usize::from(harness)
}

/// Every file the test target `target` compiles: its declared modules and
/// their declared children, resolved against the declaring file's
/// directory. A declaration that resolves to no known file ends its
/// branch, so an unfamiliar spelling compiles nothing here rather than
/// everything.
fn compiled_modules(target: &RustFile, by_path: &BTreeMap<&str, &RustFile>) -> BTreeSet<String> {
    let mut compiled = BTreeSet::new();
    let mut stack: Vec<String> = module_decls(&target.source)
        .into_iter()
        .filter_map(|(name, path)| resolve_module(&target.path, &name, path.as_deref()))
        .collect();
    while let Some(path) = stack.pop() {
        if !compiled.insert(path.clone()) {
            continue;
        }
        let Some(file) = by_path.get(path.as_str()) else {
            continue;
        };
        stack.extend(
            module_decls(&file.source)
                .into_iter()
                .filter_map(|(child, target)| resolve_module(&path, &child, target.as_deref())),
        );
    }
    compiled
}

/// The `(name, path)` of every `mod name;` declaration in `source`,
/// with the `#[path]` above it when one names a file. Tokens carry no
/// comments, so only real declarations count; `mod name { ... }` holds
/// its body inline and declares no file.
fn module_decls(source: &str) -> Vec<(String, Option<String>)> {
    let Ok(stream) = source.parse::<TokenStream>() else {
        return Vec::new();
    };
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    let mut decls = Vec::new();
    decl_mods(&trees, &mut decls);
    decls
}

/// Each `mod name;` in `trees`, carrying the nearest `#[path]` above it
/// in the same token sequence. A pending path survives other attributes
/// (`#[cfg(test)]` precedes the `#[path]` it guards) but dies on the
/// next item keyword, so it never leaks past the declaration it names.
/// The scan consumes slices instead of stepping an index: a mutant can no
/// longer break the arithmetic and hang the suite.
// The surviving mutants differ only on token streams no valid Rust file
// produces: a `#[path]` above a non-`mod` item, or a group that is not a
// brace after `mod name`. A genuine `#[path]` sits directly above its
// `mod`, so real files take identical paths either way.
#[cfg_attr(false, mutants::skip)]
fn decl_mods(trees: &[TokenTree], decls: &mut Vec<(String, Option<String>)>) {
    let mut pending: Option<String> = None;
    let mut rest = trees;
    while let [head, tail @ ..] = rest {
        match head {
            TokenTree::Punct(head) if head.as_char() == '#' => {
                if let [TokenTree::Group(group), after @ ..] = tail {
                    pending = path_value(group).or(pending);
                    rest = after;
                    continue;
                }
            }
            TokenTree::Ident(name) if name == "mod" => {
                if let [TokenTree::Ident(child), tail @ ..] = tail {
                    match tail {
                        [TokenTree::Punct(end), after @ ..] if end.as_char() == ';' => {
                            decls.push((child.to_string(), pending.take()));
                            rest = after;
                            continue;
                        }
                        [TokenTree::Group(body), after @ ..]
                            if body.delimiter() == proc_macro2::Delimiter::Brace =>
                        {
                            pending = None;
                            let inner: Vec<TokenTree> = body.stream().into_iter().collect();
                            decl_mods(&inner, decls);
                            rest = after;
                            continue;
                        }
                        _ => pending = None,
                    }
                }
            }
            TokenTree::Ident(name)
                if matches!(
                    name.to_string().as_str(),
                    "fn" | "struct"
                        | "enum"
                        | "union"
                        | "trait"
                        | "impl"
                        | "type"
                        | "const"
                        | "static"
                        | "use"
                        | "extern"
                ) =>
            {
                pending = None;
            }
            TokenTree::Group(group) => {
                let inner: Vec<TokenTree> = group.stream().into_iter().collect();
                decl_mods(&inner, decls);
            }
            TokenTree::Ident(_) | TokenTree::Punct(_) | TokenTree::Literal(_) => {}
        }
        rest = tail;
    }
}

/// The file of a `#[path]` attribute group, when it holds `path = "..."`.
fn path_value(group: &proc_macro2::Group) -> Option<String> {
    let mut inner = group.stream().into_iter();
    if !is_ident(inner.next().as_ref(), "path") {
        return None;
    }
    if !is_punct(inner.next().as_ref(), '=') {
        return None;
    }
    match inner.next() {
        Some(TokenTree::Literal(literal)) => {
            let spelled = literal.to_string();
            spelled
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .map(str::to_owned)
        }
        _ => None,
    }
}

/// The file `mod name` (with `#[path]` `path`) in `declaring` resolves
/// to: the `#[path]` target under the declaring file's directory, the
/// support root for a bare `mod support`, or the usual sibling file.
/// `.` and `..` segments collapse lexically, so a `#[path]` climbing out
/// of `src/` names the same key the file listing holds.
fn resolve_module(declaring: &str, name: &str, path: Option<&str>) -> Option<String> {
    let dir = declaring.rsplit_once('/')?.0;
    let joined = if let Some(target) = path {
        if target.is_empty() {
            return None;
        }
        format!("{dir}/{target}")
    } else if name == "support" {
        format!("{dir}/support/mod.rs")
    } else {
        format!("{dir}/{name}.rs")
    };
    Some(normalize_dots(&joined))
}

/// `path` with `.` dropped and each `..` removing the segment before it.
/// A leading `..` past the first segment keeps the path unresolvable, so
/// it still matches nothing rather than everything.
fn normalize_dots(path: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "." | "" => {}
            ".." if kept.is_empty() => return path.to_owned(),
            ".." => {
                kept.pop();
            }
            _ => kept.push(segment),
        }
    }
    kept.join("/")
}

/// The count of `#[test]` attributes in `source`, read from tokens so
/// mentions in comments and strings never count. `#[cfg(test)]` and
/// `#[allow]` name other attributes and never match.
fn test_attr_count(source: &str) -> Result<usize, String> {
    let stream: TokenStream = source
        .parse()
        .map_err(|error: proc_macro2::LexError| error.to_string())?;
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    Ok(count_test_attrs(&trees))
}

/// Each `#[test]` in `trees`, recursing into groups so attributes nested
/// in inline modules count with the file that holds them. The scan
/// consumes slices instead of stepping an index: a mutant can no longer
/// break the arithmetic and hang the suite.
fn count_test_attrs(trees: &[TokenTree]) -> usize {
    let mut count = 0;
    let mut rest = trees;
    while let [head, tail @ ..] = rest {
        match head {
            TokenTree::Punct(head) if head.as_char() == '#' => {
                if let [TokenTree::Group(group), after @ ..] = tail {
                    if group.delimiter() == proc_macro2::Delimiter::Bracket && is_test_group(group)
                    {
                        count += 1;
                    }
                    rest = after;
                    continue;
                }
            }
            TokenTree::Group(group) => {
                let inner: Vec<TokenTree> = group.stream().into_iter().collect();
                count += count_test_attrs(&inner);
            }
            TokenTree::Ident(_) | TokenTree::Punct(_) | TokenTree::Literal(_) => {}
        }
        rest = tail;
    }
    count
}

/// Whether a `[...]` group holds exactly the `test` attribute.
fn is_test_group(group: &proc_macro2::Group) -> bool {
    let mut inner = group.stream().into_iter();
    match inner.next() {
        Some(TokenTree::Ident(name)) if name == "test" => inner.next().is_none(),
        _ => false,
    }
}

/// Each failure where `trees` holds a process signal. Tokens carry no
/// comments, so only code and string contents count; a bare `kill` names
/// nothing on its own. Groups recurse, so signals nested in bodies count
/// with the line where their first token sits.
fn walk_tokens(path: &str, trees: &[TokenTree], failures: &mut Vec<String>) {
    let mut i = 0;
    while let Some(tree) = trees.get(i) {
        if let Some(pattern) = signal_at(trees, i) {
            let line = tree.span().start().line;
            failures.push(format!("{path}:{line}: {pattern}"));
        }
        if let TokenTree::Group(group) = tree {
            let inner: Vec<TokenTree> = group.stream().into_iter().collect();
            walk_tokens(path, &inner, failures);
        }
        i += 1;
    }
}

/// The signal pattern starting at `trees[i]`, if any: an ident naming a
/// signal helper, a path to one, or a string holding a shell fragment with
/// `kill` beside its operand. A shell spelling beside no `kill` is another
/// command's operand, so the string must hold both.
fn signal_at(trees: &[TokenTree], i: usize) -> Option<&'static str> {
    let tree = trees.get(i)?;
    match tree {
        TokenTree::Ident(name) => {
            let name = name.to_string();
            if name.contains("kill_process_group") {
                Some("kill_process_group")
            } else if name.contains("killpg") {
                Some("killpg")
            } else if name.ends_with("kill_process")
                && matches!(trees.get(i + 1), Some(TokenTree::Group(_)))
            {
                Some("kill_process(")
            } else if name == "Command"
                && is_punct(trees.get(i + 1), ':')
                && is_punct(trees.get(i + 2), ':')
                && is_ident(trees.get(i + 3), "new")
                && is_kill_literal(trees.get(i + 4))
            {
                Some("Command::new(\"kill\")")
            } else if name == "libc"
                && is_punct(trees.get(i + 1), ':')
                && is_punct(trees.get(i + 2), ':')
                && is_ident(trees.get(i + 3), "kill")
            {
                Some("libc::kill")
            } else if name == "nix"
                && is_punct(trees.get(i + 1), ':')
                && is_punct(trees.get(i + 2), ':')
                && is_ident(trees.get(i + 3), "sys")
                && is_punct(trees.get(i + 4), ':')
                && is_punct(trees.get(i + 5), ':')
                && is_ident(trees.get(i + 6), "signal")
            {
                Some("nix::sys::signal")
            } else {
                None
            }
        }
        TokenTree::Literal(literal) => {
            let spelling = literal.to_string();
            if spelling.contains("-- -") && spelling.contains("kill") {
                Some("-- -")
            } else if spelling.contains("\"-$") && spelling.contains("kill") {
                Some("\"-$")
            } else {
                None
            }
        }
        TokenTree::Punct(_) | TokenTree::Group(_) => None,
    }
}

/// Whether `tree` is the `"kill"` argument: the command's name on its
/// own, not a longer string that merely mentions it.
fn is_kill_literal(tree: Option<&TokenTree>) -> bool {
    match tree {
        Some(TokenTree::Group(group)) => group
            .stream()
            .into_iter()
            .any(|tree| matches!(&tree, TokenTree::Literal(literal) if literal.to_string() == "\"kill\"")),
        _ => false,
    }
}

/// Crate names in the tables of "Runtime dependencies" and "Tests and
/// development tools".
pub(crate) fn admitted(dependencies: &str) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    for heading in ["Runtime dependencies", "Tests and development tools"] {
        let lines = section(dependencies, heading)
            .ok_or(format!("docs/dependencies.md has no \"{heading}\" section"))?;
        for cells in table_rows(&lines) {
            let first = cells.first().map_or("", String::as_str);
            names.extend(first.split(',').map(unticked_trimmed).filter(|w| {
                !w.is_empty()
                    && w.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            }));
        }
    }
    Ok(names)
}

fn unticked_trimmed(part: &str) -> String {
    unticked(part.trim())
}

/// Failures for each (crate, dependency) pair whose dependency is not listed.
pub(crate) fn unlisted(
    dependencies: &BTreeSet<(String, String)>,
    markdown: &str,
) -> Result<Vec<String>, String> {
    let listed = admitted(markdown)?;
    Ok(dependencies
        .iter()
        .filter(|(_, dep)| !listed.contains(dep))
        .map(|(krate, dep)| {
            format!("{krate} depends on {dep}, which docs/dependencies.md does not list")
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SourceKind {
    Ident(String),
    String(String),
    Punct(char),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SourceToken {
    kind: SourceKind,
    line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SourceSite {
    path: String,
    line: usize,
    context: String,
    operation: String,
}

#[derive(Debug, Clone, Copy)]
struct SourceAllowance {
    path: &'static str,
    context: &'static str,
    operation: &'static str,
    ticket: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct LabelAllowance {
    path: &'static str,
    function: &'static str,
    context: &'static str,
    name: &'static str,
    reason: &'static str,
}

macro_rules! source_allowance {
    ($path:literal, $context:literal, $operation:literal, $ticket:literal) => {
        SourceAllowance {
            path: $path,
            context: $context,
            operation: $operation,
            ticket: $ticket,
        }
    };
}

#[rustfmt::skip]
const SESSION_ALLOWANCES: &[SourceAllowance] = &[
    source_allowance!("crates/cli/src/prune/worktrees.rs", "fn revalidate", "join:sessions", "#1725"),
    source_allowance!("crates/hub/src/feed.rs", "fn follow", "join:events.jsonl", "#1725"),
    source_allowance!("crates/hub/src/feed.rs", "fn read_session", "join:events.jsonl", "#1725"),
    source_allowance!("crates/hub/src/feed.rs", "fn on_left", "join:events.jsonl", "#1725"),
    source_allowance!("crates/hub/src/feed.rs", "fn how_left", "join:events.jsonl", "#1725"),
    source_allowance!("crates/hub/src/resume.rs", "fn find_log", "join:sessions", "#1725"),
    source_allowance!("crates/hub/src/resume.rs", "fn find_log", "join:events.jsonl", "#1725"),
];
#[rustfmt::skip]
const HOME_ALLOWANCES: &[SourceAllowance] = &[
    source_allowance!("crates/cli/src/hub_status.rs", "fn devices|root:home", "join:hub/devices", "#1720"),
    source_allowance!("crates/cli/src/mcp.rs", "fn rollback|root:home", "join:credentials", "#1720"),
    source_allowance!("crates/cli/src/mcp.rs", "fn record_approval", "config-path:.fiber/config.json", "#1720"),
    source_allowance!("crates/cli/src/prune.rs", "fn prune_run|root:home", "join:logs", "#1720"),
    source_allowance!("crates/cli/src/prune.rs", "fn prune_run|root:home", "join:crashes", "#1720"),
    source_allowance!("crates/cli/src/prune/worktrees.rs", "fn select|root:home", "join:projects", "#1720"),
    source_allowance!("crates/cli/src/prune/worktrees.rs", "fn scope_keys|root:home", "join:projects", "#1720"),
    source_allowance!("crates/cli/src/prune/worktrees.rs", "fn revalidate|root:home", "join:projects", "#1720"),
    source_allowance!("crates/cli/src/login/host.rs", "fn masked_by_project|root:home", "join:projects", "#2909"),
    source_allowance!("crates/doors/src/attach.rs", "fn attach|root:home", "join:run", "#1720"),
    source_allowance!("crates/doors/src/isolation.rs", "fn isolate|root:home", "join:projects", "#1720"),
    source_allowance!("crates/doors/src/hub.rs", "fn connect_with|root:home", "join:run", "#1720"),
    source_allowance!("crates/doors/src/hub.rs", "fn connect_with|root:home/run", "join:hub", "#1720"),
    source_allowance!("crates/doors/src/hub.rs", "fn attempt|root:home", "join:run", "#1720"),
    source_allowance!("crates/doors/src/hub.rs", "fn attempt|root:home/run", "join:hub", "#1720"),
    source_allowance!("crates/doors/src/socket.rs", "fn bind|root:home", "join:run", "#1720"),
    source_allowance!("crates/doors/src/steer.rs", "fn steer|root:home", "join:run", "#1720"),
    source_allowance!("crates/doors/src/watch.rs", "fn watch_after|root:home", "join:run", "#1720"),
    source_allowance!("crates/extensions/src/hooks.rs", "fn sections|root:self.home", "join:data", "#1720"),
    source_allowance!("crates/extensions/src/hooks.rs", "fn sections|root:self.home", "join:projects", "#1720"),
    source_allowance!("crates/extensions/src/hooks.rs", "fn sections|root:self.home/projects/project", "join:data", "#1720"),
    source_allowance!("crates/extensions/src/host/fs.rs", "fn install|root:home", "join:data", "#1720"),
    source_allowance!("crates/extensions/src/host/fs.rs", "fn install|root:home", "join:projects", "#1720"),
    source_allowance!("crates/extensions/src/host/fs.rs", "fn install|root:home/projects/key", "join:data", "#1720"),
    source_allowance!("crates/extensions/src/install.rs", "fn stage|root:home", "join:extensions", "#1720"),
    source_allowance!("crates/extensions/src/installed.rs", "fn lock|root:home", "join:extensions", "#1720"),
    source_allowance!("crates/extensions/src/installed.rs", "fn list|root:home", "join:extensions", "#1720"),
    source_allowance!("crates/extensions/src/installed.rs", "fn read_entries|root:home", "join:extensions", "#1720"),
    source_allowance!("crates/extensions/src/installed.rs", "fn locked_entries|root:home", "join:extensions", "#1720"),
    source_allowance!("crates/extensions/src/installed.rs", "fn package_names|root:home", "join:extensions", "#1720"),
    source_allowance!("crates/extensions/src/installed.rs", "fn removal|root:home|scope:None = >::let path = home . join ( extensions ) . join ( slug ( & name ) ? )", "join:extensions", "#1720"),
    source_allowance!("crates/extensions/src/installed.rs", "fn removal|root:home|scope:if let Some ( dir ) = damaged_dir::dirs . push ( home . join ( extensions ) . join ( & dir ) )", "join:extensions", "#1720"),
    source_allowance!("crates/extensions/src/installed.rs", "fn removal|root:home|scope:for name in orphan_names::dirs . push ( home . join ( extensions ) . join ( & dir ) )", "join:extensions", "#1720"),
    source_allowance!("crates/extensions/src/installed.rs", "fn layers|root:home", "join:projects", "#1720"),
    source_allowance!("crates/extensions/src/login.rs", "fn login_provider|root:home", "join:extensions", "#1720"),
    source_allowance!("crates/extensions/src/release.rs", "fn install_release_with|root:home", "join:docs", "#1720"),
    source_allowance!("crates/extensions/src/repository/content.rs", "fn load|root:home", "join:pinned.json", "#1720"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn approvals|root:self.home", "join:projects", "#1720"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn approvals|root:self.home/projects/self", "join:approvals", "#1720"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn approvals|root:self.home", "join:approvals", "#1720"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn copy_dir|root:self.home", "join:pinned", "#1720"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn ensure_copy|root:self.home", "join:pinned", "#1720"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn pin|root:self.home", "join:pinned", "#1720"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn kept_copies|root:home", "join:servers", "#1322"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn kept_copies|root:home", "join:projects", "#653"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn kept_copies|root:home", "join:approvals", "#653"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn kept_copies|root:home", "join:pinned", "#653"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn pinned_lock|root:home", "join:pinned", "#653"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn remove_copy|root:home", "join:pinned", "#653"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn complete|root:home", "join:extensions", "#620"),
    source_allowance!("crates/extensions/src/repository/store.rs", "fn install_depends|root:home", "join:extensions", "#620"),
    source_allowance!("crates/hub/src/closed.rs", "fn running|root:hub.home", "join:run", "#1720"),
    source_allowance!("crates/hub/src/devices.rs", "fn holder|root:home", "join:hub", "#1720"),
    source_allowance!("crates/hub/src/devices.rs", "fn token_hash|root:home", "join:hub/devices", "#1720"),
    source_allowance!("crates/hub/src/devices.rs", "fn write_value|root:home", "join:hub/devices", "#1720"),
    source_allowance!("crates/hub/src/devices.rs", "fn write_value|root:home", "join:hub", "#1720"),
    source_allowance!("crates/hub/src/devices.rs", "fn sync_dir|root:home", "join:hub/devices", "#1720"),
    source_allowance!("crates/hub/src/devices.rs", "fn touch|root:home", "join:hub/devices", "#1720"),
    source_allowance!("crates/hub/src/devices.rs", "fn remove|root:home", "join:hub/devices", "#1720"),
    source_allowance!("crates/hub/src/devices.rs", "fn exists|root:home", "join:hub/devices", "#1720"),
    source_allowance!("crates/hub/src/devices.rs", "fn list|root:home", "join:hub/devices", "#1720"),
    source_allowance!("crates/hub/src/diag.rs", "fn open|root:home", "join:logs", "#1720"),
    source_allowance!("crates/hub/src/diag.rs", "fn open|root:home", "join:crashes", "#1720"),
    source_allowance!("crates/hub/src/feed.rs", "fn scan|root:self.home", "join:run", "#1720"),
    source_allowance!("crates/hub/src/feed.rs", "fn socket|root:self.home", "join:run", "#1720"),
    source_allowance!("crates/hub/src/lib.rs", "fn serve|root:home", "join:run", "#1720"),
    source_allowance!("crates/hub/src/lib.rs", "fn serve|root:home/run", "join:hub", "#1720"),
    source_allowance!("crates/hub/src/listen.rs", "fn open_run|root:home", "join:run", "#1720"),
    source_allowance!("crates/hub/src/listen.rs", "fn bind|root:home", "join:run", "#1720"),
    source_allowance!("crates/hub/src/listen.rs", "fn bind|root:home/run", "join:hub", "#1720"),
    source_allowance!("crates/hub/src/pairing.rs", "fn io_failure|root:hub.home", "join:hub/devices", "#1720"),
    source_allowance!("crates/hub/src/pairing.rs", "fn warn|root:hub.home", "join:hub/devices", "#1720"),
    source_allowance!("crates/hub/src/pairing.rs", "fn revoke|root:hub.home", "join:hub/devices", "#1720"),
    source_allowance!("crates/hub/src/prompt_history.rs", "fn answer|root:home", "join:projects", "#1720"),
    source_allowance!("crates/hub/src/recent.rs", "fn find|root:home", "join:projects", "#1720"),
    source_allowance!("crates/hub/src/recent.rs", "fn path|root:home", "join:recent.jsonl", "#1720"),
    source_allowance!("crates/hub/src/rejoin.rs", "fn rejoin_pass|root:hub.home|scope:for candidate in candidates::if ! hub . home . join ( run ) . join ( & session ) . exists ( )", "join:run", "#1720"),
    source_allowance!("crates/hub/src/rejoin.rs", "fn rejoin_pass|root:hub.home|scope:for candidate in candidates::let Ok ( stream ) = UnixStream : : connect ( hub . home . join ( run ) . join ( & session ) ) else", "join:run", "#1720"),
    source_allowance!("crates/hub/src/relay.rs", "fn route|root:hub.home", "join:run", "#1720"),
    source_allowance!("crates/hub/src/resume.rs", "fn reach|root:hub.home", "join:run", "#1720"),
    source_allowance!("crates/hub/src/resume.rs", "fn connect_live|root:hub.home", "join:run", "#3890"),
    source_allowance!("crates/hub/src/resume.rs", "fn find_log|root:home", "join:projects", "#1720"),
    source_allowance!("crates/hub/src/retire.rs", "fn held_by_exiting|root:hub.home", "join:run", "#2054"),
    source_allowance!("crates/hub/src/rewind.rs", "fn reach|root:hub.home", "join:run", "#1720"),
    source_allowance!("crates/hub/src/rewind.rs", "fn reach_locked|root:hub.home", "join:run", "#3565"),
    source_allowance!("crates/hub/src/rewind.rs", "fn retry_after_exit|root:hub.home", "join:run", "#3565"),
    source_allowance!("crates/hub/src/sessions_stop.rs", "fn list|root:hub.home", "join:run", "#2959"),
    source_allowance!("crates/hub/src/sessions_stop.rs", "fn connect_now|root:hub.home", "join:run", "#2959"),
    source_allowance!("crates/hub/src/sessions_stop.rs", "fn connect_session|root:hub.home", "join:run", "#2959"),
    source_allowance!(
        "crates/hub/src/start.rs",
        "fn run_with_pre_session_exit|root:hub.home",
        "join:run",
        "#4897"
    ),
    source_allowance!(
        "crates/hub/src/start.rs",
        "fn run_fork|root:hub.home",
        "join:run",
        "#4597"
    ),
    source_allowance!("crates/diag/src/diag.rs", "fn new|root:home", "join:logs", "#1720"),
    source_allowance!("crates/log/src/lib.rs", "fn session_dir|root:home", "join:projects", "#1720"),
    source_allowance!("crates/log/src/lib.rs", "fn sessions_dir|root:home", "join:projects", "#1720"),
    source_allowance!("crates/log/src/lib.rs", "fn candidate_sessions_dirs|root:home", "join:projects", "#4685"),
    source_allowance!("crates/log/src/lib.rs", "fn sessions_dir_for_key|root:home", "join:projects", "#4685"),
    source_allowance!("crates/log/src/name.rs", "fn session_name|root:home", "join:projects", "#1720"),
    source_allowance!("crates/log/src/name.rs", "fn session_dirs|root:home", "join:projects", "#1720"),
    source_allowance!("crates/log/src/read.rs", "fn read|root:home", "join:projects", "#1725"),
    source_allowance!("crates/log/src/scan.rs", "fn started_sessions|root:home", "join:projects", "#1720"),
    source_allowance!("crates/log/src/escalations/place.rs", "fn sessions|root:home", "join:projects", "#2481"),
    source_allowance!("crates/log/src/search.rs", "fn projects|root:self.home", "join:projects", "#1720"),
    source_allowance!("crates/loop/src/skills.rs", "fn places|root:inputs.home", "join:docs/skills", "#1720"),
    source_allowance!("crates/extensions/src/case/call.rs", "fn provider_extension|root:home|scope:let extension_for = | package : & extensions : : Installed |::let dir = home . join ( extensions ) . join ( config : : dir_name ( & package . name ) )", "join:extensions", "#1720"),
    source_allowance!("crates/extensions/src/case/call.rs", "fn provider_extension|root:home|scope:installed . iter ( ) . find_map ( | package |::let dir = home . join ( extensions ) . join ( config : : dir_name ( & package . name ) )", "join:extensions", "#1720"),
    source_allowance!("crates/main/src/configure.rs", "fn set|root:self.home", "join:projects", "#1720"),
    source_allowance!("crates/log/src/crash.rs", "fn write_report|root:home", "join:crashes", "#1720"),
    source_allowance!("crates/main/src/launch.rs", "fn launch|root:home", "join:cache", "#1720"),
    source_allowance!("crates/main/src/main.rs", "fn ask_permissions|root:home", "join:credentials", "#1720"),
    source_allowance!("crates/main/src/prompt_files.rs", "fn system", "prompt:SYSTEM.md", "#1720"),
    source_allowance!("crates/main/src/prompt_files.rs", "fn append", "prompt:APPEND_SYSTEM.md", "#1720"),
    source_allowance!("crates/main/src/prompt_files.rs", "fn read_one|root:home", "join:projects", "#1720"),
    source_allowance!("crates/main/src/prompt_files.rs", "fn read_one|root:home/projects/project", "join:prompt-name", "#1720"),
    source_allowance!("crates/main/src/prompt_files.rs", "fn read_one|root:home", "join:prompt-name", "#1720"),
    source_allowance!("crates/main/src/theme_setting.rs", "fn lookup|root:home", "join:themes", "#1720"),
    source_allowance!("crates/main/src/theme_setting.rs", "fn names|root:home", "join:themes", "#1720"),
    source_allowance!("crates/support/src/private_fs.rs", "fn normalize_startup_tree|root:home", "join:crashes", "#5933"),
    source_allowance!("crates/support/src/private_fs.rs", "fn normalize_startup_tree|root:home", "join:hub/devices", "#5933"),
    source_allowance!("crates/support/src/private_fs.rs", "fn normalize_startup_tree|root:home", "join:logs", "#5933"),
    source_allowance!("crates/support/src/private_fs.rs", "fn normalize_startup_tree|root:home", "join:run", "#5933"),
];
const LABEL_ALLOWANCES: &[LabelAllowance] = &[
    LabelAllowance {
        path: "crates/loop/src/opening.rs",
        function: "render",
        context: "environment-template",
        name: "shell",
        reason: "fills the opening environment template",
    },
    LabelAllowance {
        path: "crates/loop/src/status.rs",
        function: "key",
        context: "state-key",
        name: "jobs",
        reason: "names a session state key",
    },
    LabelAllowance {
        path: "crates/loop/src/skills.rs",
        function: "commands",
        context: "command-tag",
        name: "skill",
        reason: "labels a listed command",
    },
    LabelAllowance {
        path: "crates/loop/src/compaction/carry.rs",
        function: "restart_from",
        context: "template-key",
        name: "jobs",
        reason: "fills the compaction template",
    },
];

const HOME_COMPONENTS: &[&str] = &[
    "projects",
    "config",
    "config.json",
    "credentials",
    "data",
    "themes",
    "extensions",
    "cache",
    "logs",
    "crashes",
    "run",
    "hub",
    "recent.jsonl",
    "pinned",
    "pinned.json",
    "approvals",
    "servers",
    "docs",
    "skills",
];

/// Rust tokens needed by the source gates: proc-macro2's tree, flattened.
/// Comments and character literals disappear, while string literals remain
/// available, as written between their quotes, as path and identity values.
fn source_tokens(source: &str) -> Result<Vec<SourceToken>, proc_macro2::LexError> {
    let mut tokens = Vec::new();
    flatten(source.parse()?, &mut tokens);
    Ok(tokens)
}

/// The tokens of one file, or the failure naming it: a file that does not
/// tokenise could hide anything, so it fails the check.
fn file_tokens(file: &RustFile) -> Result<Vec<SourceToken>, String> {
    source_tokens(&file.source)
        .map_err(|e| format!("{}: does not tokenise as Rust: {e}", file.path))
}

fn flatten(stream: TokenStream, tokens: &mut Vec<SourceToken>) {
    let mut trees = stream.into_iter().peekable();
    while let Some(tree) = trees.next() {
        let line = tree.span().start().line;
        match tree {
            TokenTree::Group(group) => {
                let (open, close) = match group.delimiter() {
                    Delimiter::Parenthesis => (Some('('), Some(')')),
                    Delimiter::Brace => (Some('{'), Some('}')),
                    Delimiter::Bracket => (Some('['), Some(']')),
                    Delimiter::None => (None, None),
                };
                let punct = |ch, line| SourceToken {
                    kind: SourceKind::Punct(ch),
                    line,
                };
                tokens.extend(open.map(|ch| punct(ch, group.span_open().start().line)));
                flatten(group.stream(), tokens);
                tokens.extend(close.map(|ch| punct(ch, group.span_close().start().line)));
            }
            TokenTree::Punct(punct) => {
                // A doc comment arrives as `#`, `!` when inner, and a
                // `[doc = ..]` group, each spanning the comment's own text.
                if punct.as_char() == '#'
                    && punct
                        .span()
                        .source_text()
                        .is_some_and(|text| text.starts_with('/'))
                {
                    trees.next_if(
                        |next| matches!(next, TokenTree::Punct(bang) if bang.as_char() == '!'),
                    );
                    trees.next();
                    continue;
                }
                tokens.push(SourceToken {
                    kind: SourceKind::Punct(punct.as_char()),
                    line,
                });
            }
            TokenTree::Ident(ident) => words(&ident.to_string(), line, tokens),
            TokenTree::Literal(literal) => {
                let text = literal.to_string();
                if let Some(value) = string_value(&text) {
                    tokens.push(SourceToken {
                        kind: SourceKind::String(value.to_owned()),
                        line,
                    });
                } else if text.starts_with("b'") {
                    words("b", line, tokens);
                } else if !text.starts_with('\'') {
                    words(&text, line, tokens);
                }
            }
        }
    }
}

/// What a string literal of any prefix holds between its quotes, escapes
/// unprocessed; `None` for any other literal.
fn string_value(literal: &str) -> Option<&str> {
    let quoted = literal
        .trim_start_matches(['b', 'c', 'r'])
        .trim_start_matches('#');
    let (value, _suffix) = quoted.strip_prefix('"')?.rsplit_once('"')?;
    Some(value)
}

/// A number or identifier as the gates read it: each run that starts with a
/// letter or `_` is one identifier, every other character a punctuation mark.
fn words(text: &str, line: usize, tokens: &mut Vec<SourceToken>) {
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let (kind, len) = if first.is_ascii_alphabetic() || first == '_' {
            let len = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            let word = rest.get(..len).unwrap_or_default();
            (SourceKind::Ident(word.to_owned()), len)
        } else {
            (SourceKind::Punct(first), first.len_utf8())
        };
        tokens.push(SourceToken { kind, line });
        rest = rest.get(len..).unwrap_or_default();
    }
}

fn ident(token: Option<&SourceToken>, word: &str) -> bool {
    matches!(token.map(|t| &t.kind), Some(SourceKind::Ident(value)) if value == word)
}

fn punct(token: Option<&SourceToken>, ch: char) -> bool {
    matches!(token.map(|t| &t.kind), Some(SourceKind::Punct(value)) if *value == ch)
}

fn string(token: Option<&SourceToken>) -> Option<&str> {
    match token.map(|t| &t.kind) {
        Some(SourceKind::String(value)) => Some(value),
        _ => None,
    }
}

fn matching(tokens: &[SourceToken], start: usize, left: char, right: char) -> Option<usize> {
    if !punct(tokens.get(start), left) {
        return None;
    }
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate().skip(start) {
        if punct(Some(token), left) {
            depth += 1;
        }
        if punct(Some(token), right) {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

fn cfg_test_attribute(tokens: &[SourceToken], start: usize, end: usize) -> bool {
    end.checked_sub(start) == Some(4)
        && ident(tokens.get(start), "cfg")
        && punct(tokens.get(start + 1), '(')
        && ident(tokens.get(start + 2), "test")
        && punct(tokens.get(start + 3), ')')
}

fn struct_body(tokens: &[SourceToken], at: usize) -> bool {
    let Some(open) = (0..at).rev().find(|i| {
        punct(tokens.get(*i), '{') && matching(tokens, *i, '{', '}').is_some_and(|end| at < end)
    }) else {
        return false;
    };
    let start = (0..open)
        .rev()
        .find(|i| {
            matches!(
                tokens.get(*i).map(|token| &token.kind),
                Some(SourceKind::Punct(';' | '{' | '}'))
            )
        })
        .map_or(0, |i| i.saturating_add(1));
    (start..open).any(|i| {
        ["struct", "enum", "union"]
            .iter()
            .any(|name| ident(tokens.get(i), name))
    })
}

fn test_item_end(tokens: &[SourceToken], start: usize, field: bool) -> usize {
    let mut groups = Vec::new();
    for i in start..tokens.len() {
        if groups.is_empty() {
            if punct(tokens.get(i), ';') || (field && punct(tokens.get(i), ',')) {
                return i;
            }
            if field && punct(tokens.get(i), '}') {
                return i.saturating_sub(1);
            }
            if punct(tokens.get(i), '{') {
                return matching(tokens, i, '{', '}').unwrap_or(tokens.len() - 1);
            }
        }
        match tokens.get(i).map(|token| &token.kind) {
            Some(SourceKind::Punct('(')) => groups.push(')'),
            Some(SourceKind::Punct('[')) => groups.push(']'),
            Some(SourceKind::Punct('<')) if field => groups.push('>'),
            Some(SourceKind::Punct(close @ (')' | ']'))) if groups.last() == Some(close) => {
                groups.pop();
            }
            Some(SourceKind::Punct('>')) if groups.last() == Some(&'>') => {
                groups.pop();
            }
            _ => {}
        }
    }
    tokens.len().saturating_sub(1)
}

fn crate_root_cfg_test(tokens: &[SourceToken]) -> bool {
    if !punct(tokens.first(), '#') {
        return false;
    }
    if !punct(tokens.get(1), '!') {
        return false;
    }
    if !punct(tokens.get(2), '[') {
        return false;
    }
    let Some(end) = matching(tokens, 2, '[', ']') else {
        return false;
    };
    cfg_test_attribute(tokens, 3, end)
}

/// Marks cfg(test)-guarded items, including inline modules and file modules.
fn test_only_tokens(tokens: &[SourceToken]) -> Vec<bool> {
    let mut marked = vec![false; tokens.len()];
    if crate_root_cfg_test(tokens) {
        marked.fill(true);
        return marked;
    }
    for (i, token) in tokens.iter().enumerate() {
        if !punct(Some(token), '#') {
            continue;
        }
        if !punct(tokens.get(i.saturating_add(1)), '[') {
            continue;
        }
        let Some(attr_start) = i.checked_add(1) else {
            continue;
        };
        let Some(attr_end) = matching(tokens, attr_start, '[', ']') else {
            continue;
        };
        if !cfg_test_attribute(tokens, attr_start.saturating_add(1), attr_end) {
            continue;
        }
        let item = attr_end.saturating_add(1);
        let end = test_item_end(tokens, item, struct_body(tokens, i));
        for marked_token in marked
            .iter_mut()
            .take(end.saturating_add(1).min(tokens.len()))
            .skip(i)
        {
            *marked_token = true;
        }
    }
    marked
}

fn module_target(
    file: &RustFile,
    name: &str,
    tokens: &[SourceToken],
    module_index: usize,
) -> Option<String> {
    let rel = std::path::Path::new(&file.rel);
    let parent = rel.parent()?;
    let default_dir = match rel.file_stem()?.to_str()? {
        "lib" | "main" | "mod" => parent.to_path_buf(),
        stem => parent.join(stem),
    };
    let from = (0..module_index)
        .rfind(|i| punct(tokens.get(*i), ';'))
        .map_or(0, |i| i.saturating_add(1));
    let path_attr = (from..module_index).find_map(|i| {
        (punct(tokens.get(i), '#')
            && punct(tokens.get(i + 1), '[')
            && ident(tokens.get(i + 2), "path")
            && punct(tokens.get(i + 3), '='))
        .then(|| string(tokens.get(i + 4)))
        .flatten()
    });
    let path = if let Some(path) = path_attr {
        parent.join(path)
    } else {
        default_dir.join(format!("{name}.rs"))
    };
    let root = file.path.strip_suffix(&file.rel)?;
    let normalized = path.to_string_lossy().replace('\\', "/");
    Some(format!("{}/{normalized}", root.trim_end_matches('/')))
}

/// Production source files under crate `src/`, excluding conventional tests,
/// cfg(test) items and files referenced only from cfg(test) modules.
fn production_files(files: &[RustFile]) -> Result<Vec<&RustFile>, String> {
    let candidates: Vec<&RustFile> = files
        .iter()
        .filter(|f| f.krate != "fakes" && f.rel.starts_with("src/") && !is_test_file(&f.rel))
        .collect();
    let paths: BTreeSet<&str> = candidates.iter().map(|f| f.path.as_str()).collect();
    let mut edges = Vec::new();
    for file in &candidates {
        let tokens = file_tokens(file)?;
        let tests = test_only_tokens(&tokens);
        for i in 0..tokens.len().saturating_sub(2) {
            if !ident(tokens.get(i), "mod") || !punct(tokens.get(i + 2), ';') {
                continue;
            }
            let Some(name) = tokens.get(i + 1).and_then(|token| match &token.kind {
                SourceKind::Ident(name) => Some(name.as_str()),
                SourceKind::String(_) | SourceKind::Punct(_) => None,
            }) else {
                continue;
            };
            if let Some(target) = module_target(file, name, &tokens, i)
                && paths.contains(target.as_str())
            {
                edges.push((
                    file.path.as_str(),
                    target,
                    tests.get(i).copied().unwrap_or(false),
                ));
            }
        }
    }
    let mut production = BTreeSet::new();
    let mut pending = Vec::new();
    for file in &candidates {
        let has_parent = edges.iter().any(|(_, target, _)| target == &file.path);
        if !has_parent && production.insert(file.path.as_str()) {
            pending.push(file.path.as_str());
        }
    }
    // The set admits each file once, so a module cycle ends.
    while let Some(parent) = pending.pop() {
        for (source, target, test_edge) in &edges {
            if *source == parent && !*test_edge && production.insert(target.as_str()) {
                pending.push(target.as_str());
            }
        }
    }
    Ok(candidates
        .into_iter()
        .filter(|file| production.contains(file.path.as_str()))
        .collect())
}

fn function_context(tokens: &[SourceToken], at: usize) -> String {
    for i in (0..at).rev() {
        if !ident(tokens.get(i), "fn") {
            continue;
        }
        let Some(name) = (match tokens.get(i + 1).map(|t| &t.kind) {
            Some(SourceKind::Ident(name)) => Some(name),
            _ => None,
        }) else {
            continue;
        };
        let mut depth = 0usize;
        let mut open = None;
        for (j, token) in tokens.iter().enumerate().skip(i + 2) {
            match token.kind {
                SourceKind::Punct('(' | '[') => depth += 1,
                SourceKind::Punct(')' | ']') => {
                    let Some(next_depth) = depth.checked_sub(1) else {
                        break;
                    };
                    depth = next_depth;
                }
                // A semicolon in brackets or parentheses does not end a signature.
                // Only top-level braces or semicolons delimit the function header.
                SourceKind::Punct('{') | SourceKind::Punct(';') if depth == 0 => {
                    open = Some(j);
                    break;
                }
                SourceKind::Ident(_) | SourceKind::String(_) | SourceKind::Punct(_) => {}
            }
        }
        let Some(open) = open else {
            continue;
        };
        if !punct(tokens.get(open), '{') {
            continue;
        }
        if matching(tokens, open, '{', '}').is_some_and(|end| at >= open && at <= end) {
            return format!("fn {name}");
        }
    }
    "module".to_owned()
}

fn scope_context(tokens: &[SourceToken], at: usize) -> String {
    let open = (0..at).rev().find(|i| {
        punct(tokens.get(*i), '{') && matching(tokens, *i, '{', '}').is_some_and(|end| at <= end)
    });
    let Some(open) = open else {
        return "module".to_owned();
    };
    let boundary = |i: usize| {
        punct(tokens.get(i), ';') || punct(tokens.get(i), '{') || punct(tokens.get(i), '}')
    };
    let header_start = (0..open).rev().find(|i| boundary(*i)).map_or(0, |i| i + 1);
    let statement_start = (0..at).rev().find(|i| boundary(*i)).map_or(0, |i| i + 1);
    let statement_end = (at..tokens.len())
        .find(|i| boundary(*i))
        .unwrap_or(tokens.len());
    let text = |range: std::ops::Range<usize>| {
        let mut text = String::new();
        for token in tokens.get(range).unwrap_or_default() {
            if !text.is_empty() {
                text.push(' ');
            }
            match &token.kind {
                SourceKind::Ident(value) | SourceKind::String(value) => text.push_str(value),
                SourceKind::Punct(value) => text.push(*value),
            }
        }
        text
    };
    format!(
        "{}::{}",
        text(header_start..open),
        text(statement_start..statement_end)
    )
}

fn home_scope_context(
    file: &RustFile,
    tokens: &[SourceToken],
    at: usize,
    context: String,
    operation: &str,
) -> String {
    let prefix = format!("{context}|scope:");
    if HOME_ALLOWANCES.iter().any(|allowance| {
        allowance.path == file.path
            && allowance.operation == operation
            && allowance.context.starts_with(&prefix)
    }) {
        format!("{prefix}{}", scope_context(tokens, at))
    } else {
        context
    }
}

fn joined_literal(tokens: &[SourceToken], at: usize) -> bool {
    at >= 3
        && punct(tokens.get(at - 3), '.')
        && ident(tokens.get(at - 2), "join")
        && punct(tokens.get(at - 1), '(')
}

fn home_join_context(tokens: &[SourceToken], join_dot: usize) -> Option<String> {
    let mut join_dot = join_dot;
    let mut segments: Vec<String> = Vec::new();
    loop {
        let end = join_dot.checked_sub(1)?;
        if ident(tokens.get(end), "home") {
            let mut context = if previous_punct(tokens, end, 1, '.') {
                match end.checked_sub(2).and_then(|index| tokens.get(index)) {
                    Some(SourceToken {
                        kind: SourceKind::Ident(owner),
                        ..
                    }) if matches!(owner.as_str(), "self" | "hub" | "inputs") => {
                        format!("{owner}.home")
                    }
                    _ => return None,
                }
            } else {
                "home".to_owned()
            };
            for segment in segments.iter().rev() {
                context.push('/');
                context.push_str(segment);
            }
            return Some(context);
        }
        if !punct(tokens.get(end), ')') {
            return None;
        }
        let mut depth = 0usize;
        let mut open = None;
        for i in (0..=end).rev() {
            if punct(tokens.get(i), ')') {
                depth = depth.saturating_add(1);
            }
            if punct(tokens.get(i), '(') {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    open = Some(i);
                    break;
                }
            }
        }
        let open = open?;
        let previous_dot = open.checked_sub(2)?;
        if !open
            .checked_sub(1)
            .is_some_and(|index| ident(tokens.get(index), "join"))
            || !punct(tokens.get(previous_dot), '.')
        {
            return None;
        }
        let segment = open
            .checked_add(1)
            .and_then(|index| tokens.get(index))
            .and_then(|token| {
                string(Some(token)).or(match &token.kind {
                    SourceKind::Ident(value) => Some(value.as_str()),
                    SourceKind::String(_) | SourceKind::Punct(_) => None,
                })
            })
            .unwrap_or("*");
        segments.push(segment.to_owned());
        join_dot = previous_dot;
    }
}

fn fiber_home_join(tokens: &[SourceToken], join_dot: usize) -> Option<String> {
    home_join_context(tokens, join_dot)
        .filter(|context| !context.contains("/.agents") && !context.contains("/.config"))
}

fn path_segment(value: &str, wanted: &str) -> bool {
    value.split('/').any(|part| part == wanted)
}

fn file_operation_near(tokens: &[SourceToken], at: usize) -> bool {
    let operations = [
        "read",
        "read_to_string",
        "read_dir",
        "read_lossy",
        "read_one",
        "open",
        "write",
        "write_all",
        "remove_file",
        "remove_dir",
        "remove_dir_all",
        "create_dir",
        "create_dir_all",
        "metadata",
        "new",
        "from",
    ];
    for i in at.saturating_sub(32)..at {
        if !operations
            .iter()
            .any(|operation| ident(tokens.get(i), operation))
        {
            continue;
        }
        if !punct(tokens.get(i + 1), '(') {
            continue;
        }
        if matching(tokens, i + 1, '(', ')').is_some_and(|end| end >= at) {
            return true;
        }
    }
    false
}

fn session_sites_with_tokens(file: &RustFile, tokens: &[SourceToken]) -> Vec<SourceSite> {
    let test_only = test_only_tokens(tokens);
    let mut sites = Vec::new();
    if file.krate == "log" {
        return sites;
    }
    for (i, token) in tokens.iter().enumerate() {
        if test_only.get(i).copied().unwrap_or(false) {
            continue;
        }
        let Some(value) = string(Some(token)) else {
            continue;
        };
        let join = joined_literal(tokens, i);
        let operation = if value == "sessions" && join {
            Some("join:sessions")
        } else if value == "session.lock" && join {
            Some("join:session.lock")
        } else if path_segment(value, "sessions") && (join || file_operation_near(tokens, i)) {
            Some("path:sessions")
        } else if value.rsplit('/').next() == Some("events.jsonl")
            && (join || file_operation_near(tokens, i))
        {
            Some("join:events.jsonl")
        } else {
            None
        };
        if let Some(operation) = operation {
            sites.push(SourceSite {
                path: file.path.clone(),
                line: token.line,
                context: function_context(tokens, i),
                operation: operation.to_owned(),
            });
        }
    }
    sites
}

fn prompt_literal(value: &str) -> bool {
    matches!(value, "SYSTEM.md" | "APPEND_SYSTEM.md")
}

#[cfg(test)]
fn home_sites(file: &RustFile) -> Result<Vec<SourceSite>, String> {
    Ok(home_sites_with_tokens(file, &file_tokens(file)?))
}

fn home_sites_with_tokens(file: &RustFile, tokens: &[SourceToken]) -> Vec<SourceSite> {
    let test_only = test_only_tokens(tokens);
    let mut sites = Vec::new();
    if file.krate == "config" {
        return sites;
    }
    for (i, token) in tokens.iter().enumerate() {
        if test_only.get(i).copied().unwrap_or(false) {
            continue;
        }
        let Some(value) = string(Some(token)) else {
            continue;
        };
        let join = joined_literal(tokens, i);
        let first = value.split('/').next().unwrap_or_default();
        let home_component = HOME_COMPONENTS.contains(&first);
        let prompt_candidate = prompt_literal(value);
        let home_context = if join && (home_component || prompt_candidate) {
            fiber_home_join(tokens, i - 3)
        } else {
            None
        };
        let home_root = home_context.is_some();
        let config_path =
            first == ".fiber" && matches!(value.split('/').nth(1), Some("config.json" | "config"));
        let prompt = prompt_candidate && (home_root || file_operation_near(tokens, i));
        let direct_config = config_path && (join || file_operation_near(tokens, i));
        let operation = if home_root && home_component {
            Some(format!("join:{value}"))
        } else if prompt {
            Some(format!("prompt:{value}"))
        } else if direct_config {
            Some(format!("config-path:{value}"))
        } else {
            None
        };
        if let Some(operation) = operation {
            let context = home_context.map_or_else(
                || function_context(tokens, i),
                |root| format!("{}|root:{root}", function_context(tokens, i)),
            );
            let context = home_scope_context(file, tokens, i, context, &operation);
            sites.push(SourceSite {
                path: file.path.clone(),
                line: token.line,
                context,
                operation,
            });
        }
    }
    for (i, (window, test_window)) in tokens.windows(5).zip(test_only.windows(5)).enumerate() {
        if !punct(window.first(), '.')
            || !ident(window.get(1), "join")
            || !punct(window.get(2), '(')
            || !ident(window.get(3), "name")
            || !punct(window.get(4), ')')
            || test_window.get(3).copied().unwrap_or(false)
            || function_context(tokens, i) != "fn read_one"
        {
            continue;
        }
        let Some(root) = fiber_home_join(tokens, i) else {
            continue;
        };
        let Some(token) = window.get(3) else {
            continue;
        };
        let operation = "join:prompt-name";
        let context = home_scope_context(
            file,
            tokens,
            i,
            format!("fn read_one|root:{root}"),
            operation,
        );
        sites.push(SourceSite {
            path: file.path.clone(),
            line: token.line,
            context,
            operation: operation.to_owned(),
        });
    }
    sites
}

fn consume_next_allowance(
    remaining: &mut Vec<SourceAllowance>,
    sites: &mut impl Iterator<Item = SourceSite>,
) -> bool {
    let Some(site) = sites.next() else {
        return false;
    };
    let Some(position) = remaining.iter().position(|allowance| {
        allowance.path == site.path
            && allowance.context == site.context
            && allowance.operation == site.operation
    }) else {
        return false;
    };
    let ticket = remaining.remove(position).ticket;
    ticket.strip_prefix('#').is_some_and(|number| {
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
    })
}

#[cfg(test)]
fn consume_allowance(allowances: &[SourceAllowance], site: &SourceSite) -> bool {
    let mut remaining = allowances.to_vec();
    consume_next_allowance(&mut remaining, &mut std::iter::once(site.clone()))
}

fn source_failures(files: &[RustFile], allowances: &[SourceAllowance], home: bool) -> Vec<String> {
    let mut remaining = allowances.to_vec();
    let mut failures = Vec::new();
    let production = match production_files(files) {
        Ok(production) => production,
        Err(failure) => return vec![failure],
    };
    for file in production {
        let tokens = match file_tokens(file) {
            Ok(tokens) => tokens,
            Err(failure) => return vec![failure],
        };
        let sites = if home {
            home_sites_with_tokens(file, &tokens)
        } else {
            session_sites_with_tokens(file, &tokens)
        };
        for site in sites {
            if !consume_next_allowance(&mut remaining, &mut std::iter::once(site.clone())) {
                let message = if home {
                    "Fiber-home path outside config"
                } else {
                    "session path outside log"
                };
                failures.push(format!(
                    "{}:{}: {}: {message}",
                    site.path, site.line, site.context
                ));
            }
        }
    }
    failures
}

/// Session-directory constructions and event-log paths outside `log`.
pub(crate) fn session_paths(files: &[RustFile]) -> Vec<String> {
    source_failures(files, SESSION_ALLOWANCES, false)
}

/// Fiber-home layout constructions and configuration-file reads outside `config`.
pub(crate) fn fiber_home_paths(files: &[RustFile]) -> Vec<String> {
    source_failures(files, HOME_ALLOWANCES, true)
}

fn owned_tool_definition(tokens: &[SourceToken], i: usize) -> Option<String> {
    if !ident(tokens.get(i), "name") || !punct(tokens.get(i + 1), ':') {
        return None;
    }
    if let Some(name) = string(tokens.get(i + 2))
        && punct(tokens.get(i + 3), '.')
        && ident(tokens.get(i + 4), "to_owned")
        && punct(tokens.get(i + 5), '(')
        && punct(tokens.get(i + 6), ')')
    {
        return Some(name.to_owned());
    }
    None
}

fn unrecognized_tool_definition(tokens: &[SourceToken], i: usize) -> bool {
    if !ident(tokens.get(i), "name") || !punct(tokens.get(i + 1), ':') {
        return false;
    }
    let value = i + 2;
    (ident(tokens.get(value), "String")
        && punct(tokens.get(value + 1), ':')
        && punct(tokens.get(value + 2), ':')
        && ident(tokens.get(value + 3), "from"))
        || (string(tokens.get(value)).is_some()
            && punct(tokens.get(value + 1), '.')
            && ["to_string", "into"]
                .iter()
                .any(|method| ident(tokens.get(value + 2), method)))
}

fn derived_tool_names(files: &[RustFile]) -> Result<BTreeSet<String>, String> {
    let mut names = Vec::new();
    for file in production_files(files)?
        .into_iter()
        .filter(|file| matches!(file.krate.as_str(), "tools" | "jobs"))
    {
        let tokens = file_tokens(file)?;
        let test_only = test_only_tokens(&tokens);
        for i in 0..tokens.len() {
            if test_only.get(i).copied().unwrap_or(false) {
                continue;
            }
            if let Some(name) = owned_tool_definition(&tokens, i) {
                names.push(name);
            }
        }
    }
    Ok(names.into_iter().collect())
}

fn previous_punct(tokens: &[SourceToken], at: usize, offset: usize, wanted: char) -> bool {
    at.checked_sub(offset)
        .is_some_and(|index| punct(tokens.get(index), wanted))
}

fn next_punct(tokens: &[SourceToken], at: usize, offset: usize, wanted: char) -> bool {
    punct(tokens.get(at.saturating_add(offset)), wanted)
}

fn next_ident(tokens: &[SourceToken], at: usize, offset: usize, wanted: &str) -> bool {
    ident(tokens.get(at.saturating_add(offset)), wanted)
}

fn label_context(
    file: &RustFile,
    tokens: &[SourceToken],
    i: usize,
    name: &str,
) -> Option<(&'static str, &'static str)> {
    let context = function_context(tokens, i);
    let path = file.path.as_str();
    if path == "crates/loop/src/opening.rs"
        && context == "fn render"
        && name == "shell"
        && previous_punct(tokens, i, 1, '(')
        && next_punct(tokens, i, 1, ',')
        && next_ident(tokens, i, 2, "environment")
        && next_punct(tokens, i, 3, '.')
        && next_ident(tokens, i, 4, "shell")
    {
        return Some(("render", "fills the opening environment template"));
    }
    if path == "crates/loop/src/status.rs"
        && context == "fn key"
        && name == "jobs"
        && previous_punct(tokens, i, 1, '(')
        && previous_punct(tokens, i, 2, '>')
        && previous_punct(tokens, i, 3, '=')
        && next_punct(tokens, i, 1, ',')
        && next_ident(tokens, i, 2, "None")
    {
        return Some(("key", "names a session state key"));
    }
    if path == "crates/loop/src/skills.rs"
        && context == "fn commands"
        && name == "skill"
        && previous_punct(tokens, i, 1, '{')
        && previous_ident(tokens, i, 2, "model_invocable")
        && next_punct(tokens, i, 1, '}')
        && next_ident(tokens, i, 2, "else")
    {
        return Some(("commands", "labels a listed command"));
    }
    if path == "crates/loop/src/compaction/carry.rs"
        && context == "fn restart_from"
        && name == "jobs"
        && previous_punct(tokens, i, 1, '(')
        && next_punct(tokens, i, 1, ',')
        && next_ident(tokens, i, 2, "listed")
        && next_punct(tokens, i, 3, '.')
        && next_ident(tokens, i, 4, "join")
    {
        return Some(("restart_from", "fills the compaction template"));
    }
    None
}

fn previous_ident(tokens: &[SourceToken], at: usize, offset: usize, wanted: &str) -> bool {
    at.checked_sub(offset)
        .is_some_and(|index| ident(tokens.get(index), wanted))
}

fn label_allowance_matches(
    allowance: &LabelAllowance,
    path: &str,
    function: &str,
    context: &str,
    name: &str,
    reason: &str,
) -> bool {
    allowance.path == path
        && allowance.function == function
        && allowance.context == context
        && allowance.name == name
        && allowance.reason == reason
}

#[cfg(test)]
fn loop_sites(
    file: &RustFile,
    names: &BTreeSet<String>,
) -> Result<(Vec<SourceSite>, Vec<String>), String> {
    Ok(loop_sites_with_tokens(file, &file_tokens(file)?, names))
}

fn loop_sites_with_tokens(
    file: &RustFile,
    tokens: &[SourceToken],
    names: &BTreeSet<String>,
) -> (Vec<SourceSite>, Vec<String>) {
    let test_only = test_only_tokens(tokens);
    let mut label_allowances = LABEL_ALLOWANCES.to_vec();
    let mut sites = Vec::new();
    let mut failures = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        if test_only.get(i).copied().unwrap_or(false) {
            continue;
        }
        if matches!(file.krate.as_str(), "tools" | "jobs")
            && unrecognized_tool_definition(tokens, i)
        {
            failures.push(format!(
                "{}:{}: unrecognized owned tool-name definition",
                file.path, token.line
            ));
        }
        if file.krate != "loop" {
            continue;
        }
        let Some(name) = string(Some(token)).filter(|name| names.contains(*name)) else {
            continue;
        };
        let mut context = function_context(tokens, i);
        // D-3053-2 requires these two tools' text fields to be recognised
        // only in the reviewer history renderer, never permission dispatch.
        if file.path == "crates/loop/src/reviewer/budget.rs"
            && matches!(
                context.as_str(),
                "fn editable" | "fn cuts_to" | "fn history"
            )
            && matches!(name, "write" | "edit")
        {
            continue;
        }
        if let Some((function, reason)) = label_context(file, tokens, i, name) {
            let label = match (file.path.as_str(), name) {
                ("crates/loop/src/opening.rs", "shell") => Some("environment-template"),
                ("crates/loop/src/status.rs", "jobs") => Some("state-key"),
                ("crates/loop/src/skills.rs", "skill") => Some("command-tag"),
                ("crates/loop/src/compaction/carry.rs", "jobs") => Some("template-key"),
                _ => None,
            };
            let exception = label.is_some_and(|label| {
                let matching = label_allowances.iter().position(|allowance| {
                    label_allowance_matches(
                        allowance,
                        file.path.as_str(),
                        function,
                        label,
                        name,
                        reason,
                    )
                });
                if let Some(index) = matching {
                    label_allowances.remove(index);
                    true
                } else {
                    false
                }
            });
            if exception {
                continue;
            }
            context = format!("{context} | {reason}");
        }
        sites.push(SourceSite {
            path: file.path.clone(),
            line: token.line,
            context,
            operation: format!("tool:{name}"),
        });
    }
    (sites, failures)
}

/// Built-in tool identities named by loop production source.
pub(crate) fn loop_tool_names(files: &[RustFile]) -> Vec<String> {
    let production = match production_files(files) {
        Ok(production) => production,
        Err(failure) => return vec![failure],
    };
    let names = match derived_tool_names(files) {
        Ok(names) => names,
        Err(failure) => return vec![failure],
    };
    let mut failures = Vec::new();
    for file in production {
        let tokens = match file_tokens(file) {
            Ok(tokens) => tokens,
            Err(failure) => return vec![failure],
        };
        let (sites, definitions) = loop_sites_with_tokens(file, &tokens, &names);
        failures.extend(definitions);
        failures.extend(sites.into_iter().map(|site| {
            format!(
                "{}:{}: built-in tool name {}",
                site.path,
                site.line,
                site.operation.trim_start_matches("tool:")
            )
        }));
    }
    failures
}

#[cfg(test)]
#[path = "rules_tests.rs"]
mod tests;

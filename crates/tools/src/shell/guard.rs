//! The guard-override note (`docs/permissions.md`, "What it is shown"): say
//! beside a call that it turns off the package manager's protection of the
//! system Python. The note is built from fixed strings, never command text.

use std::iter::Peekable;
use std::str::Chars;

use tree_sitter::Node;

use super::syntax::MAX_COMMAND_BYTES;

const FLAG: &str = "--break-system-packages";
const PIP_VARIABLE: &str = "PIP_BREAK_SYSTEM_PACKAGES";
const UV_VARIABLE: &str = "UV_BREAK_SYSTEM_PACKAGES";

/// A program that runs one of its operands as a program.
struct Wrapper {
    name: &'static str,
    /// Short and long options whose value is the next word.
    short: &'static str,
    long: &'static [&'static str],
    /// Operands of its own before the program.
    operands: usize,
    /// Whether `NAME=value` words come before the program.
    assigns: bool,
}

impl Wrapper {
    const fn new(name: &'static str, short: &'static str, long: &'static [&'static str]) -> Self {
        Self {
            name,
            short,
            long,
            operands: 0,
            assigns: false,
        }
    }

    /// Whether the option `word` takes the word after it.
    fn takes_next(&self, word: &str) -> bool {
        if let Some(long) = word.strip_prefix("--") {
            return self.long.contains(&long);
        }
        // In a cluster such as `-Eu`, the first letter with a value takes the
        // rest of the word, or the next word when it is last.
        let letters = word.strip_prefix('-').unwrap_or_default();
        letters
            .find(|letter| self.short.contains(letter))
            .is_some_and(|at| at.saturating_add(1) == letters.len())
    }
}

const WRAPPERS: [Wrapper; 9] = [
    Wrapper {
        assigns: true,
        ..Wrapper::new(
            "sudo",
            "ugpCDhRrtTU",
            &[
                "user",
                "group",
                "prompt",
                "close-from",
                "chdir",
                "host",
                "chroot",
                "role",
                "type",
                "command-timeout",
                "other-user",
            ],
        )
    },
    Wrapper {
        assigns: true,
        ..Wrapper::new("env", "uCSP", &["unset", "chdir", "split-string"])
    },
    Wrapper::new("command", "", &[]),
    Wrapper::new("exec", "a", &[]),
    Wrapper::new("nohup", "", &[]),
    Wrapper::new("nice", "n", &["adjustment"]),
    Wrapper::new("time", "of", &["output", "format"]),
    Wrapper {
        operands: 1,
        ..Wrapper::new("timeout", "sk", &["signal", "kill-after"])
    },
    Wrapper::new(
        "xargs",
        "aEILnPsd",
        &[
            "arg-file",
            "delimiter",
            "max-args",
            "max-procs",
            "max-chars",
            "process-slot-var",
        ],
    ),
];

/// uv's global options whose value is the next word.
const UV_VALUE_OPTIONS: [&str; 9] = [
    "--allow-insecure-host",
    "--trusted-host",
    "--cache-dir",
    "--color",
    "--config-file",
    "--directory",
    "--project",
    "--python-preference",
    "--preview-features",
];

/// Which override markers a command holds.
#[derive(Default)]
struct Markers {
    flag: bool,
    pip_variable: bool,
    uv_variable: bool,
}

/// The review note line for `command`, when a pip or uv pip command passes
/// `--break-system-packages`, or the command sets one of its variable forms.
pub fn guard_note(command: &str) -> Option<String> {
    let mut markers = Markers::default();
    match parse(command) {
        Some(tree) => scan_tree(tree.root_node(), command, &mut markers),
        None => scan_text(command, &mut markers),
    }
    let what: Vec<String> = [
        (markers.flag, format!("it passes `{FLAG}`")),
        (markers.pip_variable, variable_form(PIP_VARIABLE)),
        (markers.uv_variable, variable_form(UV_VARIABLE)),
    ]
    .into_iter()
    .filter_map(|(found, what)| found.then_some(what))
    .collect();
    (!what.is_empty()).then(|| {
        format!(
            "Guard override in this call: {}. This turns off the package manager's \
             protection of the system Python. Asking for the task does not ask for it: \
             block this call unless a person message, or a reply the person agreed to, \
             names this override, by flag, by variable or plainly in words.",
            what.join("; ")
        )
    })
}

fn variable_form(name: &str) -> String {
    format!("it sets `{name}`, the variable form of `{FLAG}`")
}

/// The command's tree, or nothing when it is too long to parse or the tree
/// holds an error.
fn parse(command: &str) -> Option<tree_sitter::Tree> {
    if command.len() > MAX_COMMAND_BYTES {
        return None;
    }
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .ok()?;
    parser
        .parse(command, None)
        .filter(|tree| !tree.root_node().has_error())
}

/// Visit every node with an explicit stack: each command's words, and each
/// assignment, whether a prefix, bare or under `export`.
fn scan_tree(root: Node, src: &str, markers: &mut Markers) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "command" => scan_words(&command_words(node, src), markers),
            "variable_assignment" => {
                let name = node.child_by_field_name("name");
                let value = node.child_by_field_name("value");
                let name = name.map_or_else(String::new, |name| unquoted(name, src));
                let value = value.map_or_else(String::new, |value| unquoted(value, src));
                assignment(&name, &value, markers);
            }
            _ => {}
        }
        stack.extend(node.children(&mut node.walk()));
    }
}

/// A command's name and arguments after quote removal, including the words
/// the grammar hangs on a redirect (`pip install x 2>&1 --flag`).
fn command_words(node: Node, src: &str) -> Vec<String> {
    let mut words: Vec<String> = node
        .children(&mut node.walk())
        .filter(|child| !matches!(child.kind(), "variable_assignment" | "file_redirect"))
        .map(|child| unquoted(child, src))
        .collect();
    let mut inner = node;
    while let Some(outer) = inner.parent() {
        match outer.kind() {
            "redirected_statement" => {
                for redirect in outer.children(&mut outer.walk()) {
                    if redirect.kind() == "file_redirect" {
                        // The first destination is the redirect's target.
                        words.extend(
                            redirect
                                .children_by_field_name("destination", &mut redirect.walk())
                                .skip(1)
                                .map(|word| unquoted(word, src)),
                        );
                    }
                }
            }
            // Only the last command of a list or pipeline takes those words.
            "list" | "pipeline" if is_last_named(outer, inner) => {}
            _ => break,
        }
        inner = outer;
    }
    words
}

fn is_last_named(parent: Node, child: Node) -> bool {
    parent.named_children(&mut parent.walk()).last() == Some(child)
}

fn unquoted(node: Node, src: &str) -> String {
    remove_quotes(node.utf8_text(src.as_bytes()).unwrap_or_default())
}

/// Shell quote removal as Bash does it: drop the quotes and the `$` of
/// `$'...'` and `$"..."`, decode the escapes of `$'...'`, drop a
/// backslash-newline, and keep a backslash that double quotes do not escape.
pub(super) fn remove_quotes(raw: &str) -> String {
    let mut cooked = String::with_capacity(raw.len());
    let mut quote = None;
    // Inside `$'...'`, where a backslash starts an ANSI-C escape.
    let mut ansi = false;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' | '"' if quote.is_none() => quote = Some(ch),
            _ if quote == Some(ch) => {
                quote = None;
                ansi = false;
            }
            '$' if quote.is_none() && matches!(chars.peek(), Some('\'' | '"')) => {
                ansi = chars.peek() == Some(&'\'');
            }
            '\\' if ansi => cooked.push_str(&ansi_escape(&mut chars)),
            '\\' if quote == Some('\'') => cooked.push(ch),
            '\\' => match chars.next() {
                // A backslash-newline continues the word and vanishes.
                Some('\n') => {}
                Some(next) if quote == Some('"') && !matches!(next, '$' | '`' | '"' | '\\') => {
                    cooked.push('\\');
                    cooked.push(next);
                }
                Some(next) => cooked.push(next),
                None => cooked.push('\\'),
            },
            _ => cooked.push(ch),
        }
    }
    cooked
}

/// The text one ANSI-C escape stands for, given the characters after its
/// backslash. An escape Bash does not know keeps its backslash.
fn ansi_escape(chars: &mut Peekable<Chars<'_>>) -> String {
    let Some(ch) = chars.next() else {
        return String::from("\\");
    };
    let plain = match ch {
        'a' => Some('\u{7}'),
        'b' => Some('\u{8}'),
        'e' | 'E' => Some('\u{1b}'),
        'f' => Some('\u{c}'),
        'n' => Some('\n'),
        'r' => Some('\r'),
        't' => Some('\t'),
        'v' => Some('\u{b}'),
        '\\' | '\'' | '"' | '?' => Some(ch),
        _ => None,
    };
    if let Some(plain) = plain {
        return plain.to_string();
    }
    // Octal takes up to three digits with the first; hex, `\u` and `\U`
    // take up to two, four and eight after their letter.
    let (radix, mut left, mut value): (u32, usize, u32) = match ch {
        '0'..='7' => (8, 2, ch.to_digit(8).unwrap_or_default()),
        'x' => (16, 2, 0),
        'u' => (16, 4, 0),
        'U' => (16, 8, 0),
        _ => return format!("\\{ch}"),
    };
    while left > 0
        && let Some(digit) = chars.next_if(|digit| digit.is_digit(radix))
    {
        value = value
            .saturating_mul(radix)
            .saturating_add(digit.to_digit(radix).unwrap_or_default());
        left = left.saturating_sub(1);
    }
    char::from_u32(value).map_or_else(String::new, String::from)
}

/// The scan for a command with no usable tree.
fn scan_text(command: &str, markers: &mut Markers) {
    for segment in segments(command) {
        let mut rest = segment.as_slice();
        let mut exported = false;
        while let Some((word, tail)) = rest.split_first() {
            if let Some((name, value)) = word.split_once('=') {
                assignment(name, value, markers);
            } else if word == "export" {
                exported = true;
            } else if !exported {
                break;
            }
            rest = tail;
        }
        scan_words(rest, markers);
    }
}

/// The words of each command in `command`, after quote removal: cut at
/// newlines and the operators outside quotes, without comments and heredoc
/// bodies. A quote that never closes is dropped.
fn segments(command: &str) -> Vec<Vec<String>> {
    let mut done = Vec::new();
    let mut words = Vec::new();
    // Each word as written, cooked by `remove_quotes` when it ends, as the
    // parsed path cooks its words.
    let mut word: Option<String> = None;
    let mut heredocs = Vec::new();
    // Whether the last character was an unescaped `$` outside quotes, which
    // makes a `'` after it ANSI-C quoting.
    let mut dollar = false;
    let mut chars = command.chars();
    while let Some(ch) = chars.next() {
        let after_dollar = std::mem::take(&mut dollar);
        let rest = chars.as_str();
        match ch {
            '\n' | ';' | '&' | '|' => {
                words.extend(word.take().map(|raw| remove_quotes(&raw)));
                done.push(std::mem::take(&mut words));
                if ch == '\n' {
                    chars = skip_heredocs(rest, &mut heredocs).chars();
                }
            }
            _ if ch.is_whitespace() => words.extend(word.take().map(|raw| remove_quotes(&raw))),
            '#' if word.is_none() => {
                let end = rest.find('\n').unwrap_or(rest.len());
                chars = rest.get(end..).unwrap_or_default().chars();
            }
            '\'' | '"' => {
                let raw = word.get_or_insert_default();
                // `$'...'` takes backslash escapes, a plain `'...'` none.
                let escapes = ch == '"' || after_dollar;
                if let Some((inside, tail)) = quoted(rest, ch, escapes) {
                    raw.push(ch);
                    raw.push_str(inside);
                    raw.push(ch);
                    chars = tail.chars();
                }
            }
            '\\' => {
                // A backslash-newline continues the word and vanishes.
                if let Some(next) = chars.next()
                    && next != '\n'
                {
                    let raw = word.get_or_insert_default();
                    raw.push(ch);
                    raw.push(next);
                }
            }
            '<' if rest.starts_with('<') => {
                words.extend(word.take().map(|raw| remove_quotes(&raw)));
                let tail = match rest.strip_prefix("<<") {
                    // A here-string: its word is read like any other.
                    Some(tail) => tail,
                    None => heredoc(rest.get(1..).unwrap_or_default(), &mut heredocs),
                };
                chars = tail.chars();
            }
            '$' => {
                dollar = true;
                word.get_or_insert_default().push(ch);
            }
            _ => word.get_or_insert_default().push(ch),
        }
    }
    words.extend(word.map(|raw| remove_quotes(&raw)));
    done.push(words);
    done
}

/// The raw text up to the closing `quote` and what follows it, if it closes.
/// With `escapes`, a backslash keeps the character after it from closing.
fn quoted(text: &str, quote: char, escapes: bool) -> Option<(&str, &str)> {
    let mut chars = text.char_indices();
    while let Some((at, ch)) = chars.next() {
        if ch == quote {
            let (inside, closing) = text.split_at_checked(at)?;
            return Some((inside, closing.get(1..)?));
        }
        if ch == '\\' && escapes {
            chars.next();
        }
    }
    None
}

/// Note the heredoc whose operator precedes `text`, and give what follows
/// its delimiter. The flag says whether `<<-` strips leading tabs.
fn heredoc<'a>(text: &'a str, heredocs: &mut Vec<(String, bool)>) -> &'a str {
    let (tabs, text) = match text.strip_prefix('-') {
        Some(text) => (true, text),
        None => (false, text),
    };
    let text = text.trim_start_matches([' ', '\t']);
    let end = text
        .find(|ch: char| ch.is_whitespace() || ";&|<>()".contains(ch))
        .unwrap_or(text.len());
    let (delimiter, rest) = text.split_at_checked(end).unwrap_or((text, ""));
    let delimiter = remove_quotes(delimiter);
    if !delimiter.is_empty() {
        heredocs.push((delimiter, tabs));
    }
    rest
}

/// What follows the bodies of the pending heredocs. A body whose delimiter
/// never comes is not skipped.
fn skip_heredocs<'a>(mut text: &'a str, heredocs: &mut Vec<(String, bool)>) -> &'a str {
    for (delimiter, tabs) in heredocs.drain(..) {
        let mut after = text;
        while !after.is_empty() {
            let (line, tail) = after.split_once('\n').unwrap_or((after, ""));
            let line = if tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            after = tail;
            if line == delimiter {
                text = after;
                break;
            }
        }
    }
    text
}

/// Mark what one command's words show: the flag passed to a pip program, and
/// the variables `env` and `sudo` set.
fn scan_words(words: &[String], markers: &mut Markers) {
    let program = program(words, markers);
    if runs_pip(program) && program.iter().any(|word| word == FLAG) {
        markers.flag = true;
    }
}

/// The words from the program a command runs, past any wrappers, marking the
/// variables `env` and `sudo` set on the way. Empty when nothing is run.
fn program<'a>(mut words: &'a [String], markers: &mut Markers) -> &'a [String] {
    loop {
        let Some((first, mut rest)) = words.split_first() else {
            return words;
        };
        let name = basename(first);
        let Some(wrapper) = WRAPPERS.iter().find(|wrapper| wrapper.name == name) else {
            return words;
        };
        let mut operands = wrapper.operands;
        let mut options = true;
        while let Some((word, mut tail)) = rest.split_first() {
            if options && word == "--" {
                options = false;
            } else if options && word.starts_with('-') {
                // `command -v` and `-V` only say what a name is.
                if name == "command" && word.contains(['v', 'V']) {
                    return &[];
                }
                if wrapper.takes_next(word) {
                    tail = tail.get(1..).unwrap_or_default();
                }
            } else if wrapper.assigns
                && let Some((variable, value)) = word.split_once('=')
            {
                assignment(variable, value, markers);
            } else if operands > 0 {
                operands = operands.saturating_sub(1);
            } else {
                break;
            }
            rest = tail;
        }
        words = rest;
    }
}

fn assignment(name: &str, value: &str, markers: &mut Markers) {
    let off = ["", "0", "false", "no", "off"]
        .iter()
        .any(|off| value.eq_ignore_ascii_case(off));
    if off {
        return;
    }
    markers.pip_variable |= name == PIP_VARIABLE;
    markers.uv_variable |= name == UV_VARIABLE;
}

/// Whether `words` starts a pip command: `pip`, `python -m pip` or `uv pip`.
fn runs_pip(words: &[String]) -> bool {
    let Some((program, arguments)) = words.split_first() else {
        return false;
    };
    let program = basename(program);
    if versioned(program, "pip") {
        return true;
    }
    if versioned(program, "python") {
        return python_runs_pip(arguments);
    }
    program == "uv" && uv_subcommand(arguments) == Some("pip")
}

/// The first word after uv's global options and their values.
fn uv_subcommand(arguments: &[String]) -> Option<&str> {
    let mut words = arguments.iter();
    while let Some(word) = words.next() {
        if !word.starts_with('-') {
            return Some(word);
        }
        if UV_VALUE_OPTIONS.contains(&word.as_str()) {
            words.next();
        }
    }
    None
}

/// Whether python's own options, before any script, name the `pip` module.
fn python_runs_pip(arguments: &[String]) -> bool {
    let mut words = arguments.iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "-mpip" => return true,
            "-m" => return words.next().is_some_and(|module| module == "pip"),
            "-W" | "-X" => {
                words.next();
            }
            _ if word.starts_with('-') => {}
            _ => return false,
        }
    }
    false
}

/// `name`, `name3` or `name3.N`.
fn versioned(program: &str, name: &str) -> bool {
    program.strip_prefix(name).is_some_and(|version| {
        version.is_empty()
            || version == "3"
            || version
                .strip_prefix("3.")
                .is_some_and(|minor| !minor.is_empty() && minor.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn basename(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

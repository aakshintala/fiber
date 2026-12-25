//! The guard-override note (`docs/permissions.md`, "What it is shown"): say
//! beside a call that it turns off the package manager's protection of the
//! system Python. The note is built from fixed strings, never command text.

use tree_sitter::Node;

use super::syntax::MAX_COMMAND_BYTES;

const FLAG: &str = "--break-system-packages";
const PIP_VARIABLE: &str = "PIP_BREAK_SYSTEM_PACKAGES";
const UV_VARIABLE: &str = "UV_BREAK_SYSTEM_PACKAGES";

/// Programs that run a later word of their command line as a program.
const WRAPPERS: [&str; 9] = [
    "sudo", "env", "command", "exec", "nohup", "nice", "time", "timeout", "xargs",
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

/// Shell quote removal: drop the quotes and the escaping backslashes.
fn remove_quotes(raw: &str) -> String {
    let mut cooked = String::with_capacity(raw.len());
    let mut quote = None;
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' | '"' if quote.is_none() => quote = Some(ch),
            _ if quote == Some(ch) => quote = None,
            '\\' if quote != Some('\'') => cooked.extend(chars.next()),
            _ => cooked.push(ch),
        }
    }
    cooked
}

/// The scan for a command with no usable tree: cut at newlines and the
/// operators, then at blanks. It ignores quoting across words.
fn scan_text(command: &str, markers: &mut Markers) {
    for segment in command.split(['\n', ';', '&', '|']) {
        let words: Vec<&str> = segment
            .split_whitespace()
            .map(|word| word.trim_matches(['\'', '"']))
            .collect();
        let mut rest = words.as_slice();
        let mut exported = false;
        while let Some((word, tail)) = rest.split_first() {
            if let Some((name, value)) = word.split_once('=') {
                assignment(name, value.trim_matches(['\'', '"']), markers);
            } else if *word == "export" {
                exported = true;
            } else if !exported {
                break;
            }
            rest = tail;
        }
        let words: Vec<String> = rest.iter().map(|word| (*word).to_owned()).collect();
        scan_words(&words, markers);
    }
}

/// Mark what one command's words show: the flag after a pip program, and the
/// variables `env` sets.
fn scan_words(words: &[String], markers: &mut Markers) {
    let Some(first) = words.first() else {
        return;
    };
    let wrapped = WRAPPERS.contains(&basename(first));
    let reach = if wrapped { words.len() } else { 1 };
    if let Some(start) = (0..reach).find(|&at| runs_pip(words.get(at..).unwrap_or_default()))
        && words.iter().skip(start).any(|word| word == FLAG)
    {
        markers.flag = true;
    }
    if let Some(env) = words
        .iter()
        .take(reach)
        .position(|word| basename(word) == "env")
    {
        env_assignments(words.iter().skip(env.saturating_add(1)), markers);
    }
}

/// The `NAME=value` operands of `env`, up to the program it runs.
fn env_assignments<'a>(mut words: impl Iterator<Item = &'a String>, markers: &mut Markers) {
    while let Some(word) = words.next() {
        if matches!(word.as_str(), "-u" | "-C" | "--unset" | "--chdir") {
            words.next();
        } else if let Some((name, value)) = word.split_once('=') {
            assignment(name, value, markers);
        } else if !word.starts_with('-') {
            return;
        }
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
    program == "uv"
        && arguments
            .iter()
            .find(|word| !word.starts_with('-'))
            .is_some_and(|word| word == "pip")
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

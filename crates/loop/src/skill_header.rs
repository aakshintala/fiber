//! The header of a `SKILL.md` (`docs/system-prompt.md`, "Skills"): the
//! YAML subset Fiber reads between the opening and closing `---` lines.
//! Only `name`, `description`, `disable-model-invocation` and
//! `argument-hint` are kept; every other key is skipped by its indentation.

/// What a skill's header gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Header {
    /// The skill's name, trimmed.
    pub(crate) name: String,
    /// Its description, trimmed.
    pub(crate) description: String,
    /// `false` when `disable-model-invocation` is `true`.
    pub(crate) model_invocable: bool,
    /// `argument-hint`, trimmed; `None` when absent, empty, or not a
    /// string or flow collection.
    pub(crate) argument_hint: Option<String>,
}

/// Why a skill is left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Invalid {
    /// No opening or closing `---`, a malformed line, a repeated key, or
    /// malformed YAML syntax in a recognized value.
    DoesNotParse,
    /// `name` is missing, empty, or not a YAML string.
    NoName,
    /// `description` is missing, empty, or not a YAML string.
    NoDescription,
}

/// A recognized YAML value, with flow collections kept as their source text.
#[derive(Debug, Clone, PartialEq, Eq)]
enum YamlValue {
    String(String),
    Boolean(bool),
    Flow(String),
    Other,
}

/// One top-level entry: its key, the text after `key:` and the lines
/// below it (indented or blank).
struct Entry<'a> {
    key: &'a str,
    inline: &'a str,
    rest: Vec<&'a str>,
}

/// The skill's body: the text after the header's closing `---` line,
/// with blank lines at either end removed. `None` when there is no header
/// (no opening or closing `---`). Everything after the closing fence is
/// the body, including a later `---` line.
pub(crate) fn body(text: &str) -> Option<String> {
    // The fences, read like `parse` reads them: exactly `---`, down to
    // the `\r` of a CRLF ending.
    let mut consumed = 0;
    let mut rest = None;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        consumed += line.len();
        let without_newline = line.strip_suffix('\n').unwrap_or(line);
        let stripped = without_newline
            .strip_suffix('\r')
            .unwrap_or(without_newline);
        if stripped == "---" {
            if index > 0 {
                rest = Some(&text[consumed..]);
                break;
            }
        } else if index == 0 {
            return None;
        }
    }
    let rest = rest?;
    let lines: Vec<&str> = rest.lines().collect();
    let start = lines
        .iter()
        .position(|line| !line.trim().is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map_or(start, |last| last + 1);
    Some(lines.get(start..end)?.join("\n"))
}

/// Parses the header at the start of `text`.
pub(crate) fn parse(text: &str) -> Result<Header, Invalid> {
    let mut lines = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));
    if lines.next() != Some("---") {
        return Err(Invalid::DoesNotParse);
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut closed = false;
    for line in lines {
        if line == "---" {
            closed = true;
            break;
        }
        if line.trim().is_empty() {
            if let Some(entry) = entries.last_mut() {
                entry.rest.push(line);
            }
        } else if line.starts_with([' ', '\t']) {
            match entries.last_mut() {
                Some(entry) => entry.rest.push(line),
                // An indented comment before the first key.
                None if line.trim_start().starts_with('#') => {}
                None => return Err(Invalid::DoesNotParse),
            }
        } else if line.starts_with('#') {
            // A comment at column 0.
        } else {
            let (key, inline) = split_key(line).ok_or(Invalid::DoesNotParse)?;
            if entries.iter().any(|entry| entry.key == key) {
                return Err(Invalid::DoesNotParse);
            }
            entries.push(Entry {
                key,
                inline,
                rest: Vec::new(),
            });
        }
    }
    if !closed {
        return Err(Invalid::DoesNotParse);
    }
    let value = |key: &str| -> Result<Option<YamlValue>, Invalid> {
        entries
            .iter()
            .find(|entry| entry.key == key)
            .map(parse_value)
            .transpose()
    };
    let name = match value("name")? {
        Some(YamlValue::String(name)) => name,
        _ => String::new(),
    };
    let description = match value("description")? {
        Some(YamlValue::String(description)) => description,
        _ => String::new(),
    };
    let disabled = matches!(
        value("disable-model-invocation")?,
        Some(YamlValue::Boolean(true))
    );
    let argument_hint = match value("argument-hint")? {
        Some(YamlValue::String(hint) | YamlValue::Flow(hint)) if !hint.is_empty() => Some(hint),
        _ => None,
    };
    if name.is_empty() {
        return Err(Invalid::NoName);
    }
    if description.is_empty() {
        return Err(Invalid::NoDescription);
    }
    Ok(Header {
        name,
        description,
        model_invocable: !disabled,
        argument_hint,
    })
}

/// `key: value` split at its first colon, when the key is `[A-Za-z0-9_-]+`
/// and the colon ends the line or is followed by a space. The value is
/// trimmed.
fn split_key(line: &str) -> Option<(&str, &str)> {
    let colon = line.find(':')?;
    let (key, after) = (&line[..colon], &line[colon + 1..]);
    let key_ok = !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let spaced = after.is_empty() || after.starts_with([' ', '\t']);
    (key_ok && spaced).then(|| (key, after.trim()))
}

/// Parses one recognized entry into the YAML subset used by skill headers.
fn parse_value(entry: &Entry) -> Result<YamlValue, Invalid> {
    let inline = entry.inline;
    if let Some(quoted) = inline.strip_prefix('\'') {
        return single_quoted(quoted).map(|text| YamlValue::String(text.trim().to_owned()));
    }
    if let Some(quoted) = inline.strip_prefix('"') {
        return double_quoted(quoted).map(|text| YamlValue::String(text.trim().to_owned()));
    }
    if let Some(block) = block_style(inline) {
        return Ok(YamlValue::String(
            block_scalar(block, &entry.rest).trim().to_owned(),
        ));
    }
    plain(inline, &entry.rest)
}

/// Text after a `'`: up to the closing quote, `''` standing for one quote.
fn single_quoted(text: &str) -> Result<String, Invalid> {
    let mut out = String::new();
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c != '\'' {
            out.push(c);
        } else if chars.next_if(|(_, next)| *next == '\'').is_some() {
            out.push('\'');
        } else {
            return closed(&text[at + 1..]).map(|()| out);
        }
    }
    Err(Invalid::DoesNotParse)
}

/// Text after a `"`: up to the closing quote, with the escapes `\\`, `\"`,
/// `\n` and `\t`. Any other backslash is kept as written.
fn double_quoted(text: &str) -> Result<String, Invalid> {
    let mut out = String::new();
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return closed(&text[at + 1..]).map(|()| out),
            '\\' => match chars.next() {
                Some((_, '\\')) => out.push('\\'),
                Some((_, '"')) => out.push('"'),
                Some((_, 'n')) => out.push('\n'),
                Some((_, 't')) => out.push('\t'),
                Some((_, other)) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return Err(Invalid::DoesNotParse),
            },
            other => out.push(other),
        }
    }
    Err(Invalid::DoesNotParse)
}

/// What may follow a closing quote: nothing, or a comment.
fn closed(after: &str) -> Result<(), Invalid> {
    let after = after.trim();
    if after.is_empty() || after.starts_with('#') {
        Ok(())
    } else {
        Err(Invalid::DoesNotParse)
    }
}

/// Whether `inline` opens a block scalar (`|` or `>`, with an optional
/// `-` or `+`, then nothing or a comment): `Some(true)` folds, `Some(false)`
/// keeps line breaks.
fn block_style(inline: &str) -> Option<bool> {
    let fold = match inline.chars().next()? {
        '>' => true,
        '|' => false,
        _ => return None,
    };
    let after = inline[1..].strip_prefix(['-', '+']).unwrap_or(&inline[1..]);
    let after = after.trim();
    (after.is_empty() || after.starts_with('#')).then_some(fold)
}

/// The indented lines of a block scalar with their common indent removed,
/// folded with spaces or kept as lines.
fn block_scalar(fold: bool, rest: &[&str]) -> String {
    let indent = rest
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or(0);
    let lines: Vec<&str> = rest
        .iter()
        // A whitespace-only line is a blank line; any other line keeps its
        // trailing spaces, so the description is sent in full.
        .map(|line| {
            if line.trim().is_empty() {
                ""
            } else {
                line.get(indent..).unwrap_or("")
            }
        })
        .collect();
    if fold {
        fold_lines(&lines)
    } else {
        lines.join("\n")
    }
}

/// A plain value with a ` #` comment cut, followed by any indented lines.
/// Empty values with nested map or list entries are non-string values.
fn plain(inline: &str, rest: &[&str]) -> Result<YamlValue, Invalid> {
    let first = without_comment(inline).trim();
    if first.is_empty() {
        let continuation: Vec<&str> = rest
            .iter()
            .map(|line| line.trim())
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();
        let Some(first_line) = continuation.first().copied() else {
            return Ok(YamlValue::Other);
        };
        if first_line == "-" || first_line.starts_with("- ") || split_key(first_line).is_some() {
            validate_nested_values(&continuation)?;
            return Ok(YamlValue::Other);
        }
        if first_line.starts_with(['[', '{']) {
            let source = continuation.join("\n");
            FlowParser::new(&source).parse()?;
            return Ok(YamlValue::Flow(source));
        }
        if is_stray_indicator(first_line) {
            return Err(Invalid::DoesNotParse);
        }
        let text = fold_lines(&continuation).trim().to_owned();
        return Ok(scalar_value(text));
    }
    if first.starts_with(['[', '{']) {
        let mut lines = vec![first];
        lines.extend(
            rest.iter()
                .map(|line| line.trim())
                .filter(|line| !line.is_empty() && !line.starts_with('#')),
        );
        let source = lines.join("\n");
        FlowParser::new(&source).parse()?;
        return Ok(YamlValue::Flow(source));
    }
    if is_stray_indicator(first) {
        return Err(Invalid::DoesNotParse);
    }
    let mut lines = vec![first];
    lines.extend(
        rest.iter()
            .map(|line| line.trim())
            .filter(|line| !line.starts_with('#')),
    );
    Ok(scalar_value(fold_lines(&lines).trim().to_owned()))
}

fn scalar_value(text: String) -> YamlValue {
    if let Some(value) = boolean(&text) {
        YamlValue::Boolean(value)
    } else if is_null(&text) || is_number(&text) {
        YamlValue::Other
    } else {
        YamlValue::String(text)
    }
}

fn without_comment(text: &str) -> &str {
    text.char_indices()
        .find(|&(at, c)| c == '#' && (at == 0 || text[..at].ends_with([' ', '\t'])))
        .map_or(text, |(at, _)| &text[..at])
}

fn validate_nested_values(lines: &[&str]) -> Result<(), Invalid> {
    for line in lines {
        let value = if *line == "-" {
            continue;
        } else if let Some(item) = line.strip_prefix("- ") {
            item.trim()
        } else if let Some((_, value)) = split_key(line) {
            value
        } else {
            continue;
        };
        let value = without_comment(value).trim();
        if value.is_empty() {
            continue;
        }
        if let Some(quoted) = value.strip_prefix('\'') {
            single_quoted(quoted)?;
        } else if let Some(quoted) = value.strip_prefix('"') {
            double_quoted(quoted)?;
        } else if block_style(value).is_some() {
            continue;
        } else if value.starts_with(['[', '{']) {
            FlowParser::new(value).parse()?;
        } else if is_stray_indicator(value) {
            return Err(Invalid::DoesNotParse);
        }
    }
    Ok(())
}

fn is_stray_indicator(text: &str) -> bool {
    let first = text.chars().next().unwrap_or_default();
    match first {
        '-' | '?' | ':' => text.chars().nth(1).is_none_or(char::is_whitespace),
        '&' | '*' | '!' | '|' | '>' | '%' | '@' | '`' | ',' | ']' | '}' => true,
        _ => false,
    }
}

fn boolean(text: &str) -> Option<bool> {
    match text {
        "true" | "True" | "TRUE" => Some(true),
        "false" | "False" | "FALSE" => Some(false),
        _ => None,
    }
}

fn is_null(text: &str) -> bool {
    matches!(text, "null" | "Null" | "NULL" | "~")
}

/// Recognizes YAML core-schema integer and floating-point spellings.
fn is_number(text: &str) -> bool {
    let compact = text.replace('_', "");
    let unsigned = compact.strip_prefix(['+', '-']).unwrap_or(compact.as_str());
    if unsigned.is_empty() {
        return false;
    }
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = unsigned.strip_prefix(prefix) {
            return !digits.is_empty() && digits.chars().all(|digit| digit.is_digit(radix));
        }
    }
    if [".inf", ".nan"]
        .iter()
        .any(|special| unsigned.eq_ignore_ascii_case(special))
    {
        return true;
    }
    compact.parse::<i128>().is_ok()
        || (compact.chars().any(|c| c == '.' || c == 'e' || c == 'E')
            && compact.parse::<f64>().is_ok())
}

/// Validates a flow sequence or mapping without interpreting its contents.
struct FlowParser {
    chars: Vec<char>,
    position: usize,
}

impl FlowParser {
    fn new(source: &str) -> Self {
        Self {
            chars: source.chars().collect(),
            position: 0,
        }
    }

    fn parse(mut self) -> Result<(), Invalid> {
        self.node(false)?;
        self.space();
        (self.position == self.chars.len())
            .then_some(())
            .ok_or(Invalid::DoesNotParse)
    }

    fn node(&mut self, map_key: bool) -> Result<(), Invalid> {
        self.space();
        match self.peek() {
            Some('[') => self.collection(false),
            Some('{') => self.collection(true),
            Some('\'') => self.quoted('\''),
            Some('"') => self.quoted('"'),
            _ => self.plain_node(map_key),
        }
    }

    fn collection(&mut self, mapping: bool) -> Result<(), Invalid> {
        self.position += 1;
        let close = if mapping { '}' } else { ']' };
        self.space();
        if self.take(close) {
            return Ok(());
        }
        loop {
            self.node(mapping)?;
            self.space();
            if mapping {
                if !self.take(':') {
                    return Err(Invalid::DoesNotParse);
                }
                self.space();
                if !matches!(self.peek(), Some(',' | '}' | ']')) {
                    self.node(false)?;
                    self.space();
                }
            }
            if self.take(close) {
                return Ok(());
            }
            if !self.take(',') {
                return Err(Invalid::DoesNotParse);
            }
            self.space();
            if self.take(close) {
                return Ok(());
            }
        }
    }

    fn plain_node(&mut self, map_key: bool) -> Result<(), Invalid> {
        let start = self.position;
        while let Some(character) = self.peek() {
            if matches!(character, ',' | ']' | '}') || (map_key && character == ':') {
                break;
            }
            if matches!(character, '[' | '{') {
                return Err(Invalid::DoesNotParse);
            }
            self.position += 1;
        }
        let text = self
            .chars
            .get(start..self.position)
            .ok_or(Invalid::DoesNotParse)?
            .iter()
            .collect::<String>();
        let text = text.trim();
        if text.is_empty() || is_stray_indicator(text) {
            Err(Invalid::DoesNotParse)
        } else {
            Ok(())
        }
    }

    fn quoted(&mut self, quote: char) -> Result<(), Invalid> {
        self.position += 1;
        while let Some(character) = self.peek() {
            self.position += 1;
            if quote == '\'' && character == '\'' {
                if self.peek() == Some('\'') {
                    self.position += 1;
                } else {
                    return Ok(());
                }
            } else if quote == '"' && character == '\\' {
                if self.peek().is_none() {
                    return Err(Invalid::DoesNotParse);
                }
                self.position += 1;
            } else if character == quote {
                return Ok(());
            }
        }
        Err(Invalid::DoesNotParse)
    }

    fn space(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.position += 1;
        }
    }

    fn take(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.position).copied()
    }
}

/// `lines` joined by one space; a blank line becomes `\n`.
fn fold_lines(lines: &[&str]) -> String {
    let mut out = String::new();
    let mut after_blank = false;
    for line in lines {
        if line.is_empty() {
            out.push('\n');
            after_blank = true;
        } else {
            if !out.is_empty() && !after_blank {
                out.push(' ');
            }
            out.push_str(line);
            after_blank = false;
        }
    }
    out
}

#[cfg(test)]
#[path = "skill_header_tests.rs"]
mod tests;

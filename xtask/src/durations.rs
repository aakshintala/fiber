//! The token scan `must-succeed` and `budget-bounds` share: which names a
//! file gives `Duration`, and what a spelled duration or `Deadline::after`
//! holds.

use proc_macro2::{Delimiter, TokenStream, TokenTree};

pub(crate) fn tokens(source: &str) -> Result<Vec<TokenTree>, String> {
    let stream: TokenStream = source
        .parse()
        .map_err(|e: proc_macro2::LexError| e.to_string())?;
    Ok(stream.into_iter().collect())
}

/// `Duration` and each name a file gives it with `use .. Duration as NAME`.
pub(crate) struct Durations(Vec<String>);

impl Durations {
    pub(crate) fn of(trees: &[TokenTree]) -> Self {
        let mut durations = Self(vec!["Duration".to_string()]);
        durations.collect_aliases(trees);
        durations
    }

    fn collect_aliases(&mut self, trees: &[TokenTree]) {
        for (i, tree) in trees.iter().enumerate() {
            if let TokenTree::Group(group) = tree {
                let inner: Vec<TokenTree> = group.stream().into_iter().collect();
                self.collect_aliases(&inner);
            } else if is_ident(Some(tree), "Duration")
                && is_ident(trees.get(i + 1), "as")
                && let Some(TokenTree::Ident(alias)) = trees.get(i + 2)
            {
                self.0.push(alias.to_string());
            }
        }
    }

    pub(crate) fn names(&self, tree: Option<&TokenTree>) -> bool {
        matches!(tree, Some(TokenTree::Ident(ident)) if self.0.contains(&ident.to_string()))
    }

    /// The value in ms, and the call as written without its path, of
    /// `[::][path::]Duration::from_secs(N)` or `from_millis(N)` and nothing
    /// else. A path before `Duration`, such as `std::time::` or
    /// `::std::time::`, is allowed, and so is a name the file gives
    /// `Duration` with `as`.
    pub(crate) fn value(&self, tokens: &[TokenTree]) -> Option<(u128, String)> {
        let [path @ .., duration, c1, c2, from, TokenTree::Group(call)] = tokens else {
            return None;
        };
        if !(self.names(Some(duration))
            && is_punct(Some(c1), ':')
            && is_punct(Some(c2), ':')
            && call.delimiter() == Delimiter::Parenthesis)
        {
            return None;
        }
        let path = match path {
            [root_a, root_b, rest @ ..]
                if is_punct(Some(root_a), ':') && is_punct(Some(root_b), ':') =>
            {
                rest
            }
            _ => path,
        };
        // A short last chunk matches no segment, so this also checks the length.
        let path_is_segments = path.chunks(3).all(|segment| {
            matches!(segment, [TokenTree::Ident(_), a, b] if is_punct(Some(a), ':') && is_punct(Some(b), ':'))
        });
        if !path_is_segments {
            return None;
        }
        let inner: Vec<TokenTree> = call.stream().into_iter().collect();
        let [number] = inner.as_slice() else {
            return None;
        };
        let n = u128::from(single_integer(number)?);
        let ms = match from.to_string().as_str() {
            "from_secs" => n * 1000,
            "from_millis" => n,
            _ => return None,
        };
        Some((ms, format!("{duration}::{from}({})", call.stream())))
    }
}

/// The value of an integer literal, `_` separators, a `0x`, `0o` or `0b`
/// radix prefix and an unsigned or signed type suffix allowed.
fn single_integer(tree: &TokenTree) -> Option<u64> {
    let TokenTree::Literal(literal) = tree else {
        return None;
    };
    let text = literal.to_string().replace('_', "");
    let (radix, body) = match text.get(..2) {
        Some("0x") => (16, &text[2..]),
        Some("0o") => (8, &text[2..]),
        Some("0b") => (2, &text[2..]),
        _ => (10, text.as_str()),
    };
    let digits: String = body.chars().take_while(|c| c.is_digit(radix)).collect();
    let rest = &body[digits.len()..];
    if !(rest.is_empty() || rest.starts_with('u') || rest.starts_with('i')) {
        return None;
    }
    u64::from_str_radix(&digits, radix).ok()
}

/// Whether `trees[i]` is the `after` of `Deadline::after`, with any path
/// before `Deadline`.
pub(crate) fn deadline_path(trees: &[TokenTree], i: usize) -> bool {
    i >= 3
        && is_ident(trees.get(i - 3), "Deadline")
        && is_punct(trees.get(i - 2), ':')
        && is_punct(trees.get(i - 1), ':')
}

pub(crate) fn split_top_level(args: &[TokenTree]) -> Vec<&[TokenTree]> {
    args.split(|tree| is_punct(Some(tree), ','))
        .filter(|part| !part.is_empty())
        .collect()
}

pub(crate) fn show(ms: u128) -> String {
    if ms.is_multiple_of(1000) {
        format!("{} s", ms / 1000)
    } else {
        format!("{ms} ms")
    }
}

pub(crate) fn is_punct(tree: Option<&TokenTree>, ch: char) -> bool {
    matches!(tree, Some(TokenTree::Punct(punct)) if punct.as_char() == ch)
}

pub(crate) fn is_ident(tree: Option<&TokenTree>, word: &str) -> bool {
    matches!(tree, Some(TokenTree::Ident(ident)) if ident == word)
}

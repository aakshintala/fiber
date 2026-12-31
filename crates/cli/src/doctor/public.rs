//! The doctor text as a public issue may carry it: no credential label,
//! which after a browser sign-in is the account's email address, and no
//! other email address.

use contract::feedback::DoctorReport;

#[cfg(test)]
#[path = "public_tests.rs"]
mod tests;

/// The label that names no account, so it stays.
const DEFAULT_LABEL: &str = "default";

/// Every credential label the report names, except `default`.
pub(super) fn labels(report: &DoctorReport) -> Vec<&str> {
    report
        .model
        .credential
        .iter()
        .chain(report.providers.iter().flat_map(|p| &p.credentials))
        .map(|credential| credential.label.as_str())
        .filter(|label| *label != DEFAULT_LABEL)
        .collect()
}

/// `text` with each of `labels` as `<label>` wherever it stands as a whole
/// word, then each remaining email address as `<email>`. The whole text is
/// read, because blockers and errors quote labels and the paths that hold
/// them.
pub(super) fn public_text(text: &str, labels: &[&str]) -> String {
    let mut labels = labels.to_vec();
    // Longest first, so a label inside a longer one leaves no remainder.
    labels.sort_by_key(|label| std::cmp::Reverse(label.len()));
    let mut text = text.to_owned();
    for label in labels.into_iter().filter(|label| !label.is_empty()) {
        text = replace_word(&text, label, "<label>");
    }
    without_emails(&text)
}

/// `text` with `word` replaced where no letter or digit touches it.
fn replace_word(text: &str, word: &str, with: &str) -> String {
    let mut out = String::new();
    let mut done = 0;
    for (at, _) in text.match_indices(word) {
        let end = at + word.len();
        let inside = text[..at].ends_with(char::is_alphanumeric)
            || text[end..].starts_with(char::is_alphanumeric);
        if !inside {
            out.push_str(&text[done..at]);
            out.push_str(with);
            done = end;
        }
    }
    out.push_str(&text[done..]);
    out
}

/// `text` with each `local@domain.tld` as `<email>`.
fn without_emails(text: &str) -> String {
    let local = |c: char| c.is_alphanumeric() || "._%+-".contains(c);
    let domain = |c: char| c.is_alphanumeric() || ".-".contains(c);
    let mut out = String::new();
    let mut done = 0;
    for (at, _) in text.match_indices('@') {
        let start = done + text[done..at].trim_end_matches(local).len();
        let after = &text[at + 1..];
        let length = after.find(|c| !domain(c)).unwrap_or(after.len());
        // A full stop that ends a sentence is not part of the address.
        let host = after[..length].trim_end_matches(['.', '-']);
        if start < at && host.contains('.') {
            out.push_str(&text[done..start]);
            out.push_str("<email>");
            done = at + 1 + host.len();
        }
    }
    out.push_str(&text[done..]);
    out
}

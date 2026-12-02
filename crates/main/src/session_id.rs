//! Session identifier parsing shared by both Fiber executables.

/// Parses a session id: `s_` followed by exactly 16 lowercase hex digits.
pub(crate) fn parse(text: &str) -> Result<String, String> {
    let hex = text.strip_prefix("s_").unwrap_or("");
    let valid = hex.len() == 16
        && hex
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if valid {
        Ok(text.to_owned())
    } else {
        Err("a session id is `s_` followed by 16 lowercase hex digits".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn accepts_boundary_pair() {
        assert_eq!(
            parse("s_0000000000000000"),
            Ok("s_0000000000000000".to_owned())
        );
        assert_eq!(
            parse("s_ffffffffffffffff"),
            Ok("s_ffffffffffffffff".to_owned())
        );
    }

    #[test]
    fn rejects_boundary_pair() {
        assert!(parse("s_000000000000000").is_err());
        assert!(parse("s_10000000000000000").is_err());
    }
}

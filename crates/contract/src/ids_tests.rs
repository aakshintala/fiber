use super::{SessionId, is_minted_session_id};

#[test]
fn accepts_only_hub_minted_lowercase_session_ids() {
    assert!(is_minted_session_id("s_0123456789abcdef"));
    assert!(is_minted_session_id("s_aaaaaaaaaaaaaaaa"));

    for id in [
        "",
        "s_0123456789abcde",
        "s_0123456789abcdef0",
        "x_0123456789abcdef",
        "s_0123456789abcdeG",
        "s_0123456789abcdeF",
        "s_0123456789abcde-",
        "s_0123456789abcdeé",
    ] {
        assert!(!is_minted_session_id(id), "accepted {id:?}");
    }
}

#[test]
fn parses_a_lowercase_session_id() {
    let id = "s_0123456789abcdef";
    assert_eq!(SessionId::parse(id), Ok(SessionId(id.to_owned())));
}

#[test]
fn session_id_as_str_returns_the_exact_parsed_text() {
    let text = "s_0123456789abcdef";
    let id = SessionId::parse(text).unwrap();
    assert_eq!(id.as_str(), text);
}

#[test]
fn rejects_invalid_session_id_forms() {
    for id in [
        "",
        "x_0123456789abcdef",
        "s_0123456789abcde",
        "s_0123456789abcdef0",
        "s_0123456789abcdeF",
        "s_0123456789abcde-",
        "s_0123456789abcdeé",
    ] {
        assert!(SessionId::parse(id).is_err(), "accepted {id:?}");
    }
}

#[test]
fn session_id_serde_remains_a_transparent_string() {
    let id = SessionId("s_0123456789abcdef".to_owned());
    assert_eq!(
        serde_json::to_string(&id).expect("serialize session id"),
        "\"s_0123456789abcdef\""
    );
    assert_eq!(
        serde_json::from_str::<SessionId>("\"s_0123456789abcdef\"")
            .expect("deserialize session id"),
        id
    );
}

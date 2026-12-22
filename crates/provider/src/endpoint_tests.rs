use serde_json::json;

use contract::provider::ToolChoiceSupport;

use super::{Compat, Endpoint, ReasoningField};

fn endpoint(max_output_tokens: Option<u64>) -> Endpoint {
    Endpoint {
        max_output_tokens,
        ..Endpoint::default()
    }
}

#[test]
fn output_limit_is_the_smaller_of_the_two_that_are_set() {
    assert_eq!(endpoint(None).output_limit(None), None);
    assert_eq!(endpoint(None).output_limit(Some(1)), Some(1));
    assert_eq!(endpoint(Some(4096)).output_limit(None), Some(4096));
    assert_eq!(endpoint(Some(4096)).output_limit(Some(1)), Some(1));
    assert_eq!(endpoint(Some(4096)).output_limit(Some(9000)), Some(4096));
}

#[test]
fn compat_flags_are_read_from_data_with_thinking_budget_unset_when_absent() {
    let no_display = Compat::from_data(&serde_json::Map::new());
    assert_eq!(no_display, Compat::default());
    assert_ne!(
        Compat::from_data(json!({"thinking_display": true}).as_object().unwrap()),
        no_display
    );
    for data in [
        json!({"thinking_display": false}),
        json!({"thinking_display": "yes"}),
        json!({"thinking_display": 1}),
    ] {
        assert_eq!(
            Compat::from_data(data.as_object().unwrap()),
            no_display,
            "{data}"
        );
    }
    assert!(!no_display.thinking_budget);
    assert!(!no_display.bearer);
    for (data, want) in [
        (json!({"thinking_budget": true}), true),
        (json!({"thinking_budget": false}), false),
        (json!({"thinking_budget": "yes"}), false),
    ] {
        assert_eq!(
            Compat::from_data(data.as_object().unwrap()).thinking_budget,
            want,
            "{data}"
        );
    }
    for (data, want) in [
        (json!({"bearer": true}), true),
        (json!({"bearer": false}), false),
        (json!({"bearer": "yes"}), false),
    ] {
        assert_eq!(
            Compat::from_data(data.as_object().unwrap()).bearer,
            want,
            "{data}"
        );
    }
    assert!(!Compat::from_data(&serde_json::Map::new()).no_strict);
    for (data, want) in [
        (json!({"no_strict": true}), true),
        (json!({"no_strict": false}), false),
        (json!({"no_strict": "yes"}), false),
    ] {
        assert_eq!(
            Compat::from_data(data.as_object().unwrap()).no_strict,
            want,
            "{data}"
        );
    }
    assert!(!Compat::from_data(&serde_json::Map::new()).bedrock_invoke);
    for (data, want) in [
        (json!({"bedrock_invoke": true}), true),
        (json!({"bedrock_invoke": false}), false),
        (json!({"bedrock_invoke": 1}), false),
    ] {
        assert_eq!(
            Compat::from_data(data.as_object().unwrap()).bedrock_invoke,
            want,
            "{data}"
        );
    }
    assert!(!Compat::from_data(&serde_json::Map::new()).vertex_raw_predict);
    for (data, want) in [
        (json!({"vertex_raw_predict": true}), true),
        (json!({"vertex_raw_predict": false}), false),
        (json!({"vertex_raw_predict": 1}), false),
    ] {
        assert_eq!(
            Compat::from_data(data.as_object().unwrap()).vertex_raw_predict,
            want,
            "{data}"
        );
    }
}

#[test]
fn the_converse_flags_are_read_from_data_and_unset_when_absent_or_unknown() {
    let empty = Compat::from_data(&serde_json::Map::new());
    assert!(!empty.cache_point);
    assert_eq!(empty.reasoning_field, None);
    for (data, want) in [
        (json!({"cache_point": true}), true),
        (json!({"cache_point": false}), false),
        (json!({"cache_point": "yes"}), false),
    ] {
        assert_eq!(
            Compat::from_data(data.as_object().unwrap()).cache_point,
            want,
            "{data}"
        );
    }
    for (data, want) in [
        (
            json!({"reasoning_field": "reasoning_effort"}),
            Some(ReasoningField::ReasoningEffort),
        ),
        (
            json!({"reasoning_field": "reasoningConfig"}),
            Some(ReasoningField::ReasoningConfig),
        ),
        (json!({"reasoning_field": "reasoning_config"}), None),
        (json!({"reasoning_field": true}), None),
    ] {
        assert_eq!(
            Compat::from_data(data.as_object().unwrap()).reasoning_field,
            want,
            "{data}"
        );
    }
}

fn declared_tool_choice(value: serde_json::Value) -> Compat {
    let data = json!({"tool_choice": value});
    Compat::from_data(data.as_object().unwrap())
}

#[test]
fn tool_choice_is_read_from_data_as_one_of_four_values() {
    for (word, support) in [
        ("ignored", ToolChoiceSupport::Ignored),
        ("auto", ToolChoiceSupport::AutoOnly),
        ("none", ToolChoiceSupport::AutoOrNone),
        ("forced", ToolChoiceSupport::Forced),
    ] {
        let compat = declared_tool_choice(json!(word));
        assert_eq!(compat.tool_choice, Some(support), "{word}");
        assert_eq!(compat.tool_choice_support(), support, "{word}");
    }
}

#[test]
fn tool_choice_is_no_declaration_when_absent_unknown_or_the_wrong_type() {
    assert_eq!(Compat::from_data(&serde_json::Map::new()).tool_choice, None);
    for value in [
        json!("yes"),
        json!("Forced"),
        json!(""),
        json!(1),
        json!(true),
    ] {
        assert_eq!(
            declared_tool_choice(value.clone()).tool_choice,
            None,
            "{value}"
        );
    }
}

#[test]
fn tool_choice_support_with_no_declaration_is_auto_only() {
    assert_eq!(
        Compat::default().tool_choice_support(),
        ToolChoiceSupport::AutoOnly
    );
    assert_eq!(
        declared_tool_choice(json!("yes")).tool_choice_support(),
        ToolChoiceSupport::AutoOnly
    );
}

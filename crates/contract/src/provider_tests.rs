use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use super::*;
use crate::events::{
    CacheLifetime, CallStatus, ReasoningCompleted, TextCompleted, ToolCallCompleted,
    ToolCallRequested,
};
use crate::shapes::Failure;
use crate::shapes::Tokens;
use crate::{ActionId, GenerationId, ProviderCallId};

fn reply(actions: Vec<ReplyAction>) -> Reply {
    Reply {
        actions,
        finish: Finish::Completed,
        generation_id: Some(GenerationId("g".into())),
        tokens: Tokens {
            input: 0,
            cache_read: 0,
            cache_write: BTreeMap::new(),
            output: 0,
        },
        web_searches: None,
        cost: None,
        input_size: InputSize::default(),
    }
}

#[test]
fn text_joins_text_parts_in_order_and_skips_the_rest() {
    let mixed = reply(vec![
        ReplyAction::Text(TextCompleted {
            text: "A".into(),
            provider_item: None,
        }),
        ReplyAction::Reasoning(ReasoningCompleted {
            text: "think".into(),
            provider_item: None,
        }),
        ReplyAction::ToolCall(ToolCallRequested {
            name: "get_weather".into(),
            arguments: json!({}),
            provider_id: Some(ProviderCallId("c".into())),
            repair: None,
            ran_by: None,
            provider_item: None,
        }),
        ReplyAction::Hosted(HostedCall {
            call: ToolCallRequested {
                name: "web_search".into(),
                arguments: json!({"query": "q"}),
                provider_id: Some(ProviderCallId("srvtoolu_01".into())),
                repair: None,
                ran_by: None,
                provider_item: Some(json!({"type": "server_tool_use"})),
            },
            completed: ToolCallCompleted {
                status: CallStatus::Completed,
                reason: None,
                error: None,
                process: None,
                content: vec![crate::shapes::ContentPart::Text {
                    text: "hosted result".into(),
                }],
                details: None,
                artifact: None,
                kept: None,
                changes: None,
                control: None,
                changed_by: None,
                provider_item: Some(json!({"type": "web_search_tool_result"})),
                hosts_surfaced: Vec::new(),
                loaded: None,
                protected_paths: None,
            },
        }),
        ReplyAction::Text(TextCompleted {
            text: "B".into(),
            provider_item: None,
        }),
    ]);
    assert_eq!(mixed.text(), "AB");

    let none = reply(vec![
        ReplyAction::Reasoning(ReasoningCompleted {
            text: "think".into(),
            provider_item: None,
        }),
        ReplyAction::ToolCall(ToolCallRequested {
            name: "get_weather".into(),
            arguments: json!({}),
            provider_id: None,
            repair: None,
            ran_by: None,
            provider_item: None,
        }),
    ]);
    assert_eq!(none.text(), "");
}

struct Fake;

impl Provider for Fake {
    fn wire_tools(&self, _: &[ToolDefinition]) -> Vec<Map<String, Value>> {
        Vec::new()
    }

    fn call(&self, _request: &ModelRequest) -> Box<dyn ModelCall> {
        panic!("Fake::call is not used")
    }
}

#[test]
fn tool_search_results_round_trip_with_loaded_names_including_an_empty_list() {
    for loaded in [vec!["a".into(), "b".into()], vec![]] {
        let input = Input::ToolSearchResult {
            action_id: ActionId("a_1".into()),
            loaded: loaded.clone(),
        };
        let value = serde_json::to_value(&input).unwrap();
        assert_eq!(
            value,
            json!({
                "type": "tool_search_result", "action_id": "a_1", "loaded": loaded
            })
        );
        assert_eq!(serde_json::from_value::<Input>(value).unwrap(), input);
    }
}

#[test]
fn tool_search_has_a_stable_name_and_providers_do_not_defer_by_default() {
    assert_eq!(TOOL_SEARCH, "tool_search");
    assert!(!Fake.defers());
}

#[test]
fn tool_search_text_files_pin_every_byte() {
    assert_eq!(
        include_bytes!("../prompt/no-match.md").as_slice(),
        b"No deferred tool matched the query.\n"
    );
    assert_eq!(
        include_bytes!("../prompt/loaded.md").as_slice(),
        b"Loaded: {names}.\n"
    );
}

#[test]
fn tool_search_texts_strip_the_newline_and_join_loaded_names() {
    assert_eq!(NO_MATCH, "No deferred tool matched the query.");
    assert_eq!(loaded_text(&["a".into(), "b".into()]), "Loaded: a, b.");
    assert_eq!(loaded_text(&["a".into()]), "Loaded: a.");
}

#[test]
fn a_user_s_images_are_absent_when_empty_and_read_back_when_full() {
    let plain = Input::User {
        text: "hi".into(),
        images: Vec::new(),
    };
    let value = serde_json::to_value(&plain).unwrap();
    assert_eq!(value, json!({"type": "user", "text": "hi"}));
    assert_eq!(serde_json::from_value::<Input>(value).unwrap(), plain);
    let with = Input::User {
        text: "look".into(),
        images: vec![ImageRef {
            path: "artifacts/i_1.png".into(),
            mime_type: "image/png".into(),
            width: 3,
            height: 2,
        }],
    };
    let value = serde_json::to_value(&with).unwrap();
    assert_eq!(value["images"][0]["path"], "artifacts/i_1.png");
    assert_eq!(serde_json::from_value::<Input>(value).unwrap(), with);
}

#[test]
fn a_tool_result_s_images_are_absent_when_empty_and_read_back_when_full() {
    let plain = Input::ToolResult {
        action_id: ActionId("a_1".into()),
        text: "ok".into(),
        is_error: false,
        images: Vec::new(),
        pdfs: Vec::new(),
    };
    let value = serde_json::to_value(&plain).unwrap();
    assert!(value.get("images").is_none(), "{value}");
    assert!(value.get("pdfs").is_none(), "{value}");
    assert_eq!(serde_json::from_value::<Input>(value).unwrap(), plain);
    let with = Input::ToolResult {
        action_id: ActionId("a_1".into()),
        text: "ok".into(),
        is_error: true,
        images: vec![ImageRef {
            path: "artifacts/i_1.png".into(),
            mime_type: "image/png".into(),
            width: 3,
            height: 2,
        }],
        pdfs: Vec::new(),
    };
    let value = serde_json::to_value(&with).unwrap();
    assert_eq!(value["images"][0]["path"], "artifacts/i_1.png");
    assert_eq!(serde_json::from_value::<Input>(value).unwrap(), with);
}

#[test]
fn a_pdf_ref_round_trips_in_a_tool_result() {
    let with = Input::ToolResult {
        action_id: ActionId("a_1".into()),
        text: "PDF: 2 pages.\n".into(),
        is_error: false,
        images: Vec::new(),
        pdfs: vec![PdfRef {
            path: "artifacts/p_3f2a9c0d1e4b5a67.pdf".into(),
            page_count: 2,
            pages: Some(vec![ImageRef {
                path: "artifacts/i_0a1b2c3d4e5f6071.png".into(),
                mime_type: "image/png".into(),
                width: 1545,
                height: 2000,
            }]),
        }],
    };
    let value = serde_json::to_value(&with).unwrap();
    assert_eq!(value["pdfs"][0]["path"], "artifacts/p_3f2a9c0d1e4b5a67.pdf");
    assert_eq!(serde_json::from_value::<Input>(value).unwrap(), with);
}

#[test]
fn a_request_s_media_is_never_serialized_and_an_old_session_dir_key_is_ignored() {
    let mut request = ModelRequest {
        system_prompt: "s".into(),
        tools: Vec::new(),
        thinking: None,
        tool_choice: "auto".into(),
        cache_lifetime: CacheLifetime::FiveMinutes,
        cache_key: "k".into(),
        conversation: Arc::from([]),
        sent_tools: None,
        previous_end: None,
        max_output_tokens: None,
        media: Default::default(),
    };
    request.media = Arc::new(Media::from([(
        "artifacts/i.png".to_owned(),
        Arc::from("YWJjZA=="),
    )]));

    let mut value = serde_json::to_value(&request).unwrap();
    assert!(value.get("media").is_none(), "{value}");
    assert!(value.get("session_dir").is_none(), "{value}");

    value["session_dir"] = json!("/old/session");
    let read: ModelRequest = serde_json::from_value(value).unwrap();
    assert!(read.media.is_empty());
}

#[test]
fn a_request_s_conversation_wires_as_a_plain_array_and_reads_back() {
    let request = ModelRequest {
        system_prompt: "s".into(),
        tools: Vec::new(),
        thinking: None,
        tool_choice: "auto".into(),
        cache_lifetime: CacheLifetime::FiveMinutes,
        cache_key: "k".into(),
        conversation: Arc::from([Input::User {
            text: "hi".into(),
            images: Vec::new(),
        }]),
        sent_tools: None,
        previous_end: None,
        max_output_tokens: None,
        media: Default::default(),
    };
    let value = serde_json::to_value(&request).unwrap();
    assert_eq!(
        value["conversation"],
        json!([{"type": "user", "text": "hi"}])
    );
    assert_eq!(
        serde_json::from_value::<ModelRequest>(value).unwrap(),
        request
    );
}

#[test]
fn a_tool_definition_without_hosted_has_no_hosted_key_and_reads_back() {
    let plain = ToolDefinition {
        name: "read".into(),
        description: "d".into(),
        input_schema: json!({"type": "object"}),
        deferred: false,
        hosted: None,
    };
    let value = serde_json::to_value(&plain).unwrap();
    assert!(value.get("hosted").is_none(), "{value}");
    assert_eq!(
        serde_json::from_value::<ToolDefinition>(value).unwrap(),
        plain
    );
    let hosted = ToolDefinition {
        hosted: Some("web_search_20250305".into()),
        ..plain
    };
    let value = serde_json::to_value(&hosted).unwrap();
    assert_eq!(value["hosted"], "web_search_20250305");
    assert_eq!(
        serde_json::from_value::<ToolDefinition>(value).unwrap(),
        hosted
    );
}

fn call_usage() -> CallUsage {
    CallUsage {
        generation_id: Some(GenerationId("gen_9".into())),
        tokens: Tokens {
            input: 7,
            cache_read: 1,
            cache_write: BTreeMap::from([("5m".to_owned(), 2)]),
            output: 3,
        },
        web_searches: Some(2),
        input_size: InputSize {
            bytes: 900,
            media: true,
        },
    }
}

#[test]
fn a_reply_s_usage_carries_its_generation_tokens_searches_and_input_size() {
    let usage = call_usage();
    let mut acted = reply(Vec::new());
    acted.generation_id = usage.generation_id.clone();
    acted.tokens = usage.tokens.clone();
    acted.web_searches = usage.web_searches;
    acted.input_size = usage.input_size;
    assert_eq!(acted.usage(), usage);
}

#[test]
fn a_call_error_s_usage_is_what_each_variant_carries() {
    let failure = Failure {
        code: crate::ErrorCode::RateLimited,
        message: "slow".into(),
        retry_after_ms: None,
        provider: None,
    };
    let unnamed = CallUsage::unnamed(InputSize {
        bytes: 40,
        media: false,
    });
    for usage in [call_usage(), unnamed] {
        let failed = CallError::Failed {
            failure: failure.clone(),
            should_retry: None,
            usage: Box::new(usage.clone()),
        };
        assert_eq!(failed.usage(), &usage);
        let cancelled = CallError::Cancelled {
            usage: Box::new(usage.clone()),
        };
        assert_eq!(cancelled.usage(), &usage);
    }
}

#[test]
fn an_unnamed_usage_has_no_generation_no_counts_and_the_given_input() {
    let size = InputSize {
        bytes: 1234,
        media: true,
    };
    assert_eq!(
        CallUsage::unnamed(size),
        CallUsage {
            generation_id: None,
            tokens: Tokens {
                input: 0,
                cache_read: 0,
                cache_write: BTreeMap::new(),
                output: 0,
            },
            web_searches: None,
            input_size: size,
        }
    );
}

#[test]
fn a_reply_the_provider_never_named_has_an_unnamed_usage() {
    let mut unnamed = reply(Vec::new());
    unnamed.generation_id = None;
    assert_eq!(unnamed.usage().generation_id, None);
}

#[test]
fn default_warms_is_true() {
    let request = ModelRequest {
        system_prompt: String::new(),
        tools: Vec::new(),
        thinking: None,
        tool_choice: "auto".into(),
        cache_lifetime: CacheLifetime::FiveMinutes,
        cache_key: String::new(),
        conversation: Arc::from([]),
        sent_tools: None,
        previous_end: None,
        max_output_tokens: None,
        media: Default::default(),
    };
    assert!(Fake.warms(&request));
}

#[test]
fn a_provider_without_an_override_has_no_cost_lookup() {
    assert!(Fake.cost_lookup().is_none());
}

fn image_at(path: &str) -> ImageRef {
    ImageRef {
        path: path.into(),
        mime_type: "image/png".into(),
        width: 1,
        height: 1,
    }
}

/// The paths as a set: no doc promises the order of an input's media paths.
fn path_set(input: &Input) -> BTreeSet<&str> {
    input.media_paths().into_iter().collect()
}

#[test]
fn media_paths_of_a_user_message_are_its_images() {
    let input = Input::User {
        text: "t".into(),
        images: vec![image_at("artifacts/a.png"), image_at("artifacts/b.png")],
    };
    assert_eq!(
        path_set(&input),
        BTreeSet::from(["artifacts/a.png", "artifacts/b.png"])
    );
}

#[test]
fn media_paths_of_a_tool_result_are_its_images_each_pdf_and_its_pages() {
    let input = Input::ToolResult {
        action_id: ActionId("a".into()),
        text: "t".into(),
        is_error: false,
        images: vec![image_at("artifacts/i.png")],
        pdfs: vec![
            PdfRef {
                path: "artifacts/p.pdf".into(),
                page_count: 2,
                pages: Some(vec![
                    image_at("artifacts/p1.png"),
                    image_at("artifacts/p2.png"),
                ]),
            },
            PdfRef {
                path: "artifacts/q.pdf".into(),
                page_count: 1,
                pages: None,
            },
        ],
    };
    assert_eq!(
        path_set(&input),
        BTreeSet::from([
            "artifacts/i.png",
            "artifacts/p.pdf",
            "artifacts/p1.png",
            "artifacts/p2.png",
            "artifacts/q.pdf",
        ])
    );
}

#[test]
fn media_paths_of_an_input_that_cannot_carry_media_are_empty() {
    let inputs = [
        Input::Assistant {
            model: "m".into(),
            text: "t".into(),
            provider_item: None,
        },
        Input::Reasoning {
            model: "m".into(),
            text: "t".into(),
            provider_item: None,
        },
        Input::ToolCall {
            action_id: ActionId("a".into()),
            call: ToolCallRequested {
                name: "read".into(),
                arguments: json!({"path": "artifacts/i.png"}),
                provider_id: None,
                repair: None,
                ran_by: None,
                provider_item: None,
            },
            model: "m".into(),
        },
        Input::ToolSearchResult {
            action_id: ActionId("a".into()),
            loaded: vec!["x".into()],
        },
    ];
    for input in &inputs {
        assert!(input.media_paths().is_empty(), "{input:?}");
    }
}

#[test]
fn split_recommended_keeps_each_sides_order() {
    // Row order and count: `docs/model-routing.md`, "Recommended models".
    let ids = vec!["a", "b", "c", "d", "e"];
    let (recommended, other) = split_recommended(ids, |id| *id == "d" || *id == "b").unwrap();
    assert_eq!(recommended, vec!["b", "d"]);
    assert_eq!(other, vec!["a", "c", "e"]);
}

#[test]
fn split_recommended_is_none_unless_both_sides_have_a_row() {
    // Row order and count: `docs/model-routing.md`, "Recommended models".
    // Nothing recommended: one flat list.
    assert_eq!(split_recommended(vec!["a", "b"], |_| false), None);
    // Everything recommended: nothing sits behind "Other…".
    assert_eq!(split_recommended(vec!["a", "b"], |_| true), None);
    // One of each, the smallest split.
    assert_eq!(
        split_recommended(vec!["a", "b"], |id| *id == "b"),
        Some((vec!["b"], vec!["a"]))
    );
    // No models at all.
    assert_eq!(split_recommended(Vec::<&str>::new(), |_| true), None);
}

#[test]
fn the_other_row_reads_as_documented() {
    // Row order and count: `docs/model-routing.md`, "Recommended models".
    assert_eq!(OTHER_ROW, "Other… (type to filter)");
}

#[test]
fn tool_choice_support_defaults_to_ignored_at_every_thinking_level() {
    for level in [None, Some(ThinkingLevel::Off), Some(ThinkingLevel::Max)] {
        assert_eq!(Fake.tool_choice_support(level), ToolChoiceSupport::Ignored);
    }
}

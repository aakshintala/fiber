use super::*;
use crate::rules::RustFile;
use crate::select::tests::{members, members_with_unrun_test};
use crate::test_index::{TestBinary, TestIndex};

fn file(krate: &str, path: &str, source: &str) -> RustFile {
    RustFile {
        krate: krate.to_owned(),
        path: path.to_owned(),
        rel: path
            .strip_prefix(&format!("crates/{krate}/"))
            .unwrap_or(path)
            .to_owned(),
        source: source.to_owned(),
    }
}

/// Build a compiler-list stand-in for the line-span tests. Its names come
/// from the source functions, not from the file's path layout.
fn fixture_index(members: &Members, sources: &[RustFile]) -> TestIndex {
    let mut entries = Vec::new();
    for source in sources {
        let Some(package) = owner(&source.path, members) else {
            continue;
        };
        let Some(member) = members.get(package) else {
            continue;
        };
        let rel = source.path.get(member.dir.len() + 1..).unwrap_or_default();
        if member.unrun_tests.contains(&source.path) {
            continue;
        }
        let functions = test_fns(&source.source).unwrap_or_default();
        if functions.is_empty() && !rel.starts_with("tests/") {
            continue;
        }
        let tests = functions
            .into_iter()
            .map(|function| TestRef {
                package: package.to_owned(),
                binary: None,
                name: function.name,
                unit: true,
                shared_by: Vec::new(),
            })
            .collect();
        entries.push((source.path.clone(), TestBinary { tests }));
    }
    TestIndex::from_fixtures(entries)
}

/// The tests the diff selects, failing with the error instead of passing.
fn selected(diff: &str, sources: &[RustFile]) -> Vec<TestRef> {
    let members = members();
    let index = fixture_index(&members, sources);
    let result = super::changed_tests(diff, &members, sources, &index);
    assert!(result.is_ok(), "{result:?}");
    result.unwrap_or_default()
}

fn changed_tests(
    diff: &str,
    members: &Members,
    sources: &[RustFile],
) -> Result<Vec<TestRef>, String> {
    let index = fixture_index(members, sources);
    super::changed_tests(diff, members, sources, &index)
}

fn tests_in_files(
    files: &[String],
    members: &Members,
    sources: &[RustFile],
) -> Result<Vec<TestRef>, String> {
    let index = fixture_index(members, sources);
    super::tests_in_files(files, members, sources, &index)
}

fn refer(package: &str, binary: Option<&str>, unit: bool, name: &str) -> TestRef {
    TestRef {
        package: package.to_owned(),
        binary: binary.map(str::to_owned),
        name: name.to_owned(),
        unit,
        shared_by: Vec::new(),
    }
}

fn diff_file(path: &str, hunks: &str) -> String {
    format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n{hunks}")
}

/// A source whose second test spans lines 10 to 20: its `///` line is 10,
/// its `#[test]` line 11, its body closes on line 20.
const SPAN: &str = "//! module doc
#![allow(dead_code)]

// a plain comment
#[test]
fn first() {}

// a plain comment above the stack
// another plain comment
/// doc for second
#[test]
fn second() {
    let x = 1;
    let x = 2;
    let x = 3;
    let x = 4;
    let x = 5;
    let x = 6;
    let x = 7;
}

fn helper() {}
";

fn span_sources() -> Vec<RustFile> {
    vec![file("log", "crates/log/src/span_tests.rs", SPAN)]
}

fn span_diff(hunk: &str) -> String {
    diff_file("crates/log/src/span_tests.rs", hunk)
}

#[test]
fn a_hunk_on_the_line_before_the_span_selects_nothing() {
    let diff = span_diff("@@ -9,1 +9,1 @@\n-// old\n+// new\n");
    assert_eq!(selected(&diff, &span_sources()), vec![]);
}

#[test]
fn a_hunk_on_the_first_attribute_line_selects() {
    let diff = span_diff("@@ -10,1 +10,1 @@\n-/// old\n+/// new\n");
    assert_eq!(
        selected(&diff, &span_sources()),
        vec![refer("log", None, true, "second")]
    );
}

#[test]
fn a_hunk_on_the_closing_brace_line_selects() {
    let diff = span_diff("@@ -20,1 +20,1 @@\n-}\n+}\n");
    assert_eq!(
        selected(&diff, &span_sources()),
        vec![refer("log", None, true, "second")]
    );
}

#[test]
fn a_hunk_on_the_line_after_the_span_selects_nothing() {
    let diff = span_diff("@@ -21,1 +21,1 @@\n-\n+// new\n");
    assert_eq!(selected(&diff, &span_sources()), vec![]);
}

#[test]
fn a_hunk_ending_at_the_span_start_selects() {
    let diff = span_diff("@@ -5,6 +5,6 @@\n-a\n+b\n-a\n+b\n-a\n+b\n-a\n+b\n-a\n+b\n-a\n+b\n");
    // Selection order is not a documented contract, so compare as a set.
    let got = selected(&diff, &span_sources());
    assert_eq!(got.len(), 2);
    assert!(got.contains(&refer("log", None, true, "first")));
    assert!(got.contains(&refer("log", None, true, "second")));
}

#[test]
fn a_hunk_starting_at_the_span_end_selects() {
    let diff = span_diff("@@ -20,1 +20,6 @@\n-}\n+}\n+a\n+b\n+c\n+d\n+e\n");
    assert_eq!(
        selected(&diff, &span_sources()),
        vec![refer("log", None, true, "second")]
    );
}

#[test]
fn a_hunk_header_may_carry_a_section_heading() {
    let diff = span_diff("@@ -10,1 +10,1 @@ fn second\n-/// old\n+/// new\n");
    assert_eq!(
        selected(&diff, &span_sources()),
        vec![refer("log", None, true, "second")]
    );
}

#[test]
fn a_zero_count_gap_before_the_span_start_selects() {
    let diff = span_diff("@@ -9,1 +9,0 @@\n-gone\n");
    assert_eq!(
        selected(&diff, &span_sources()),
        vec![refer("log", None, true, "second")]
    );
}

#[test]
fn a_zero_count_gap_outside_the_span_selects_nothing() {
    let diff = span_diff("@@ -8,1 +8,0 @@\n-gone\n");
    assert_eq!(selected(&diff, &span_sources()), vec![]);
}

#[test]
fn a_zero_count_gap_inside_the_span_selects() {
    let diff = span_diff("@@ -10,1 +10,0 @@\n-gone\n");
    assert_eq!(
        selected(&diff, &span_sources()),
        vec![refer("log", None, true, "second")]
    );
    let diff = span_diff("@@ -19,1 +19,0 @@\n-gone\n");
    assert_eq!(
        selected(&diff, &span_sources()),
        vec![refer("log", None, true, "second")]
    );
}

#[test]
fn a_zero_count_gap_after_the_closing_brace_selects_nothing() {
    let diff = span_diff("@@ -20,1 +20,0 @@\n-gone\n");
    assert_eq!(selected(&diff, &span_sources()), vec![]);
}

#[test]
fn a_hunk_on_a_doc_comment_above_the_test_selects() {
    // The `///` line tokenises as a `#[doc]` attribute, so it joins the
    // attribute stack and the span starts there.
    let diff = span_diff("@@ -10,1 +10,1 @@\n-/// old\n+/// new\n");
    assert_eq!(
        selected(&diff, &span_sources()),
        vec![refer("log", None, true, "second")]
    );
}

#[test]
fn a_hunk_on_a_plain_comment_above_the_stack_selects_nothing() {
    // A `//` comment leaves no token, so it is outside every span.
    for line in [1, 4, 8, 9] {
        let diff = span_diff(&format!("@@ -{line},1 +{line},1 @@\n-old\n+new\n"));
        assert_eq!(selected(&diff, &span_sources()), vec![], "line {line}");
    }
}

#[test]
fn a_hunk_on_inner_attributes_selects_nothing() {
    // `#![..]` and `//!` never join a function's attribute stack.
    for line in [1, 2] {
        let diff = span_diff(&format!("@@ -{line},1 +{line},1 @@\n-old\n+new\n"));
        assert_eq!(selected(&diff, &span_sources()), vec![], "line {line}");
    }
}

#[test]
fn a_test_after_inner_attributes_is_selected_only_by_its_own_span() {
    let diff = span_diff("@@ -5,1 +5,1 @@\n-#[test]\n+#[test]\n");
    assert_eq!(
        selected(&diff, &span_sources()),
        vec![refer("log", None, true, "first")]
    );
}

#[test]
fn a_deleted_function_above_a_test_selects_that_test() {
    // The source is the working tree's new state: the deleted function is
    // gone, so the kept test's span starts at line 1.
    let source = "#[test]
fn kept() {}
";
    let sources = vec![file("log", "crates/log/src/kept_tests.rs", source)];
    let diff = diff_file(
        "crates/log/src/kept_tests.rs",
        "@@ -1,3 +1,0 @@\n-#[test]\n-fn old() {}\n-\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "kept")]
    );
}

#[test]
fn a_hunk_with_an_omitted_new_count_holds_one_line() {
    let source = "#[test] fn same() {}\n#[test] fn next() {}\n";
    let sources = vec![file("log", "crates/log/src/omitted_tests.rs", source)];
    // `+1` without a count is one line: it touches `same` on line 1 only.
    // A zero count would be the gap before line 2 and select `next`.
    let diff = diff_file(
        "crates/log/src/omitted_tests.rs",
        "@@ -1 +1 @@\n-old\n+new\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "same")]
    );
}

#[test]
fn a_hunk_end_is_start_plus_count_minus_one() {
    let source = "x\nx\nx\nx\nx\n#[test] fn sixth() {}\n";
    let sources = vec![file("log", "crates/log/src/end_tests.rs", source)];
    let wide = diff_file(
        "crates/log/src/end_tests.rs",
        "@@ -3,4 +3,4 @@\n-a\n+b\n-a\n+b\n-a\n+b\n-a\n+b\n",
    );
    assert_eq!(
        selected(&wide, &sources),
        vec![refer("log", None, true, "sixth")]
    );
    let narrow = diff_file(
        "crates/log/src/end_tests.rs",
        "@@ -3,3 +3,3 @@\n-a\n+b\n-a\n+b\n-a\n+b\n",
    );
    assert_eq!(selected(&narrow, &sources), vec![]);
}

#[test]
fn a_hunk_body_is_consumed_by_its_counts() {
    // The added line's text is `++ "b/x"`, shown as `+++ "b/x"`: it is
    // body, not a quoted-path header, so there is no error.
    let source = "#[test] fn quoted() {}\n";
    let sources = vec![file("log", "crates/log/src/quoted_tests.rs", source)];
    let diff = diff_file(
        "crates/log/src/quoted_tests.rs",
        "@@ -1,0 +1 @@\n+++ \"b/x\"\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "quoted")]
    );
}

#[test]
fn a_missing_trailing_newline_is_not_a_hunk_line() {
    let source = "#[test]\nfn bare() {}\n";
    let sources = vec![file("log", "crates/log/src/newline_tests.rs", source)];
    let diff = diff_file(
        "crates/log/src/newline_tests.rs",
        "@@ -2,1 +2,1 @@\n-fn bare() {}\n+fn bare() {}\n\\ No newline at end of file\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "bare")]
    );
}

#[test]
fn two_files_in_one_diff_each_select() {
    let one = file(
        "log",
        "crates/log/src/one_tests.rs",
        "#[test]\nfn one() {}\n",
    );
    let two = file(
        "log",
        "crates/log/src/two_tests.rs",
        "#[test]\nfn two() {}\n",
    );
    let diff = format!(
        "{}\n{}",
        diff_file(
            "crates/log/src/one_tests.rs",
            "@@ -2,1 +2,1 @@\n-fn one() {}\n+fn one() {}\n"
        ),
        diff_file(
            "crates/log/src/two_tests.rs",
            "@@ -2,1 +2,1 @@\n-fn two() {}\n+fn two() {}\n"
        ),
    );
    // Selection order is not a documented contract, so compare as a set.
    let got = selected(&diff, &[one, two]);
    assert_eq!(got.len(), 2);
    assert!(got.contains(&refer("log", None, true, "one")));
    assert!(got.contains(&refer("log", None, true, "two")));
}

#[test]
fn a_deleted_file_selects_nothing() {
    let sources = vec![file(
        "log",
        "crates/log/src/gone_tests.rs",
        "#[test]\nfn gone() {}\n",
    )];
    let diff = "diff --git a/crates/log/src/gone_tests.rs b/crates/log/src/gone_tests.rs\n--- a/crates/log/src/gone_tests.rs\n+++ /dev/null\n@@ -1,2 +1,0 @@\n-#[test]\n-fn gone() {}\n";
    assert_eq!(selected(diff, &sources), vec![]);
}

#[test]
fn a_non_rust_path_selects_nothing() {
    let diff = "diff --git a/docs/notes.md b/docs/notes.md\n--- a/docs/notes.md\n+++ b/docs/notes.md\n@@ -1,1 +1,1 @@\n-old\n+new\n";
    assert_eq!(selected(diff, &span_sources()), vec![]);
}

/// Every attribute form beside a real `#[test]`, with the lines each
/// function covers.
const DETECT: &str = "#[test]
fn plain() {}

#[cfg(test)]
fn cfg_only() {}

#[ignore]
fn ignored_alone() {}

#[should_panic]
fn panics() {}

fn bare() {}

#[test_case(1)]
fn cases() {}

#[tokio::test]
async fn async_plain() {}

#[tokio::test(flavor = \"multi_thread\")]
async fn async_mt() {}

#[cfg(test)]
#[test]
#[ignore]
fn stacked() {}

pub fn pubbed() {}

#[test]
pub async fn generic() -> Result<Vec<u8>, String>
where
    String: From<u8>,
{
    Ok(vec![])
}

#[test]
fn r#type() {}

mod nested {
    #[test]
    fn inner() {}
    mod deep {
        #[test]
        fn deeper() {}
    }
}
";

fn detect_sources() -> Vec<RustFile> {
    vec![file("log", "crates/log/src/detect_tests.rs", DETECT)]
}

fn detect_diff(line: u32) -> String {
    diff_file(
        "crates/log/src/detect_tests.rs",
        &format!("@@ -{line},1 +{line},1 @@\n-old\n+new\n"),
    )
}

#[test]
fn only_test_attributes_select() {
    let mut diff = String::new();
    for line in [1, 4, 7, 10, 13, 15, 18, 21, 24, 29, 32, 39, 43, 46] {
        diff.push_str(&detect_diff(line));
    }
    // The filter joins one term per test, and `docs/ci.md` promises which
    // tests run but not the order of the terms, so the names compare as a
    // set.
    let mut names: Vec<String> = selected(&diff, &detect_sources())
        .iter()
        .map(|t| t.name.clone())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "async_mt",
            "async_plain",
            "generic",
            "nested::deep::deeper",
            "nested::inner",
            "plain",
            "stacked",
            "type",
        ]
    );
}

#[test]
fn a_test_attribute_stack_starts_at_its_first_attribute() {
    // Line 24 is the `#[cfg(test)]` above `#[test]`: the span starts there.
    let diff = detect_diff(24);
    assert_eq!(
        selected(&diff, &detect_sources()),
        vec![refer("log", None, true, "stacked")]
    );
    let before = detect_diff(23);
    assert_eq!(selected(&before, &detect_sources()), vec![]);
}

#[test]
fn of_two_tests_only_the_touched_one_selects() {
    let source = "#[test]
fn touched() {}

#[test]
fn untouched() {}
";
    let sources = vec![file("log", "crates/log/src/two_tests.rs", source)];
    let diff = diff_file(
        "crates/log/src/two_tests.rs",
        "@@ -1,2 +1,2 @@\n-#[test]\n+#[test]\n-fn touched() {}\n+fn touched() {}\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "touched")]
    );
}

#[test]
fn a_quoted_diff_path_is_an_error_naming_the_path() {
    for (diff, path) in [
        (
            "diff --git \"a/weird name.rs\" \"b/weird name.rs\"\n--- \"a/weird name.rs\"\n+++ \"b/weird name.rs\"\n@@ -1,1 +1,1 @@\n-old\n+new\n",
            "\"a/weird name.rs\"",
        ),
        (
            "diff --git a/plain.rs b/plain.rs\n--- a/plain.rs\n+++ \"b/plain.rs\"\n@@ -1,1 +1,1 @@\n-old\n+new\n",
            "\"b/plain.rs\"",
        ),
    ] {
        match changed_tests(diff, &members(), &span_sources()) {
            Err(error) => assert!(error.contains(path), "{diff}: {error}"),
            Ok(tests) => panic!("{diff}: expected an error naming the path, got {tests:?}"),
        }
    }
}

#[test]
fn a_malformed_hunk_header_is_an_error_naming_the_path() {
    for header in ["@@ nonsense @@\n", "@@ -a +b @@\n", "@@ -1,2 @@\n"] {
        let diff = diff_file("crates/log/src/span_tests.rs", header);
        match changed_tests(&diff, &members(), &span_sources()) {
            Err(error) => assert!(
                error.contains("crates/log/src/span_tests.rs"),
                "{header}: {error}"
            ),
            Ok(tests) => {
                panic!("{header}: expected an error naming the path, got {tests:?}")
            }
        }
    }
}

#[test]
fn an_unparsable_test_file_is_an_error_naming_the_path() {
    let sources = vec![file(
        "log",
        "crates/log/src/broken_tests.rs",
        "fn broken( {\n",
    )];
    let path = "crates/log/src/broken_tests.rs";
    let diff = diff_file(path, "@@ -1,1 +1,1 @@\n-fn broken( {\n+fn broken( {\n");
    let index = TestIndex::from_fixtures(vec![(path.to_owned(), TestBinary { tests: Vec::new() })]);
    match super::changed_tests(&diff, &members(), &sources, &index) {
        Err(error) => assert!(error.contains("crates/log/src/broken_tests.rs"), "{error}"),
        Ok(tests) => panic!("expected an error naming the path, got {tests:?}"),
    }
}

#[test]
fn a_single_colon_in_a_test_path_selects_nothing() {
    // `#[test : foo]` has only the first colon, so the path walk stops
    // after `test` and the trailing tokens reject it: `&&` needs both
    // colons, while `||` would walk past `test` and accept the empty rest.
    let sources = vec![file(
        "log",
        "crates/log/src/attr_tests.rs",
        "#[test : foo]\nfn odd() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/attr_tests.rs",
        "@@ -2,1 +2,1 @@\n-fn odd() {}\n+fn odd() {}\n",
    );
    assert_eq!(selected(&diff, &sources), vec![]);
}

#[test]
fn a_two_level_test_path_selects() {
    // `a::b::test` walks two `::` pairs before its answer: the walk must
    // finish and accept the path. Stepping an index past each pair stalls
    // here instead (`0 * 3` stays 0 under its `*=` mutant), hanging the
    // run rather than answering.
    let sources = vec![file(
        "log",
        "crates/log/src/nested_attr_tests.rs",
        "#[a::b::test]\nfn deep() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/nested_attr_tests.rs",
        "@@ -2,1 +2,1 @@\n-fn deep() {}\n+fn deep() {}\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "deep")]
    );
}

#[test]
fn a_stray_semicolon_does_not_eat_the_next_attribute() {
    // The `;` is not `#`, so it leaves the following `#[test]` for the
    // attribute arm; matching any punctuation there would swallow the `#`
    // and the test would go unselected.
    let sources = vec![file(
        "log",
        "crates/log/src/semi_tests.rs",
        "fn helper() {};\n#[test]\nfn real() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/semi_tests.rs",
        "@@ -3,1 +3,1 @@\n-fn real() {}\n+fn real() {}\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "real")]
    );
}

#[test]
fn a_hash_with_a_paren_group_is_not_an_attribute() {
    // Only `#[` joins a stack: `#(test)` is not an attribute even though
    // its group holds a test path, so treating any delimiter as `[` would
    // wrongly select `paren`.
    let sources = vec![file(
        "log",
        "crates/log/src/paren_tests.rs",
        "#(test)\nfn paren() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/paren_tests.rs",
        "@@ -2,1 +2,1 @@\n-fn paren() {}\n+fn paren() {}\n",
    );
    assert_eq!(selected(&diff, &sources), vec![]);
}

#[test]
fn an_inner_attribute_keeps_a_pending_test_stack() {
    // `#![..]` after `#[test]` skips its group without clearing the
    // stack; falling through to the clearing arm (as `!=` on the `!`
    // check, or `false` for its guard, would) drops `kept`.
    let sources = vec![file(
        "log",
        "crates/log/src/inner_tests.rs",
        "#[test]\n#![allow(dead_code)]\nfn kept() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/inner_tests.rs",
        "@@ -3,1 +3,1 @@\n-fn kept() {}\n+fn kept() {}\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "kept")]
    );
}

#[test]
fn a_hash_before_other_punctuation_clears_the_stack() {
    // After `#[test]`, `#;` is neither an attribute nor an inner
    // attribute, so the stack clears. Keeping it on any punctuation
    // (as `true` for the `!` guard, or `!=` on the `!` check, would)
    // wrongly selects `cleared`.
    let sources = vec![file(
        "log",
        "crates/log/src/cleared_tests.rs",
        "#[test]\n#;\nfn cleared() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/cleared_tests.rs",
        "@@ -3,1 +3,1 @@\n-fn cleared() {}\n+fn cleared() {}\n",
    );
    assert_eq!(selected(&diff, &sources), vec![]);
}

#[test]
fn a_function_declaration_stops_at_its_semicolon() {
    // `fn declared();` has no body: the scan stops at `;` instead of
    // running on into `real`, so the hunk touches only `real`. Skipping
    // the `;` (as `false` for its guard would) merges both into one span.
    let sources = vec![file(
        "log",
        "crates/log/src/decl_tests.rs",
        "fn declared();\n#[test]\nfn real() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/decl_tests.rs",
        "@@ -3,1 +3,1 @@\n-fn real() {}\n+fn real() {}\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "real")]
    );
}

#[test]
fn an_unsafe_qualifier_keeps_the_stack() {
    // `unsafe` between the attribute and the `fn` is a qualifier like
    // `pub`: only it flips the `||` arm that drops it (and the `||`-to-`&&`
    // arm, which drops every qualifier).
    let sources = vec![file(
        "log",
        "crates/log/src/unsafe_tests.rs",
        "#[test]\nunsafe fn guarded() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/unsafe_tests.rs",
        "@@ -2,1 +2,1 @@\n-unsafe fn guarded() {}\n+unsafe fn guarded() {}\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "guarded")]
    );
}

#[test]
fn an_extern_string_keeps_the_stack() {
    // `extern "C"` is a qualifier plus a literal: the qualifier arm keeps
    // the stack across `extern`, and the group-or-literal arm keeps it
    // across `"C"`. Dropping either (the `extern` or `const` arm, the
    // `||`-to-`&&` arm, or the group arm) loses `linked`.
    let sources = vec![file(
        "log",
        "crates/log/src/linked_tests.rs",
        "#[test]\nextern \"C\"\nfn linked() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/linked_tests.rs",
        "@@ -3,1 +3,1 @@\n-fn linked() {}\n+fn linked() {}\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "linked")]
    );
}

#[test]
fn a_const_qualifier_keeps_the_stack() {
    // Only `const` flips the `||` arm that drops it (and the `||`-to-`&&`
    // arm, which drops every qualifier).
    let sources = vec![file(
        "log",
        "crates/log/src/const_tests.rs",
        "#[test]\nconst fn evaluated() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/const_tests.rs",
        "@@ -2,1 +2,1 @@\n-const fn evaluated() {}\n+const fn evaluated() {}\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "evaluated")]
    );
}

#[test]
fn a_pub_restriction_keeps_the_stack() {
    // `pub(crate)` is a qualifier plus a group: the qualifier arm keeps
    // the stack across `pub`, and the group-or-literal arm keeps it
    // across `(crate)`. Clearing the stack on a group would lose `scoped`.
    let sources = vec![file(
        "log",
        "crates/log/src/scoped_tests.rs",
        "#[test]\npub(crate)\nfn scoped() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/scoped_tests.rs",
        "@@ -3,1 +3,1 @@\n-fn scoped() {}\n+fn scoped() {}\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "scoped")]
    );
}

#[test]
fn a_non_qualifier_word_clears_the_stack() {
    // Only `pub`, `unsafe`, `async`, `extern` and `const` keep a pending
    // `#[test]` stack across to the `fn`: any other word clears it, so the
    // following `fn` is not a test and neither hunk selects anything.
    // Replacing the guard with `true` keeps the stack across `bogus` too,
    // making `cleared` a test spanning lines 1 to 3, so both hunks would
    // wrongly select it. (`bogus` is a bare word on purpose: a line like
    // `let x = 1;` reaches `=`/`;` punctuation, which clears the stack even
    // with the mutated guard, so it cannot tell the two apart.)
    for word in ["pub", "unsafe", "async", "extern", "const"] {
        let sources = vec![file(
            "log",
            "crates/log/src/qual_tests.rs",
            &format!("#[test]\n{word} fn kept() {{}}\n"),
        )];
        let diff = diff_file(
            "crates/log/src/qual_tests.rs",
            "@@ -2,1 +2,1 @@\n-fn kept() {}\n+fn kept() {}\n",
        );
        assert_eq!(
            selected(&diff, &sources),
            vec![refer("log", None, true, "kept")],
            "word {word}"
        );
    }
    let sources = vec![file(
        "log",
        "crates/log/src/qual_tests.rs",
        "#[test]\nbogus\nfn cleared() {}\n",
    )];
    for line in [2, 3] {
        let diff = diff_file(
            "crates/log/src/qual_tests.rs",
            &format!("@@ -{line},1 +{line},1 @@\n-old\n+new\n"),
        );
        assert_eq!(selected(&diff, &sources), vec![], "line {line}");
    }
}

#[test]
fn an_added_line_in_a_zero_new_count_hunk_is_an_error_naming_the_path() {
    // The hunk holds two old lines and no new ones, yet its body adds one:
    // the `+` line finds no remaining new line and errors. Without the
    // `remaining_old > 0` check the hunk closes early and the error is lost.
    let diff = diff_file(
        "crates/log/src/span_tests.rs",
        "@@ -1,2 +1,0 @@\n-foo\n+bar\n",
    );
    match changed_tests(&diff, &members(), &span_sources()) {
        Err(error) => assert!(error.contains("crates/log/src/span_tests.rs"), "{error}"),
        Ok(tests) => panic!("expected an error naming the path, got {tests:?}"),
    }
}

#[test]
fn a_context_line_counts_and_selects() {
    // A context line consumes one old and one new line and selects like
    // any held line: it starts with a space but is not empty (and the
    // blank context line is empty but starts with nothing), so exactly one
    // side of the `||` holds in each case. Requiring both would ignore
    // context lines and misalign every line after them.
    let spaced = diff_file(
        "crates/log/src/span_tests.rs",
        "@@ -10,2 +10,2 @@\n /// doc for second\n-#[test]\n+#[test]\n",
    );
    assert_eq!(
        selected(&spaced, &span_sources()),
        vec![refer("log", None, true, "second")]
    );
    let gappy = vec![file(
        "log",
        "crates/log/src/gappy_tests.rs",
        "#[test]\nfn gappy() {\n\n}\n",
    )];
    let blank = diff_file("crates/log/src/gappy_tests.rs", "@@ -3,1 +3,1 @@\n\n");
    assert_eq!(
        selected(&blank, &gappy),
        vec![refer("log", None, true, "gappy")]
    );
}

#[test]
fn a_context_line_on_the_spans_last_line_selects() {
    // The context line is `}` on line 20: selecting `next_new - 1` keeps
    // the span, while adding to or dividing the first term moves off it.
    let diff = diff_file("crates/log/src/span_tests.rs", "@@ -20,1 +20,1 @@\n }\n");
    assert_eq!(
        selected(&diff, &span_sources()),
        vec![refer("log", None, true, "second")]
    );
}

#[test]
fn a_context_line_before_the_span_selects_nothing() {
    // The context line is the plain comment on line 9, just above the
    // span: selecting `next_new - 1` misses, while adding to or dividing
    // the second term reaches into the span. Unlike the `-`/`+` version
    // above, this hunk runs through the context-line arithmetic.
    let diff = diff_file(
        "crates/log/src/span_tests.rs",
        "@@ -9,1 +9,1 @@\n // another plain comment\n",
    );
    assert_eq!(selected(&diff, &span_sources()), vec![]);
}

#[test]
fn a_colon_before_a_non_colon_in_a_test_path_selects_nothing() {
    // `#[test:,]` holds `:` then `,`, so only the first colon check
    // holds and the `&&` guard fails: the walk stops after `test`,
    // leaving two trailing tokens that reject the path. Replacing `&&`
    // with `||` (or the guard with `true`) walks past the pair and
    // accepts the empty rest, wrongly selecting `odd`.
    let sources = vec![file(
        "log",
        "crates/log/src/colon_tests.rs",
        "#[test:,]\nfn odd() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/colon_tests.rs",
        "@@ -2,1 +2,1 @@\n-fn odd() {}\n+fn odd() {}\n",
    );
    assert_eq!(selected(&diff, &sources), vec![]);
}

#[test]
fn a_non_colon_before_a_colon_in_a_test_path_selects_nothing() {
    // `#[test,:]` holds `,` then `:`, so only the second colon check
    // holds and the `&&` guard fails: the walk stops after `test`,
    // leaving two trailing tokens that reject the path. Replacing `&&`
    // with `||` (or the guard with `true`) walks past the pair and
    // accepts the empty rest, wrongly selecting `odd`.
    let sources = vec![file(
        "log",
        "crates/log/src/comma_tests.rs",
        "#[test,:]\nfn odd() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/comma_tests.rs",
        "@@ -2,1 +2,1 @@\n-fn odd() {}\n+fn odd() {}\n",
    );
    assert_eq!(selected(&diff, &sources), vec![]);
}

#[test]
fn a_double_non_colon_in_a_test_path_selects_nothing() {
    // `#[test!!]` holds no colon at all, so both colon checks fail and
    // the `&&` guard fails: the walk stops after `test`, leaving two
    // trailing tokens that reject the path. Replacing the guard with
    // `true` walks past the pair and accepts the empty rest, wrongly
    // selecting `odd`. (Replacing `&&` with `||` still fails here, so
    // this pins the guard itself with both comparisons false.)
    let sources = vec![file(
        "log",
        "crates/log/src/bang_tests.rs",
        "#[test!!]\nfn odd() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/bang_tests.rs",
        "@@ -2,1 +2,1 @@\n-fn odd() {}\n+fn odd() {}\n",
    );
    assert_eq!(selected(&diff, &sources), vec![]);
}

#[test]
fn a_cfg_prefixed_test_path_selects_nothing() {
    // `#[cfg::test]` walks one `::` pair to segments `[cfg, test]`
    // with an empty rest: the last segment is `test`, but the first is
    // `cfg`, so the `||` rejects it. Replacing `||` with `&&` (or the
    // `cfg` check's `==` with `!=`) drops the rejection and wrongly
    // selects `prefixed`.
    let sources = vec![file(
        "log",
        "crates/log/src/cfg_path_tests.rs",
        "#[cfg::test]\nfn prefixed() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/cfg_path_tests.rs",
        "@@ -2,1 +2,1 @@\n-fn prefixed() {}\n+fn prefixed() {}\n",
    );
    assert_eq!(selected(&diff, &sources), vec![]);
}

#[test]
fn a_test_prefixed_non_test_path_selects_nothing() {
    // `#[test::foo]` walks one `::` pair to segments `[test, foo]` with
    // an empty rest: the last segment is not `test`, so the `!=`
    // rejects it. Replacing `!=` with `==` accepts the empty rest
    // instead and wrongly selects `odd`.
    let sources = vec![file(
        "log",
        "crates/log/src/suffix_tests.rs",
        "#[test::foo]\nfn odd() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/suffix_tests.rs",
        "@@ -2,1 +2,1 @@\n-fn odd() {}\n+fn odd() {}\n",
    );
    assert_eq!(selected(&diff, &sources), vec![]);
}

#[test]
fn an_attribute_without_a_path_selects_nothing() {
    // `#[]` holds no tokens and `#[::test]` starts with a punctuator,
    // so neither yields a path segment and both hit the empty-path
    // early return. Returning `true` there (as that arm's mutant would)
    // wrongly selects both functions.
    let sources = vec![file(
        "log",
        "crates/log/src/empty_tests.rs",
        "#[]\nfn empty() {}\n\n#[::test]\nfn leading() {}\n",
    )];
    let mut diff = String::new();
    diff.push_str(&diff_file(
        "crates/log/src/empty_tests.rs",
        "@@ -2,1 +2,1 @@\n-fn empty() {}\n+fn empty() {}\n",
    ));
    diff.push_str(&diff_file(
        "crates/log/src/empty_tests.rs",
        "@@ -5,1 +5,1 @@\n-fn leading() {}\n+fn leading() {}\n",
    ));
    assert_eq!(selected(&diff, &sources), vec![]);
}

#[test]
fn a_test_path_with_a_trailing_argument_list_selects() {
    // `#[test(foo)]` leaves a single group after `test`: the trailing
    // argument list still selects. Denying the group arm (as `false`
    // for the whole trailing-token check would) loses `with_args`.
    let sources = vec![file(
        "log",
        "crates/log/src/args_tests.rs",
        "#[test(foo)]\nfn with_args() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/args_tests.rs",
        "@@ -2,1 +2,1 @@\n-fn with_args() {}\n+fn with_args() {}\n",
    );
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("log", None, true, "with_args")]
    );
}

#[test]
fn a_test_path_followed_by_a_bare_word_selects_nothing() {
    // `#[test foo]` leaves a single bare word after `test`: with no
    // `::` and no argument list the path is rejected. Accepting any
    // single trailing token (as `true` for the trailing-token check
    // would) wrongly selects `odd`.
    let sources = vec![file(
        "log",
        "crates/log/src/bare_tests.rs",
        "#[test foo]\nfn odd() {}\n",
    )];
    let diff = diff_file(
        "crates/log/src/bare_tests.rs",
        "@@ -2,1 +2,1 @@\n-fn odd() {}\n+fn odd() {}\n",
    );
    assert_eq!(selected(&diff, &sources), vec![]);
}

#[test]
fn a_hunk_count_past_u32_is_an_error_naming_the_path() {
    for header in [
        "@@ -1 +18446744073709551615,2 @@\n-old\n+new\n+new\n",
        "@@ -1,2 +4294967295,2 @@\n-old\n-old\n+new\n+new\n",
    ] {
        let diff = diff_file("crates/log/src/span_tests.rs", header);
        match changed_tests(&diff, &members(), &span_sources()) {
            Err(error) => assert!(
                error.contains("crates/log/src/span_tests.rs"),
                "{header}: {error}"
            ),
            Ok(tests) => {
                panic!("{header}: expected an error naming the path, got {tests:?}")
            }
        }
    }
}

const JOURNEY: &str = "#[test]\nfn walks_a_journey() {}\n";
const JOURNEY_HUNK: &str = "@@ -1,0 +1,2 @@\n+#[test]\n+fn walks_a_journey() {}\n";

#[test]
fn a_test_in_a_test_false_target_selects_nothing() {
    let sources = [file("main", "crates/main/tests/main_journeys.rs", JOURNEY)];
    let diff = diff_file("crates/main/tests/main_journeys.rs", JOURNEY_HUNK);
    let result = changed_tests(&diff, &members_with_unrun_test(), &sources);
    assert_eq!(result, Ok(vec![]));
}

#[test]
fn a_test_false_target_leaves_a_sibling_binary_selected() {
    let sources = [
        file("main", "crates/main/tests/main_journeys.rs", JOURNEY),
        file("main", "crates/main/tests/journeys.rs", JOURNEY),
    ];
    let diff = format!(
        "{}{}",
        diff_file("crates/main/tests/main_journeys.rs", JOURNEY_HUNK),
        diff_file("crates/main/tests/journeys.rs", JOURNEY_HUNK),
    );
    let result = changed_tests(&diff, &members_with_unrun_test(), &sources);
    assert_eq!(
        result,
        Ok(vec![refer("main", None, true, "walks_a_journey")])
    );
}

#[test]
fn the_same_test_is_selected_when_no_target_declares_test_false() {
    let sources = [file("main", "crates/main/tests/main_journeys.rs", JOURNEY)];
    let diff = diff_file("crates/main/tests/main_journeys.rs", JOURNEY_HUNK);
    assert_eq!(
        selected(&diff, &sources),
        vec![refer("main", None, true, "walks_a_journey")]
    );
}

const MACOS_TESTS: [&str; 9] = [
    "macos_absolute_git_pointer_at_root_grants_neither",
    "macos_git_pointer_at_a_non_git_dir_grants_neither",
    "macos_git_pointer_with_root_commondir_grants_neither",
    "macos_prepare_failure_names_the_unresolvable_root",
    "macos_profile_denies_a_link_and_its_target",
    "macos_profile_follows_a_worktree_pointer",
    "macos_profile_grants_roots_denies_and_names_no_paths",
    "macos_profile_keeps_hostile_paths_literal",
    "macos_profile_protects_a_checkout_gitdir",
];

fn sandbox(name: &str) -> TestRef {
    refer(
        "tools",
        None,
        true,
        &format!("shell::sandbox::tests::{name}"),
    )
}

fn listed(package: &str, binary_id: &str, kind: &str, name: &str) -> ListedTest {
    ListedTest {
        package: package.to_owned(),
        binary_id: binary_id.to_owned(),
        kind: kind.to_owned(),
        name: name.to_owned(),
    }
}

/// The stress job runs its nextest step only when `stress-plan` prints
/// `run\ttrue`, which is when the selector returns a test.
fn stress_run_line(tests: &[TestRef]) -> &'static str {
    if tests.is_empty() {
        "run\tfalse"
    } else {
        "run\ttrue"
    }
}

fn stress_iterations(iterations: u32, tests: usize) -> String {
    let word = if tests == 1 { "test" } else { "tests" };
    let mut log = String::new();
    for iteration in 1..=iterations {
        log.push_str(&format!(
            " Stress test [   0.001s] iteration {iteration}/{iterations}: {tests} {word} run: {tests} passed\n"
        ));
    }
    log.push_str(&format!(
        "     Summary [   0.001s] {iterations}/{iterations} stress run iterations: {iterations} passed\n"
    ));
    log
}

/// Thirty tests planned, twenty-one compiled on this runner: the nine
/// `macos_*` names from the Linux stress failure, logged, and the count
/// check accepts the twenty-one the run would execute.
#[test]
fn the_stress_job_logs_the_nine_macos_tests_and_accepts_the_twenty_one() {
    let mut planned = Vec::new();
    let mut present = Vec::new();
    for index in 1..=21 {
        let test = sandbox(&format!("kept_{index:02}"));
        present.push(listed("tools", "tools", "lib", &test.name.clone()));
        planned.push(test);
    }
    for name in MACOS_TESTS {
        planned.push(sandbox(name));
    }
    let (kept, dropped) = compiled_tests(&planned, &present);
    assert_eq!(kept.len(), 21);
    assert_eq!(
        dropped.iter().map(test_label).collect::<Vec<_>>(),
        MACOS_TESTS
            .iter()
            .map(|name| format!("tools shell::sandbox::tests::{name}"))
            .collect::<Vec<_>>()
    );
    assert_eq!(stress_run_line(&kept), "run\ttrue");
    let temp = fakes::TempDir::new("xtask-stress-cfg");
    temp.write("run.log", &stress_iterations(30, 21));
    let path = temp.path().join("run.log");
    let args = vec![
        "--log".to_owned(),
        path.to_string_lossy().into_owned(),
        "--count".to_owned(),
        "30".to_owned(),
        "--tests".to_owned(),
        "21".to_owned(),
    ];
    assert_eq!(crate::stress::stress_check_command(&args), Ok(true));
    let mut planned_thirty = args;
    *planned_thirty.last_mut().unwrap() = "30".to_owned();
    let mismatch = crate::stress::stress_check_command(&planned_thirty);
    assert!(
        mismatch
            .as_ref()
            .is_err_and(|error| error.contains("ran 21 tests; plan names 30")),
        "{mismatch:?}"
    );
}

/// Every planned test compiled out: the selector returns nothing, so
/// `stress-plan` prints `run\tfalse` and the job skips the run.
#[test]
fn the_stress_job_skips_when_the_runner_compiles_none_of_the_plan() {
    let planned: Vec<TestRef> = MACOS_TESTS.iter().copied().map(sandbox).collect();
    let (kept, dropped) = compiled_tests(&planned, &[]);
    assert!(kept.is_empty());
    assert_eq!(dropped.len(), MACOS_TESTS.len());
    for name in MACOS_TESTS {
        assert!(
            dropped.iter().any(|test| test.name.ends_with(name)),
            "{name}"
        );
    }
    assert_eq!(stress_run_line(&kept), "run\tfalse");
}

#[test]
fn a_listed_mismatch_is_not_a_compiled_test() {
    let json = r#"{"rust-suites":{"tools":{"package-name":"tools","binary-id":"tools","kind":"lib","testcases":{"shell::sandbox::tests::linux_one":{"filter-match":{"status":"matches"}},"shell::sandbox::tests::macos_one":{"filter-match":{"status":"mismatch","reason":"expression"}}}}}}"#;
    let listed = matching_tests(json).expect("json");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "shell::sandbox::tests::linux_one");
}

#[test]
fn a_narrowed_filter_excludes_only_the_test_the_runner_omitted() {
    let planned = "\
planned\ttools\t\ttrue\tshell::sandbox::tests::linux_one
planned\ttools\t\ttrue\tshell::sandbox::tests::macos_one
";
    let json = r#"{"rust-suites":{"tools":{"package-name":"tools","binary-id":"tools","kind":"lib","testcases":{"shell::sandbox::tests::linux_one":{"filter-match":{"status":"matches"}}}}}}"#;
    let plan = narrow_plan("binary_id(tools::sandbox)", planned, json).expect("plan");
    assert!(plan.run);
    assert_eq!(
        plan.dropped,
        vec!["tools shell::sandbox::tests::macos_one".to_owned()]
    );
    assert!(
        plan.filter
            .contains("not (package(tools) & test(=shell::sandbox::tests::macos_one))")
    );
    assert!(!plan.filter.contains("linux_one"));
    let empty = narrow_plan(
        "binary_id(tools::sandbox)",
        planned,
        r#"{"rust-suites":{}}"#,
    )
    .expect("empty");
    assert!(!empty.run);
    assert!(empty.filter.is_empty());
    assert_eq!(empty.dropped.len(), 2);
}

#[test]
fn a_unit_test_listing_does_not_keep_an_integration_test_of_the_same_name() {
    let planned = [refer("tools", Some("tools::extra"), false, "same")];
    let (kept, dropped) = compiled_tests(&planned, &[listed("tools", "tools", "lib", "same")]);
    assert!(kept.is_empty());
    assert_eq!(dropped.len(), 1);
    let (kept, dropped) =
        compiled_tests(&planned, &[listed("tools", "tools::extra", "test", "same")]);
    assert_eq!(kept.len(), 1);
    assert!(dropped.is_empty());
}

#[test]
fn tests_in_files_names_every_test_and_skips_a_missing_file() {
    let sources = span_sources();
    let files = vec!["crates/log/src/span_tests.rs".to_owned()];
    assert_eq!(
        tests_in_files(&files, &members(), &sources).expect("tests"),
        vec![
            refer("log", None, true, "first"),
            refer("log", None, true, "second"),
        ]
    );
    let missing = vec!["crates/log/src/missing_tests.rs".to_owned()];
    assert_eq!(
        tests_in_files(&missing, &members(), &sources).expect("missing"),
        Vec::<TestRef>::new()
    );
}

#[test]
fn tests_in_files_only_keeps_compiler_tests_with_a_source_function_match() {
    let path = "crates/log/src/selected_tests.rs";
    let sources = vec![file("log", path, "#[test] fn selected() {}\n")];
    let index = TestIndex::from_fixtures(vec![(
        path.to_owned(),
        TestBinary {
            tests: vec![
                refer("log", None, true, "selected"),
                refer("log", None, true, "compiled_but_not_in_source"),
            ],
        },
    )]);

    assert_eq!(
        super::tests_in_files(&[path.to_owned()], &members(), &sources, &index)
            .expect("tests in file"),
        vec![refer("log", None, true, "selected")]
    );
}

#[test]
fn tests_in_files_selects_nothing_for_a_helper_under_tests() {
    let path = "crates/log/tests/support/mod.rs";
    let sources = vec![file("log", path, "pub fn shared_setup() {}\n")];
    let index = TestIndex::from_fixtures(vec![
        (
            path.to_owned(),
            TestBinary {
                tests: vec![refer("log", Some("log::driver"), false, "runs_driver")],
            },
        ),
        (
            path.to_owned(),
            TestBinary {
                tests: vec![refer("log", Some("log::journey"), false, "runs_journey")],
            },
        ),
    ]);

    // A changed file under `tests/` with no test function selects nothing
    // (`docs/ci.md`, "On every pull request that changes code"). Two
    // binaries that both list tests prove the empty selection is a skip,
    // not a fan-out that happened to find no tests.
    let binaries = index.binaries_for(path);
    assert!(
        binaries.len() >= 2,
        "helper compiles into {}",
        binaries.len()
    );
    for binary in binaries {
        assert!(!binary.tests.is_empty(), "each binary lists a test");
    }
    assert_eq!(
        super::tests_in_files(&[path.to_owned()], &members(), &sources, &index)
            .expect("tests in helper file"),
        Vec::<TestRef>::new()
    );
}

#[test]
fn tests_in_files_compares_the_path_with_each_unrun_test_path() {
    let normal = "crates/main/tests/normal.rs";
    let unrun = "crates/main/tests/main_journeys.rs";
    let files = vec![normal.to_owned(), unrun.to_owned()];
    let sources = vec![
        file("main", normal, "#[test] fn ordinary() {}\n"),
        file("main", unrun, "#[test] fn journey() {}\n"),
    ];
    let index = TestIndex::from_fixtures(vec![
        (
            normal.to_owned(),
            TestBinary {
                tests: vec![refer("main", None, true, "ordinary")],
            },
        ),
        (
            unrun.to_owned(),
            TestBinary {
                tests: vec![refer("main", None, true, "journey")],
            },
        ),
    ]);

    assert_eq!(
        super::tests_in_files(&files, &members_with_unrun_test(), &sources, &index)
            .expect("tests in files"),
        vec![refer("main", None, true, "ordinary")]
    );
}

#[test]
fn a_planned_line_round_trips() {
    let unit = refer("tools", None, true, "shell::sandbox::tests::macos_one");
    assert_eq!(
        parse_planned(&planned_line(&unit)).expect("unit"),
        vec![unit]
    );
    let binary = refer("tools", Some("tools::extra"), false, "integration_one");
    assert_eq!(
        parse_planned(&planned_line(&binary)).expect("binary"),
        vec![binary]
    );
}

#[test]
fn the_program_test_fixture_keeps_the_source_plan() {
    let diff = span_diff("@@ -10,1 +10,1 @@\n-/// old\n+/// new\n");
    assert_eq!(
        selected(&diff, &span_sources()),
        vec![refer("log", None, true, "second")]
    );
}

/// The filer writes one marker sentence per sighting, a `tested` line, and
/// the failure text inside a fence; a later unclosed fence keeps its
/// marker-looking line from naming a test. Only the marker outside any
/// fence comes out, normalised past the binary prefix.
#[test]
fn issue_test_names_reads_only_the_marker_outside_fences() {
    let body = "The test `main reviewer_setup::the_setup_saves` passed after a retry on linux.\n\
        tested deadbeef\n\
        ```\n\
        failure text quoting `other::t`\n\
        ```\n\
        ```\n\
        The test `sneaky::inside` passed after a retry on linux.\n";
    assert_eq!(
        super::issue_test_names(body),
        vec!["reviewer_setup::the_setup_saves".to_owned()]
    );
}

#[test]
fn issue_test_names_empty_text_yields_nothing() {
    assert_eq!(super::issue_test_names(""), Vec::<String>::new());
}

#[test]
fn issue_test_names_keeps_an_id_with_no_space_whole() {
    let body = "The test `lonely` passed after a retry on linux.\n";
    assert_eq!(super::issue_test_names(body), vec!["lonely".to_owned()]);
}

#[test]
fn issue_test_names_drops_a_marker_without_a_closing_backtick() {
    let body = "The test `unclosed\n";
    assert_eq!(super::issue_test_names(body), Vec::<String>::new());
}

#[test]
fn issue_test_names_drops_an_empty_marker() {
    let body = "The test `` passed after a retry on linux.\n";
    assert_eq!(super::issue_test_names(body), Vec::<String>::new());
}

#[test]
fn issue_test_names_dedups_keeping_first_order() {
    let body = "The test `main bravo::two` passed after a retry on linux.\n\
        The test `main alpha::one` passed after a retry on linux.\n\
        The test `main bravo::two` passed after a retry on linux.\n";
    assert_eq!(
        super::issue_test_names(body),
        vec!["bravo::two".to_owned(), "alpha::one".to_owned()]
    );
}

#[test]
fn old_integration_ids_match_their_merged_test_names() {
    for (id, package, name) in [
        (
            "main::hub_daemon hub_list::retry",
            "main",
            "hub_daemon::hub_list::retry",
        ),
        ("main::leak_probe retry", "main", "leak_probe::retry"),
        ("doors::connect retry", "doors", "connect::retry"),
        ("log::dump retry", "log", "dump::retry"),
        ("xtask::cli retry", "xtask", "cli::retry"),
        ("tools::call retry", "tools", "call::retry"),
        ("fakes::provider retry", "fakes", "provider::retry"),
        ("tui::draw retry", "tui", "draw::retry"),
        (
            "main::integration leak_probe::retry",
            "main",
            "leak_probe::retry",
        ),
    ] {
        let body = format!("The test `{id}` passed after a retry.\n");
        let names = super::issue_test_names(&body);
        let expected = refer(package, Some("integration"), false, name);
        let unrelated = refer(package, Some("integration"), false, "other::retry");
        let (named, rest) =
            super::split_named_tests(&[expected.clone(), unrelated.clone()], &names);
        assert_eq!(named, vec![expected], "{id}");
        assert_eq!(rest, vec![unrelated], "{id}");
    }
}

/// `docs/ci.md`, "On every pull request that changes code": named flakes
/// receive the named-test stress count, including old and current ids.
#[test]
fn named_flakes_with_current_and_old_ids_stay_in_the_named_stress_set() {
    let cases = [
        (
            "tui::jigs draw_jig::it_reports_usage_without_arguments",
            "tui",
            "draw_jig::it_reports_usage_without_arguments",
        ),
        (
            "tools::alloc web_fetch_copies::retry",
            "tools",
            "web_fetch_copies::retry",
        ),
        (
            "fakes::alloc one_large_block_from_alloc_counts_one",
            "fakes",
            "one_large_block_from_alloc_counts_one",
        ),
        (
            "config::credentials the_stored_credential_comes_first",
            "config",
            "credentials::the_stored_credential_comes_first",
        ),
        ("extensions::loading retry", "extensions", "loading::retry"),
        ("provider::request retry", "provider", "request::retry"),
        (
            "main::main_journeys session_flows::retry",
            "main",
            "session_flows::retry",
        ),
        ("extensions::commit_identity retry", "extensions", "retry"),
        ("extensions::moved_tags retry", "extensions", "retry"),
        ("provider::wiring retry", "provider", "retry"),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(id, package, name)| {
            let body = format!("The test `{id}` passed after a retry.\n");
            let expected = refer(package, Some("integration"), false, name);
            let (named, _) = super::split_named_tests(&[expected], &super::issue_test_names(&body));
            (*id, !named.is_empty())
        })
        .collect();
    let expected: Vec<_> = cases.iter().map(|(id, _, _)| (*id, true)).collect();
    assert_eq!(actual, expected);
}

#[test]
fn binary_and_example_ids_match_their_test_names() {
    for id in [
        "main::bin/fiber foo::bar",
        "main::bin/fiber-keeper foo::bar",
        "xtask::bin/xtask foo::bar",
        "main::example/demo foo::bar",
    ] {
        let body = format!("The test `{id}` passed after a retry.\n");
        let expected = refer("main", None, true, "foo::bar");
        let unrelated = refer("main", None, true, "other::bar");
        let (named, rest) = super::split_named_tests(
            &[expected.clone(), unrelated.clone()],
            &super::issue_test_names(&body),
        );
        assert_eq!(named, vec![expected], "{id}");
        assert_eq!(rest, vec![unrelated], "{id}");
    }
}

#[test]
fn test_name_matches_keeps_its_exact_and_suffix_arms() {
    assert!(test_name_matches(
        "reviewer_setup::the_setup_saves",
        "reviewer_setup::the_setup_saves",
        None
    ));
    assert!(test_name_matches(
        "reviewer_setup::the_setup_saves",
        "the_setup_saves",
        None
    ));
    assert!(!test_name_matches(
        "reviewer_setup::the_setup_saves",
        "other",
        None
    ));
    assert!(test_name_matches("support::probe_tests::x", "x", None));
}

#[test]
fn test_name_matches_stays_inside_the_member_module() {
    let hub_list = Some("hub_list");
    assert!(test_name_matches(
        "hub_list::a_taken_port",
        "a_taken_port",
        hub_list
    ));
    assert!(!test_name_matches(
        "hub_remote_terminal::a_taken_port",
        "a_taken_port",
        hub_list
    ));
    // A nested module inside the member still matches, and a module that
    // only starts with the member's name does not.
    assert!(test_name_matches(
        "hub_list::inner::a_taken_port",
        "a_taken_port",
        hub_list
    ));
    assert!(!test_name_matches(
        "hub_list_extra::a_taken_port",
        "a_taken_port",
        hub_list
    ));
    assert!(!test_name_matches(
        "hub_list::a_taken_port",
        "other",
        hub_list
    ));
}

#[test]
fn member_module_names_only_a_file_beside_an_area_root() {
    let area = [file("main", "crates/main/tests/hub_daemon/main.rs", "")];
    let nested = [file(
        "main",
        "crates/main/tests/hub_daemon/deep/main.rs",
        "",
    )];
    let crate_relative = [file("main", "tests/area/main.rs", "")];
    assert_eq!(
        member_module("crates/main/tests/hub_daemon/hub_list.rs", &area),
        Some("hub_list".to_owned())
    );
    assert_eq!(
        member_module("tests/area/x.rs", &crate_relative),
        Some("x".to_owned())
    );
    let merged = [
        file("main", "crates/main/tests/integration/main.rs", ""),
        file("main", "crates/main/tests/hub_daemon/mod.rs", ""),
    ];
    assert_eq!(
        member_module("crates/main/tests/hub_daemon/hub_list.rs", &merged),
        Some("hub_daemon::hub_list".to_owned())
    );
    assert_eq!(
        member_module("crates/main/tests/hub_daemon/mod.rs", &merged),
        Some("hub_daemon".to_owned())
    );
    // The old root itself is no member, a file with no root beside it has no
    // module, and `tests` must be the area's parent directory.
    assert_eq!(
        member_module("crates/main/tests/hub_daemon/main.rs", &area),
        None
    );
    assert_eq!(
        member_module("crates/main/tests/hub_daemon/hub_list.rs", &[]),
        None
    );
    assert_eq!(
        member_module("crates/main/tests/hub_daemon/deep/x.rs", &nested),
        None
    );
    assert_eq!(member_module("crates/main/tests/hub_list.rs", &area), None);
}

const HUB_LIST: &str = "#[test]
fn a_taken_port_is_retried_with_a_fresh_one() {
    let port = 1;
}
";

/// An index of one `main::hub_daemon` area binary: every source file of the
/// area maps to the same binary, as the compiler's dep-info does.
fn area_index(sources: &[&str], names: &[&str]) -> TestIndex {
    let binary = TestBinary {
        tests: names
            .iter()
            .map(|name| refer("main", Some("main::hub_daemon"), false, name))
            .collect(),
    };
    TestIndex::from_fixtures(
        sources
            .iter()
            .map(|path| ((*path).to_owned(), binary.clone()))
            .collect(),
    )
}

const AREA_MAIN: &str = "crates/main/tests/hub_daemon/main.rs";
const AREA_LIST: &str = "crates/main/tests/hub_daemon/hub_list.rs";
const AREA_REMOTE: &str = "crates/main/tests/hub_daemon/hub_remote_terminal.rs";

fn area_sources() -> Vec<RustFile> {
    vec![
        file(
            "main",
            AREA_MAIN,
            "mod hub_list;\nmod hub_remote_terminal;\n",
        ),
        file("main", AREA_LIST, HUB_LIST),
        file("main", AREA_REMOTE, HUB_LIST),
    ]
}

#[test]
fn a_hunk_in_one_area_member_selects_only_that_members_test() {
    // Two files of one area hold a test of the same name. A change to
    // `hub_list.rs` must not mark the unchanged `hub_remote_terminal.rs`
    // test as touched: the retry rule forgives only untouched tests.
    let index = area_index(
        &[AREA_MAIN, AREA_LIST, AREA_REMOTE],
        &[
            "hub_list::a_taken_port_is_retried_with_a_fresh_one",
            "hub_remote_terminal::a_taken_port_is_retried_with_a_fresh_one",
        ],
    );
    let diff = diff_file(
        AREA_LIST,
        "@@ -3,1 +3,1 @@\n-    let port = 0;\n+    let port = 1;\n",
    );
    let got = super::changed_tests(&diff, &members(), &area_sources(), &index);
    assert_eq!(
        got,
        Ok(vec![refer(
            "main",
            Some("main::hub_daemon"),
            false,
            "hub_list::a_taken_port_is_retried_with_a_fresh_one"
        )])
    );
    let all = super::tests_in_files(&[AREA_LIST.to_owned()], &members(), &area_sources(), &index);
    assert_eq!(
        all,
        Ok(vec![refer(
            "main",
            Some("main::hub_daemon"),
            false,
            "hub_list::a_taken_port_is_retried_with_a_fresh_one"
        )])
    );
}

#[test]
fn an_inline_module_inside_an_area_member_is_still_selected() {
    let source = "mod inner {
    #[test]
    fn case() {
        let x = 1;
    }
}
";
    let sources = vec![
        file("main", AREA_MAIN, "mod hub_list;\n"),
        file("main", AREA_LIST, source),
    ];
    let index = area_index(&[AREA_MAIN, AREA_LIST], &["hub_list::inner::case"]);
    let diff = diff_file(
        AREA_LIST,
        "@@ -4,1 +4,1 @@\n-        let x = 0;\n+        let x = 1;\n",
    );
    assert_eq!(
        super::changed_tests(&diff, &members(), &sources, &index),
        Ok(vec![refer(
            "main",
            Some("main::hub_daemon"),
            false,
            "hub_list::inner::case"
        )])
    );
}

#[test]
fn a_support_file_with_no_area_root_keeps_the_suffix_match() {
    // `tests/support/probe_tests.rs` of a crate with no `support/main.rs`
    // is no area member: its tests are `support::probe_tests::x`.
    let path = "crates/extensions/tests/support/probe_tests.rs";
    let sources = vec![file(
        "extensions",
        path,
        "#[test]\nfn x() {\n    let a = 1;\n}\n",
    )];
    let binary = TestBinary {
        tests: vec![refer(
            "extensions",
            Some("extensions::probe"),
            false,
            "support::probe_tests::x",
        )],
    };
    let index = TestIndex::from_fixtures(vec![(path.to_owned(), binary)]);
    let diff = diff_file(path, "@@ -3,1 +3,1 @@\n-    let a = 0;\n+    let a = 1;\n");
    assert_eq!(
        super::changed_tests(&diff, &members(), &sources, &index),
        Ok(vec![refer(
            "extensions",
            Some("extensions::probe"),
            false,
            "support::probe_tests::x"
        )])
    );
}

#[test]
fn a_top_level_test_file_keeps_the_exact_and_suffix_arms() {
    let path = "crates/main/tests/x.rs";
    let sources = vec![file("main", path, "#[test]\nfn f() {\n    let a = 1;\n}\n")];
    let binary = TestBinary {
        tests: vec![
            refer("main", Some("main::x"), false, "f"),
            refer("main", Some("main::x"), false, "inner::f"),
        ],
    };
    let index = TestIndex::from_fixtures(vec![(path.to_owned(), binary)]);
    let diff = diff_file(path, "@@ -3,1 +3,1 @@\n-    let a = 0;\n+    let a = 1;\n");
    let got = super::changed_tests(&diff, &members(), &sources, &index).unwrap_or_default();
    assert_eq!(got.len(), 2, "{got:?}");
}

#[test]
fn split_named_tests_partitions_in_diff_order() {
    let touched = vec![
        refer("main", Some("main::driver"), false, "alpha::one"),
        refer(
            "main",
            Some("main::driver"),
            false,
            "reviewer_setup::the_setup_saves",
        ),
        refer("main", Some("main::driver"), false, "alpha::two"),
    ];
    let (named, rest) =
        super::split_named_tests(&touched, &["reviewer_setup::the_setup_saves".to_owned()]);
    assert_eq!(named, vec![touched[1].clone()]);
    assert_eq!(rest, vec![touched[0].clone(), touched[2].clone()]);
}

#[test]
fn split_named_tests_matches_by_exact_equality_only() {
    let touched = vec![refer(
        "main",
        Some("main::driver"),
        false,
        "reviewer_setup::the_setup_saves",
    )];
    let (named, rest) = super::split_named_tests(&touched, &["the_setup_saves".to_owned()]);
    assert!(named.is_empty());
    assert_eq!(rest, touched);
}

#[test]
fn split_named_tests_keeps_everything_when_nothing_matches() {
    let touched = vec![
        refer("main", Some("main::driver"), false, "alpha::one"),
        refer("main", Some("main::driver"), false, "alpha::two"),
    ];
    let (named, rest) = super::split_named_tests(&touched, &["missing::test".to_owned()]);
    assert!(named.is_empty());
    assert_eq!(rest, touched);
}

#[test]
fn split_named_tests_names_everything_when_all_match() {
    let touched = vec![
        refer("main", Some("main::driver"), false, "alpha::one"),
        refer("main", Some("main::driver"), false, "alpha::two"),
    ];
    let names = vec!["alpha::one".to_owned(), "alpha::two".to_owned()];
    let (named, rest) = super::split_named_tests(&touched, &names);
    assert_eq!(named, touched);
    assert!(rest.is_empty());
}

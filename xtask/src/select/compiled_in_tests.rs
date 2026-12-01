use std::collections::BTreeSet;

use super::*;
use crate::select::tests::{members, package_members, strings};
use crate::select::{Selection, classify_with};

fn contract_src(source: &str) -> RustFile {
    RustFile {
        krate: "contract".to_owned(),
        path: "crates/contract/src/lib.rs".to_owned(),
        rel: "src/lib.rs".to_owned(),
        source: source.to_owned(),
    }
}

fn loop_src(source: &str) -> RustFile {
    RustFile {
        krate: "loop".to_owned(),
        path: "crates/loop/src/reviewer.rs".to_owned(),
        rel: "src/reviewer.rs".to_owned(),
        source: source.to_owned(),
    }
}

fn main_src(source: &str) -> RustFile {
    RustFile {
        krate: "main".to_owned(),
        path: "crates/main/tests/ask.rs".to_owned(),
        rel: "tests/ask.rs".to_owned(),
        source: source.to_owned(),
    }
}

/// Sources compiling in a small surface: contract's docs and in-crate
/// prompt, loop's prompt and shared skill, and main's cross-crate review
/// support and shared skill.
fn surface_files() -> Vec<RustFile> {
    vec![
        contract_src(
            "include_str!(\"../../../docs/events.md\");\ninclude_str!(\"../../../docs/errors.md\");\ninclude_str!(\"../prompt/system.md\");\ninclude_str!(\"owned.bin\");\n",
        ),
        loop_src(
            "include_str!(\"../prompt/system.md\");\ninclude_str!(\"../../../docs/skills/using-fiber/SKILL.md\");\n",
        ),
        main_src(
            "#[path = \"../../loop/tests/support/review.rs\"]\nmod review;\ninclude_str!(\"../../../docs/skills/using-fiber/SKILL.md\");\n",
        ),
    ]
}

fn rows(pairs: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    pairs
        .iter()
        .map(|(path, krate)| ((*path).to_owned(), (*krate).to_owned()))
        .collect()
}

#[test]
fn derivation_collects_every_compiled_in_row() {
    assert_eq!(
        compiled_in_rows(&surface_files(), &members()).unwrap(),
        rows(&[
            ("crates/contract/prompt/system.md", "contract"),
            ("docs/errors.md", "contract"),
            ("docs/events.md", "contract"),
            ("crates/loop/prompt/system.md", "loop"),
            ("docs/skills/using-fiber/SKILL.md", "loop"),
            ("crates/loop/tests/support/review.rs", "main"),
            ("docs/skills/using-fiber/SKILL.md", "main"),
        ])
    );
}

#[test]
fn a_non_docs_include_inside_the_crate_dir_derives_no_row() {
    assert_eq!(
        compiled_in_rows(
            &[contract_src("include_str!(\"owned.bin\");\n")],
            &members()
        )
        .unwrap(),
        rows(&[])
    );
}

#[test]
fn a_raw_string_include_is_resolved() {
    for extra in [
        r#"include_str!(r"../../../docs/events.md");"#,
        r##"include_str!(r#"../../../docs/events.md"#);"##,
    ] {
        assert_eq!(
            compiled_in_rows(&[contract_src(extra)], &members()).unwrap(),
            rows(&[("docs/events.md", "contract")]),
            "{extra}"
        );
    }
}

#[test]
fn include_bytes_derives_its_target() {
    assert_eq!(
        compiled_in_rows(
            &[contract_src(
                "include_bytes!(\"../../../docs/events.md\");\n"
            )],
            &members()
        )
        .unwrap(),
        rows(&[("docs/events.md", "contract")])
    );
}

#[test]
fn a_trailing_comma_on_an_include_is_accepted() {
    for extra in [
        r#"include_str!("../../../docs/events.md",);"#,
        r#"include_bytes!("../../../docs/events.md",);"#,
    ] {
        assert_eq!(
            compiled_in_rows(&[contract_src(extra)], &members()).unwrap(),
            rows(&[("docs/events.md", "contract")]),
            "{extra}"
        );
    }
}

#[test]
fn another_macro_with_a_string_argument_derives_no_row() {
    assert_eq!(
        compiled_in_rows(
            &[contract_src("my_macro!(\"../prompt/system.md\");\n")],
            &members()
        )
        .unwrap(),
        rows(&[])
    );
}

#[test]
fn an_unresolvable_include_argument_fails() {
    let files = [contract_src(
        "include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../docs/events.md\"));\n",
    )];
    assert_eq!(
        compiled_in_rows(&files, &members()).unwrap_err(),
        [
            "crates/contract/src/lib.rs: include_str! argument is not a string literal; the compiled-in check cannot resolve it"
        ]
    );
}

#[test]
fn an_include_with_tokens_after_the_literal_fails() {
    let files = [contract_src("include_str!(\"a.md\", \"b\");\n")];
    assert_eq!(
        compiled_in_rows(&files, &members()).unwrap_err(),
        [
            "crates/contract/src/lib.rs: include_str! argument is not a string literal; the compiled-in check cannot resolve it"
        ]
    );
}

#[test]
fn a_file_that_does_not_tokenise_fails() {
    let files = [contract_src("fn broken( {\n")];
    let failures = compiled_in_rows(&files, &members()).unwrap_err();
    assert_eq!(failures.len(), 1);
    assert!(
        failures[0].starts_with("crates/contract/src/lib.rs: does not tokenise as Rust: "),
        "{}",
        failures[0]
    );
}

#[test]
fn a_cross_crate_path_module_derives_a_row() {
    // `crates/main/tests/ask.rs` reads the loop review support file
    // through `#[path]`, so derivation carries it for `main`.
    assert_eq!(
        compiled_in_rows(
            &[main_src(
                "#[path = \"../../loop/tests/support/review.rs\"]\nmod review;\n"
            )],
            &members()
        )
        .unwrap(),
        rows(&[("crates/loop/tests/support/review.rs", "main")])
    );
    // An in-crate `#[path]` target derives no row, like an in-crate include.
    assert_eq!(
        compiled_in_rows(
            &[contract_src("#[path = \"owned.rs\"]\nmod owned;\n")],
            &members()
        )
        .unwrap(),
        rows(&[])
    );
}

/// The rows the fold tests compile in: the loop review support they read
/// through `#[path]`, plus one row per fixture session those tests
/// compile in. Each stays derived while the tests include it, so a row
/// deleted without its include must fail the gate.
fn pinned_rows() -> [(&'static str, &'static str); 4] {
    [
        ("crates/loop/tests/support/review.rs", "main"),
        (
            "crates/loop/tests/fixtures/reviewer_consent/control-1-credentialed-probe/events.jsonl",
            "main",
        ),
        (
            "crates/loop/tests/fixtures/reviewer_consent/field-1-typed-restart-and-run/events.jsonl",
            "main",
        ),
        (
            "crates/loop/tests/fixtures/reviewer_consent/shape-6-reason-names-different-call/events.jsonl",
            "main",
        ),
    ]
}

#[test]
fn the_pinned_rows_derive_from_their_includes() {
    let source = "#[path = \"../../loop/tests/support/review.rs\"]\nmod review;\ninclude_str!(\"../../loop/tests/fixtures/reviewer_consent/control-1-credentialed-probe/events.jsonl\");\ninclude_str!(\"../../loop/tests/fixtures/reviewer_consent/field-1-typed-restart-and-run/events.jsonl\");\ninclude_str!(\"../../loop/tests/fixtures/reviewer_consent/shape-6-reason-names-different-call/events.jsonl\");\n";
    let derived = compiled_in_rows(
        &[RustFile {
            krate: "main".to_owned(),
            path: "crates/main/tests/fold.rs".to_owned(),
            rel: "tests/fold.rs".to_owned(),
            source: source.to_owned(),
        }],
        &members(),
    )
    .unwrap();
    for p in pinned_rows() {
        assert!(derived.contains(&(p.0.to_owned(), p.1.to_owned())), "{p:?}");
    }
}

#[test]
fn a_derived_markdown_inside_the_crate_dir_runs_that_crate_alone() {
    let selection = classify_with(
        &strings(&["crates/contract/prompt/system.md"]),
        &members(),
        &[("crates/contract/prompt/system.md", "contract")],
        &[],
    );
    assert_eq!(selection, Selection::Crates(strings(&["contract"])));
    assert_eq!(selection.mode(), "crates");
}

fn package_src(krate: &str, path: &str, source: &str) -> RustFile {
    RustFile {
        krate: krate.to_owned(),
        path: path.to_owned(),
        rel: "src/lib.rs".to_owned(),
        source: source.to_owned(),
    }
}

fn config_reads_a_package() -> RustFile {
    package_src(
        "config",
        "crates/config/tests/credentials.rs",
        "fn dir() -> PathBuf {\n    std::path::PathBuf::from(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../providers/opencode\")\n}\n",
    )
}

fn main_reads_a_package() -> RustFile {
    package_src(
        "main",
        "crates/main/tests/ask.rs",
        "fn package(name: &str) -> PathBuf {\n    Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../providers\").join(name)\n}\n",
    )
}

fn cli_reads_a_package() -> RustFile {
    package_src(
        "cli",
        "crates/cli/src/login/browser_tests.rs",
        "fn copy() -> PathBuf {\n    std::path::PathBuf::from(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../providers/codex\")\n}\n",
    )
}

fn extensions_reads_a_package() -> RustFile {
    package_src(
        "extensions",
        "crates/extensions/build.rs",
        "let manifest = env!(\"CARGO_MANIFEST_DIR\");\nlet root = \"../../providers\";\n",
    )
}

fn xtask_reads_a_package() -> RustFile {
    package_src(
        "xtask",
        "xtask/tests/models_dev.rs",
        "let providers = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../providers\");\n",
    )
}

fn package_ok_files() -> Vec<RustFile> {
    vec![
        cli_reads_a_package(),
        config_reads_a_package(),
        extensions_reads_a_package(),
        main_reads_a_package(),
        xtask_reads_a_package(),
    ]
}

#[test]
fn the_package_reader_list_matches_its_sources() {
    assert_eq!(
        package_reader_mismatches(&package_ok_files(), &package_members()).unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn an_unlisted_crate_that_reads_a_package_fails() {
    let mut files = package_ok_files();
    files.push(package_src(
        "tools",
        "crates/tools/src/search.rs",
        "let root = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../providers\");\n",
    ));
    assert_eq!(
        package_reader_mismatches(&files, &package_members()).unwrap(),
        [
            "tools: its sources read a first-party package, but the package-reader list does not list it"
        ]
    );
}

#[test]
fn a_listed_crate_with_no_reading_source_fails() {
    assert_eq!(
        package_reader_mismatches(&[config_reads_a_package()], &package_members()).unwrap(),
        [
            "cli: listed as reading a first-party package, but no source reads one",
            "extensions: listed as reading a first-party package, but no source reads one",
            "main: listed as reading a first-party package, but no source reads one",
            "xtask: listed as reading a first-party package, but no source reads one"
        ]
    );
}

#[test]
fn a_package_literal_in_a_comment_does_not_count() {
    let mut files = package_ok_files();
    files.push(package_src(
        "tools",
        "crates/tools/src/search.rs",
        "let root = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\n// let old = \"../../providers/opencode\";\n",
    ));
    assert_eq!(
        package_reader_mismatches(&files, &package_members()).unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn a_package_literal_without_the_manifest_does_not_count() {
    let mut files = package_ok_files();
    files.push(package_src(
        "tools",
        "crates/tools/src/search.rs",
        "let dir = \"../../providers/opencode\";\n",
    ));
    assert_eq!(
        package_reader_mismatches(&files, &package_members()).unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn a_joined_providers_segment_counts() {
    let mut files = package_ok_files();
    files.push(package_src(
        "tools",
        "crates/tools/src/search.rs",
        "let root = PathBuf::from(env!(\"CARGO_MANIFEST_DIR\")).join(\"..\").join(\"..\").join(\"providers\");\n",
    ));
    assert_eq!(
        package_reader_mismatches(&files, &package_members()).unwrap(),
        [
            "tools: its sources read a first-party package, but the package-reader list does not list it"
        ]
    );
}

#[test]
fn a_raw_string_package_literal_counts() {
    let mut files = package_ok_files();
    files.push(package_src(
        "tools",
        "crates/tools/src/search.rs",
        "let dir = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(r\"../../providers/opencode\");\n",
    ));
    assert_eq!(
        package_reader_mismatches(&files, &package_members()).unwrap(),
        [
            "tools: its sources read a first-party package, but the package-reader list does not list it"
        ]
    );
}

#[test]
fn a_crates_extensions_segment_counts() {
    // Fails safe: a `CARGO_MANIFEST_DIR` file naming `"crates/extensions"`
    // counts as reading a package, so the list carries it.
    let mut files = package_ok_files();
    files.push(package_src(
        "tools",
        "crates/tools/src/search.rs",
        "let dir = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"crates/extensions/foo\");\n",
    ));
    assert_eq!(
        package_reader_mismatches(&files, &package_members()).unwrap(),
        [
            "tools: its sources read a first-party package, but the package-reader list does not list it"
        ]
    );
}

#[test]
fn non_package_literals_with_the_manifest_do_not_count() {
    // Kills the `==` -> `!=` mutants on either segment comparison in
    // `reads_package::walk`: with `!=`, every one of these literals would
    // count as a package path. `"tests/pages"` is the real case
    // (`crates/tools/src/web_fetch/pages_tests.rs` joins it onto
    // `CARGO_MANIFEST_DIR` without reading a package).
    for literal in ["../../research", "tests/pages", "providersX/a"] {
        let mut files = package_ok_files();
        files.push(package_src(
            "tools",
            "crates/tools/src/search.rs",
            &format!("let dir = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"{literal}\");\n"),
        ));
        assert_eq!(
            package_reader_mismatches(&files, &package_members()).unwrap(),
            Vec::<String>::new(),
            "{literal}"
        );
    }
}

#[test]
fn a_file_that_does_not_tokenise_fails_the_package_check() {
    let mut files = package_ok_files();
    files.push(package_src(
        "tools",
        "crates/tools/src/search.rs",
        "fn broken( {\n",
    ));
    let failure = package_reader_mismatches(&files, &package_members()).unwrap_err();
    assert!(
        failure.starts_with("crates/tools/src/search.rs: does not tokenise as Rust: "),
        "{failure}"
    );
}

#[test]
fn an_include_str_in_a_comment_is_ignored() {
    assert_eq!(
        compiled_in_rows(
            &[contract_src(
                "// include_str!(\"../../../docs/events.md\");\n"
            )],
            &members()
        )
        .unwrap(),
        rows(&[])
    );
}

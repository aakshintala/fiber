use super::*;

use crate::rules::RustFile;
use crate::select::tests::members_with_tools;

fn runtime_src(krate: &str, path: &str, rel: &str, source: &str) -> RustFile {
    RustFile {
        krate: krate.to_owned(),
        path: path.to_owned(),
        rel: rel.to_owned(),
        source: source.to_owned(),
    }
}

#[test]
fn runtime_read_cases() {
    let cases: [(&str, fn()); 114] = [
        ("a_read_to_string_of_a_docs_path_is_a_run_time_read", || {
            let files = [runtime_src(
                "tui",
                "crates/tui/src/theme_tests.rs",
                "src/theme_tests.rs",
                "let doc = std::fs::read_to_string(\"../../docs/tui.md\").unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/tui/src/theme_tests.rs: reads ../../docs/tui.md at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_fs_read_of_a_prompt_path_is_a_run_time_read", || {
            let files = [runtime_src(
                "loop",
                "crates/loop/src/reviewer.rs",
                "src/reviewer.rs",
                "let raw = std::fs::read(\"../prompt/system.md\").unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/loop/src/reviewer.rs: reads ../prompt/system.md at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_file_open_of_a_docs_path_is_a_run_time_read", || {
            let files = [runtime_src(
                "contract",
                "crates/contract/src/lib.rs",
                "src/lib.rs",
                "let file = std::fs::File::open(\"../../docs/errors.md\").unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/contract/src/lib.rs: reads ../../docs/errors.md at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_concat_on_the_manifest_dir_is_a_run_time_read", || {
            let files = [runtime_src(
                "contract",
                "crates/contract/src/lib.rs",
                "src/lib.rs",
                "let doc = read_to_string(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../docs/ci.md\")).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/contract/src/lib.rs: reads /../docs/ci.md at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_join_in_a_manifest_file_is_a_run_time_read", || {
            let files = [runtime_src(
                "tui",
                "crates/tui/src/theme_tests.rs",
                "src/theme_tests.rs",
                "let path = read_to_string(std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../docs/tui.md\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/tui/src/theme_tests.rs: reads ../../docs/tui.md at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_manifest_rooted_join_read_is_a_run_time_read", || {
            let files = [runtime_src(
                "contract",
                "crates/contract/src/golden_tests.rs",
                "src/golden_tests.rs",
                "let src = std::fs::read_to_string(Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"crates/contract/src/golden.rs\")).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/contract/src/golden_tests.rs: reads crates/contract/src/golden.rs at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        (
            "a_read_dir_of_a_manifest_rooted_join_is_not_a_run_time_read",
            || {
                let files = [runtime_src(
                    "contract",
                    "crates/contract/src/golden_tests.rs",
                    "src/golden_tests.rs",
                    "let entries = std::fs::read_dir(Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"crates/contract/src/data\")).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        ("a_spawn_join_is_not_a_run_time_read", || {
            let files = [runtime_src(
                "contract",
                "crates/contract/src/golden_tests.rs",
                "src/golden_tests.rs",
                "let child = std::process::Command::new(\"tool\").arg(Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"crates/contract/src/golden.rs\")).spawn().unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        (
            "a_join_passed_to_a_spawn_or_a_check_is_not_a_run_time_read",
            || {
                let files = [runtime_src(
                    "contract",
                    "crates/contract/src/golden_tests.rs",
                    "src/golden_tests.rs",
                    "let exe = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"crates/contract/src/tool\");\nlet child = std::process::Command::new(\"tool\").arg(&exe).spawn().unwrap();\nlet present = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"crates/contract/src/tool\").exists();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        ("a_read_of_a_computed_path_is_not_a_run_time_read", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let doc = std::fs::read_to_string(home.join(\"docs/README.md\")).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        (
            "a_join_without_the_manifest_dir_is_not_a_run_time_read",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let path = read_to_string(home.join(\"docs/README.md\"));\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        ("a_join_onto_a_temp_dir_is_not_a_run_time_read", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/ask.rs",
                "tests/ask.rs",
                "let m = env!(\"CARGO_MANIFEST_DIR\");\nlet doc = std::fs::read_to_string(home.join(\"docs/README.md\")).unwrap();\nlet dir = read_to_string(home.join(\"docs/skills\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        ("a_join_on_a_bound_manifest_base_is_a_run_time_read", || {
            let files = [runtime_src(
                "tui",
                "crates/tui/src/theme_tests.rs",
                "src/theme_tests.rs",
                "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet doc = std::fs::read_to_string(base.join(\"../../docs/tui.md\")).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/tui/src/theme_tests.rs: reads ../../docs/tui.md at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_join_chained_two_levels_is_a_run_time_read", || {
            let files = [runtime_src(
                "tui",
                "crates/tui/src/theme_tests.rs",
                "src/theme_tests.rs",
                "let a = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet b = a.join(\"x\");\nlet doc = read_to_string(b.join(\"docs/y\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/tui/src/theme_tests.rs: reads docs/y at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_read_of_a_one_level_join_reports_its_literal", || {
            let files = [runtime_src(
                "tui",
                "crates/tui/src/theme_tests.rs",
                "src/theme_tests.rs",
                "let a = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet b = a.join(\"x\");\nlet doc = read_to_string(&b);\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/tui/src/theme_tests.rs: reads x at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_joined_name_in_a_read_is_a_run_time_read", || {
            let files = [runtime_src(
                "contract",
                "crates/contract/src/golden_tests.rs",
                "src/golden_tests.rs",
                "let src = std::fs::read_to_string(Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"golden.md\")).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/contract/src/golden_tests.rs: reads golden.md at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("junk_literals_in_a_read_are_not_a_run_time_read", || {
            let files = [runtime_src(
                "contract",
                "crates/contract/src/lib.rs",
                "src/lib.rs",
                "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet a = std::fs::read_to_string(\".\").unwrap();\nlet b = std::fs::read_to_string(base.join(\"..\")).unwrap();\nlet c = std::fs::read_to_string(base.join(\"/\")).unwrap();\nlet d = std::fs::read_to_string(base.join(\"\")).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        (
            "a_one_level_join_passed_to_a_read_is_a_run_time_read",
            || {
                let files = [runtime_src(
                    "contract",
                    "crates/contract/src/golden_tests.rs",
                    "src/golden_tests.rs",
                    "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet p = base.join(\"data.bin\");\nlet bytes = std::fs::read(&p).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/contract/src/golden_tests.rs: reads data.bin at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_shadowed_joined_name_reads_through_the_old_binding",
            || {
                let files = [runtime_src(
                    "contract",
                    "crates/contract/src/golden_tests.rs",
                    "src/golden_tests.rs",
                    "let p = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"data.bin\");\nlet p = std::fs::read(&p).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/contract/src/golden_tests.rs: reads data.bin at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_bound_name_with_a_trailing_comma_is_a_run_time_read",
            || {
                let files = [runtime_src(
                    "contract",
                    "crates/contract/src/golden_tests.rs",
                    "src/golden_tests.rs",
                    "let p = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"data.bin\");\nlet bytes = std::fs::read(&p,).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/contract/src/golden_tests.rs: reads data.bin at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_bound_name_followed_by_another_argument_is_not_a_run_time_read",
            || {
                let files = [runtime_src(
                    "contract",
                    "crates/contract/src/golden_tests.rs",
                    "src/golden_tests.rs",
                    "let p = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"data.bin\");\nlet bytes = std::fs::read(&p, extra).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        (
            "a_two_level_join_passed_to_a_read_reports_the_second_join",
            || {
                let files = [runtime_src(
                    "contract",
                    "crates/contract/src/golden_tests.rs",
                    "src/golden_tests.rs",
                    "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet p = base.join(\"data\");\nlet q = p.join(\"out.bin\");\nlet r = p;\nlet a = std::fs::read(q).unwrap();\nlet b = std::fs::read_to_string(r).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/contract/src/golden_tests.rs: reads out.bin at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_two_level_chain_ending_in_a_recording_path_is_a_run_time_read",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/ask.rs",
                    "tests/ask.rs",
                    "let root = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../..\");\nlet call = root.join(\"crates/provider/tests/recordings/file.sse\");\nlet bytes = std::fs::read(call).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/ask.rs: reads crates/provider/tests/recordings/file.sse at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "shadowing_the_manifest_base_keeps_a_two_level_join_bound",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/ask.rs",
                    "tests/ask.rs",
                    "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet mid = base.join(\"data\");\nlet q = mid.join(\"out.bin\");\nlet base = tempdir();\nlet bytes = std::fs::read(q).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/ask.rs: reads out.bin at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_manifest_rooted_join_of_an_absolute_path_is_not_a_run_time_read",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let p = std::fs::read(Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"/proc/cpuinfo\")).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        (
            "a_contained_relative_read_in_a_main_test_is_a_run_time_read",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/ask.rs",
                    "tests/ask.rs",
                    "let bytes = std::fs::read(\"../../crates/provider/tests/recordings/file.sse\").unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/ask.rs: reads ../../crates/provider/tests/recordings/file.sse at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_root_escape_and_an_absolute_path_are_not_run_time_reads",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let a = std::fs::read(\"../../../docs/secret.md\").unwrap();\nlet b = std::fs::read(\"../../../../etc/passwd\").unwrap();\nlet c = std::fs::read(\"/proc/cpuinfo\").unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        ("bare_event_names_and_urls_are_not_repository_paths", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let a = std::fs::read(\"started\").unwrap();\nlet b = std::fs::read(\"https://example.com/docs/x\").unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        (
            "a_concat_with_an_escaping_suffix_is_not_a_run_time_read",
            || {
                let files = [runtime_src(
                    "contract",
                    "crates/contract/src/lib.rs",
                    "src/lib.rs",
                    "let doc = read_to_string(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../../docs/secret.md\")).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        ("a_bare_relative_providers_read_is_a_run_time_read", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let bytes = std::fs::read(\"providers/opencode/extension.json\").unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/main/tests/release.rs: reads providers/opencode/extension.json at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        (
            "a_manifest_token_providers_read_stays_with_the_package_reader_check",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let p = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../providers/opencode\");\nlet bytes = std::fs::read(&p).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        ("a_crate_internal_providers_path_is_a_run_time_read", || {
            // Only a root `providers/` or `extensions/` path yields to the
            // package-reader check: a crate-internal segment stays a run-time read.
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let p = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"src/providers/file.bin\");\nlet bytes = std::fs::read(&p).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/main/tests/release.rs: reads src/providers/file.bin at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        (
            "a_bare_providers_dir_with_the_manifest_token_stays_with_the_package_reader_check",
            || {
                // Exactly one disjunct of the exemption holds: the resolved path is the
                // bare `providers` directory itself, so the `||` joining it to
                // `resolved == "extensions"` must stay a disjunction for the read to
                // stay exempt.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let p = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../providers\");\nlet bytes = std::fs::read(&p).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        (
            "a_providers_read_is_exempt_only_with_the_manifest_token",
            || {
                // Both sides of the `literal == "CARGO_MANIFEST_DIR"` equality: with
                // the token the root `providers/` read stays with the package-reader
                // check, without it the same read is reported.
                let files = [
                    runtime_src(
                        "main",
                        "crates/main/tests/with_token.rs",
                        "tests/with_token.rs",
                        "let m = env!(\"CARGO_MANIFEST_DIR\");\nlet bytes = std::fs::read(\"../../providers/opencode/extension.json\").unwrap();\n",
                    ),
                    runtime_src(
                        "main",
                        "crates/main/tests/release.rs",
                        "tests/release.rs",
                        "let bytes = std::fs::read(\"../../providers/opencode/extension.json\").unwrap();\n",
                    ),
                ];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/release.rs: reads ../../providers/opencode/extension.json at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        ("a_join_onto_a_non_joined_base_binds_nothing", || {
            // `tmp` never joins onto the manifest directory, so `q` binds nothing
            // and the read through `q` stays unreported.
            let files = [runtime_src(
                "contract",
                "crates/contract/src/golden_tests.rs",
                "src/golden_tests.rs",
                "let tmp = tempdir().unwrap();\nlet q = tmp.join(\"data\");\nlet bytes = std::fs::read(&q).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        (
            "a_format_with_a_runtime_value_is_not_a_run_time_read",
            || {
                // The second argument is not `env!`: the macro takes a runtime value,
                // so the read stays unreported even though the template names a file.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let runtime = value;\nlet bytes = std::fs::read(format!(\"{}/docs/x\", env!(\"CARGO_MANIFEST_DIR\"), runtime)).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        (
            "a_format_without_the_manifest_dir_is_not_a_run_time_read",
            || {
                // No literal names the manifest directory, so the template has no
                // repository root and the read stays unreported.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let bytes = std::fs::read(format!(\"{}/{}\", \"a/b\", \"c/d\")).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        (
            "a_format_plain_bare_word_suffix_is_not_a_run_time_read",
            || {
                // The template names no file and the plain suffix holds no slash:
                // a bare word is a computed value, not a repository path.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let bytes = std::fs::read(format!(\"{}{}\", env!(\"CARGO_MANIFEST_DIR\"), \"x\")).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        ("a_bound_name_filters_absolute_and_escaping_joins", || {
            // Each bound suffix fails one filter: absolute, escaping, and the
            // junk marker the containment check rejects, so no read reports.
            let files = [runtime_src(
                "contract",
                "crates/contract/src/golden_tests.rs",
                "src/golden_tests.rs",
                "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet k = base.join(\"/proc/cpuinfo\");\nlet b = std::fs::read(&k).unwrap();\nlet e = base.join(\"../../../docs/secret.md\");\nlet c = std::fs::read(&e).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        (
            "a_bound_name_with_a_marker_suffix_is_not_a_run_time_read",
            || {
                // The manifest marker is a junk suffix, not a file: the bound-name
                // filter drops it, so no read reports. Flipping either `&&` around
                // the marker check to `||` reports it, so this pins both mutants.
                let files = [runtime_src(
                    "contract",
                    "crates/contract/src/golden_tests.rs",
                    "src/golden_tests.rs",
                    "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet k = base.join(\"CARGO_MANIFEST_DIR\");\nlet b = std::fs::read(&k).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        ("a_read_dir_inside_a_read_argument_never_reports", || {
            // The directory read forces its argument out of read mode, so the
            // manifest-rooted join inside it never reports.
            let files = [runtime_src(
                "contract",
                "crates/contract/src/golden_tests.rs",
                "src/golden_tests.rs",
                "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet x = std::fs::read_to_string(std::fs::read_dir(base.join(\"data\")).unwrap()).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        ("a_concat_skips_marker_junk_and_bare_words", || {
            // Only the path-like suffix reports: the marker, the junk slash and
            // the bare word each hit one arm of the skip.
            let files = [runtime_src(
                "contract",
                "crates/contract/src/lib.rs",
                "src/lib.rs",
                "let doc = read_to_string(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/\", \"x\", \"/docs/ci.md\")).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/contract/src/lib.rs: reads /docs/ci.md at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_three_level_chain_is_a_run_time_read", || {
            // A join onto a two-level bound name still names a repository file:
            // the report names the final join's literals.
            let files = [runtime_src(
                "contract",
                "crates/contract/src/golden_tests.rs",
                "src/golden_tests.rs",
                "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet p = base.join(\"data\");\nlet q = p.join(\"sub\");\nlet bytes = std::fs::read(q.join(\"docs/out.bin\")).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/contract/src/golden_tests.rs: reads docs/out.bin at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        (
            "a_manifest_rooted_format_read_of_a_contained_path_is_a_run_time_read",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let bytes = std::fs::read(format!(\"{}/../../research/pdf-tool-results/text.pdf\", env!(\"CARGO_MANIFEST_DIR\"))).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/release.rs: reads {}/../../research/pdf-tool-results/text.pdf at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "an_escaping_or_absolute_format_suffix_is_not_a_run_time_read",
            || {
                // An escaping template and an absolute suffix never report, even when
                // the file holds the manifest token elsewhere.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let a = std::fs::read(format!(\"{}/../../../docs/x.md\", env!(\"CARGO_MANIFEST_DIR\"))).unwrap();\nlet b = std::fs::read(format!(\"{}/{}\", env!(\"CARGO_MANIFEST_DIR\"), \"/proc/docs/x\")).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        ("a_temp_dir_join_in_a_read_is_not_a_run_time_read", || {
            let files = [runtime_src(
                "contract",
                "crates/contract/src/golden_tests.rs",
                "src/golden_tests.rs",
                "let dir = tempdir().unwrap();\nlet s = std::fs::read_to_string(dir.join(\"out.txt\")).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        (
            "a_manifest_literal_joined_onto_another_base_binds_nothing",
            || {
                let files = [runtime_src(
                    "contract",
                    "crates/contract/src/golden_tests.rs",
                    "src/golden_tests.rs",
                    "let h = home.join(env!(\"CARGO_MANIFEST_DIR\"));\nlet s = std::fs::read_to_string(h.join(\"data.md\")).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        ("a_bound_temp_dir_base_is_not_a_run_time_read", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let dir = tempdir().unwrap();\nlet doc = std::fs::read_to_string(dir.join(\"docs/README.md\")).unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        ("a_let_without_the_manifest_binds_nothing", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let base = home_dir();\nlet p = read_to_string(base.join(\"docs/x\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        ("a_typed_manifest_base_is_a_run_time_read", || {
            let files = [runtime_src(
                "tui",
                "crates/tui/src/theme_tests.rs",
                "src/theme_tests.rs",
                "let base: &Path = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet doc = read_to_string(base.join(\"../../docs/tui.md\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/tui/src/theme_tests.rs: reads ../../docs/tui.md at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_mut_manifest_base_is_a_run_time_read", || {
            let files = [runtime_src(
                "tui",
                "crates/tui/src/theme_tests.rs",
                "src/theme_tests.rs",
                "let mut base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet doc = read_to_string(base.join(\"../../docs/tui.md\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/tui/src/theme_tests.rs: reads ../../docs/tui.md at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        (
            "a_manifest_base_shadowed_by_a_temp_dir_is_not_a_run_time_read",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet base = tempdir();\nlet p = read_to_string(base.join(\"docs/x\"));\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        (
            "a_temp_dir_shadowed_by_a_manifest_base_is_a_run_time_read",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let base = tempdir();\nlet base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet p = read_to_string(base.join(\"docs/x\"));\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/release.rs: reads docs/x at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        ("a_block_binding_does_not_leak_to_a_sibling_block", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "{ let base = Path::new(env!(\"CARGO_MANIFEST_DIR\")); }\nlet p = read_to_string(base.join(\"docs/x\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        ("an_outer_binding_is_visible_in_a_nested_block", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nif x { read_to_string(base.join(\"docs/x\")); }\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/main/tests/release.rs: reads docs/x at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_ref_to_a_bound_base_is_a_run_time_read", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet p = fs::read_to_string(&base.join(\"docs/a\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/main/tests/release.rs: reads docs/a at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_mut_ref_to_a_bound_base_is_a_run_time_read", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet p = read_to_string(&mut base.join(\"docs/b\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/main/tests/release.rs: reads docs/b at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_deref_of_a_bound_base_is_a_run_time_read", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet p = read_to_string(*base.join(\"docs/c\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/main/tests/release.rs: reads docs/c at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_parenthesised_bound_base_is_a_run_time_read", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet p = read_to_string((base).join(\"docs/d\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/main/tests/release.rs: reads docs/d at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        (
            "a_parenthesised_ref_to_a_bound_base_is_a_run_time_read",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet p = read_to_string((&base).join(\"docs/e\"));\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/release.rs: reads docs/e at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        ("a_rebuilt_path_on_a_bound_base_is_a_run_time_read", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet p = read_to_string(&Path::new(base).join(\"docs/f\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/main/tests/release.rs: reads docs/f at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_ref_to_a_temp_dir_is_not_a_run_time_read", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let m = env!(\"CARGO_MANIFEST_DIR\");\nlet p = read_to_string(&home.join(\"docs/a\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        ("a_mut_ref_to_a_temp_dir_is_not_a_run_time_read", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let m = env!(\"CARGO_MANIFEST_DIR\");\nlet p = read_to_string(&mut home.join(\"docs/b\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        ("a_deref_of_a_temp_dir_is_not_a_run_time_read", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let m = env!(\"CARGO_MANIFEST_DIR\");\nlet p = read_to_string(*home.join(\"docs/c\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        ("a_parenthesised_temp_dir_is_not_a_run_time_read", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let m = env!(\"CARGO_MANIFEST_DIR\");\nlet p = read_to_string((home).join(\"docs/d\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        (
            "a_parenthesised_ref_to_a_temp_dir_is_not_a_run_time_read",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let m = env!(\"CARGO_MANIFEST_DIR\");\nlet p = read_to_string((&home).join(\"docs/e\"));\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        (
            "a_rebuilt_path_on_a_temp_dir_is_not_a_run_time_read",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let m = env!(\"CARGO_MANIFEST_DIR\");\nlet p = read_to_string(Path::new(home).join(\"docs/f\"));\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        ("a_read_argument_block_does_not_leak_its_bindings", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "read_to_string({ let base = Path::new(env!(\"CARGO_MANIFEST_DIR\")); \"x\" });\nread_to_string(base.join(\"docs/x\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        ("a_concat_argument_block_does_not_leak_its_bindings", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "let c = concat!({ let base = Path::new(env!(\"CARGO_MANIFEST_DIR\")); \"x\" });\nread_to_string(base.join(\"docs/x\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        ("a_join_argument_block_does_not_leak_its_bindings", || {
            let files = [runtime_src(
                "main",
                "crates/main/tests/release.rs",
                "tests/release.rs",
                "outer.join({ let base = Path::new(env!(\"CARGO_MANIFEST_DIR\")); \"docs/x\" });\nread_to_string(base.join(\"docs/y\"));\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        ("a_contained_partial_segment_is_a_run_time_read", || {
            let files = [runtime_src(
                "contract",
                "crates/contract/src/lib.rs",
                "src/lib.rs",
                "let a = std::fs::read_to_string(\"mydocs/x.md\").unwrap();\nlet b = std::fs::read_to_string(\"docs.md\").unwrap();\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/contract/src/lib.rs: reads mydocs/x.md at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        (
            "a_concat_without_the_manifest_dir_or_the_bang_is_not_a_read",
            || {
                let files = [runtime_src(
                    "contract",
                    "crates/contract/src/lib.rs",
                    "src/lib.rs",
                    "let a = concat!(\"docs/tui.md\", \"b\");\nlet b = concat(\"docs/tui.md\");\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        ("an_xtask_command_read_is_not_a_test_read", || {
            // One level up: the manifest-relative read must stay inside the
            // repository for the containment check to report it.
            let source = "let doc = std::fs::read_to_string(\"../docs/ci.md\").unwrap();\n";
            let files = [
                runtime_src("xtask", "xtask/src/main.rs", "src/main.rs", source),
                runtime_src(
                    "xtask",
                    "xtask/src/ci_needs_tests.rs",
                    "src/ci_needs_tests.rs",
                    source,
                ),
                runtime_src("xtask", "xtask/tests/cli.rs", "tests/cli.rs", source),
            ];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "xtask/src/ci_needs_tests.rs: reads ../docs/ci.md at run time; compile it in with include_str! or include_bytes!",
                    "xtask/tests/cli.rs: reads ../docs/ci.md at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_path_in_a_comment_is_not_a_run_time_read", || {
            let files = [runtime_src(
                "tui",
                "crates/tui/src/theme_tests.rs",
                "src/theme_tests.rs",
                "// let doc = read_to_string(\"../../docs/tui.md\");\nlet x = 1;\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        (
            "an_include_str_of_the_same_path_is_not_a_run_time_read",
            || {
                let files = [runtime_src(
                    "tui",
                    "crates/tui/src/theme_tests.rs",
                    "src/theme_tests.rs",
                    "let doc = include_str!(\"../../../docs/tui.md\");\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        (
            "a_typed_let_without_a_value_does_not_bind_its_name_to_a_later_value",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let p: PathBuf;\nlet base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\np.join(\"docs/x\");\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        (
            "a_method_other_than_join_on_a_manifest_base_is_not_a_run_time_read",
            || {
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "Path::new(env!(\"CARGO_MANIFEST_DIR\")).exists_at(\"docs/x\");\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        ("no_files_give_no_run_time_reads", || {
            assert_eq!(
                runtime_read_mismatches(&[], &members_with_tools()).unwrap(),
                Vec::<String>::new()
            );
        }),
        (
            "a_file_outside_the_workspace_is_not_a_run_time_read",
            || {
                let files = [runtime_src(
                    "nope",
                    "elsewhere/src/lib.rs",
                    "src/lib.rs",
                    "let doc = std::fs::read_to_string(\"../../docs/tui.md\").unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        (
            "a_file_that_does_not_tokenise_fails_the_run_time_check",
            || {
                let files = [runtime_src(
                    "contract",
                    "crates/contract/src/lib.rs",
                    "src/lib.rs",
                    "fn broken( {\n",
                )];
                let failure = runtime_read_mismatches(&files, &members_with_tools()).unwrap_err();
                assert!(
                    failure.starts_with("crates/contract/src/lib.rs: does not tokenise as Rust: "),
                    "{failure}"
                );
            },
        ),
        (
            "an_escaping_research_join_reports_once_with_the_builds_message",
            || {
                // A helper joining the research directory without reading it is a
                // run-time read the old arms miss: no read takes the path.
                let files = [runtime_src(
                    "provider",
                    "crates/provider/tests/anthropic.rs",
                    "tests/anthropic.rs",
                    "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/provider/tests/anthropic.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_parameter_threaded_through_a_manifest_base_reports_the_bound_name",
            || {
                // The ask probe threads its parameter through a manifest-bound root:
                // the report names the bound identifier.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/ask.rs",
                    "tests/ask.rs",
                    "fn probe(path: &str) -> PathBuf {\nlet root = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../..\");\nroot.join(path)\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/ask.rs: threads root into a path at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_parameter_threaded_through_single_segment_parents_reports_the_bound_name",
            || {
                // Navigation segments joined one at a time still bind the base: the
                // checker keeps `..` for resolution and filters it only from names.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/ask.rs",
                    "tests/ask.rs",
                    "fn probe(path: &str) -> PathBuf {\nlet root = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"..\").join(\"..\");\nroot.join(path)\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/ask.rs: threads root into a path at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_parameter_on_the_bare_manifest_base_reports_the_manifest_literal",
            || {
                // A bare manifest base reports whatever member it sits in: this one
                // sits in a member directory, but the base carries no containment.
                let files = [runtime_src(
                    "contract",
                    "crates/contract/src/lib.rs",
                    "src/lib.rs",
                    "fn load(path: &str) -> String {\nstd::fs::read_to_string(Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(path)).unwrap()\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/contract/src/lib.rs: threads CARGO_MANIFEST_DIR into a path at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_bare_root_returned_from_a_helper_reports_the_builds_message",
            || {
                // A helper returning the bare repository root names the tree, but a
                // bare-root return is the confirm-settled helper gap, so the gate
                // reports it at the definition site.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/hooks_entries.rs",
                    "tests/hooks_entries.rs",
                    "fn repo_root() -> PathBuf {\nPathBuf::from(env!(\"CARGO_MANIFEST_DIR\")).join(\"../..\")\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/hooks_entries.rs: builds ../.. at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        ("a_root_bound_base_reports_its_identifier", || {
            // A base bound straight to the manifest directory with no join
            // reports the bound name: the threading arm owns bare bound bases
            // regardless of containment. Dropping the bound-name lookup, or the
            // inline chain to a non-empty one, silences it, so this pins those
            // mutants.
            let files = [runtime_src(
                "main",
                "crates/main/tests/ask.rs",
                "tests/ask.rs",
                "fn load(path: &str) -> String {\nlet m = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nstd::fs::read_to_string(m.join(path)).unwrap()\n}\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/main/tests/ask.rs: threads m into a path at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        (
            "a_manifest_rooted_inline_parent_reports_the_manifest_literal",
            || {
                // A single `..` joined inline keeps no segment: the chain stays
                // empty and the bare inline base reports. Collecting the `..`
                // silences it, so this pins that mutant.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/ask.rs",
                    "tests/ask.rs",
                    "fn load(path: &str) -> String {\nstd::fs::read_to_string(Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"..\").join(path)).unwrap()\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/ask.rs: threads CARGO_MANIFEST_DIR into a path at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        ("a_non_write_call_does_not_mute_a_manifest_path", || {
            // Only `write` and `create` consume a path: a manifest-bound path
            // passed to any other call keeps its escaping report. Treating every
            // call as a write mutes it, so this pins that mutant.
            let files = [runtime_src(
                "main",
                "crates/main/tests/ask.rs",
                "tests/ask.rs",
                "fn f() {\nlet p = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research/x.json\");\nlog(p);\n}\n",
            )];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/main/tests/ask.rs: builds ../../research/x.json at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_create_call_mutes_its_first_argument", || {
            // `create` consumes its path like `write` does: a manifest-bound
            // path created and never read stays silent, while the paired control
            // file reports. Dropping `create` from the guard reports the bless
            // path too, so this pins that mutant.
            let files = [
                runtime_src(
                    "main",
                    "crates/main/src/command_reference_tests.rs",
                    "src/command_reference_tests.rs",
                    "fn save() {\nlet path = PathBuf::from(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../docs/user/commands.md\");\nstd::fs::File::create(&path).unwrap();\n}\n",
                ),
                runtime_src(
                    "provider",
                    "crates/provider/tests/control.rs",
                    "tests/control.rs",
                    "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                ),
            ];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_bare_join_on_an_unknown_base_reports_nothing", || {
            // A `..` chain on a name bound to nothing manifest-rooted is not a
            // bare root: with no base, no bare chain and no literals the
            // definition-site hook stays silent, while the paired control file
            // reports. Loosening any of the three conditions reports it, so
            // this pins those mutants.
            let files = [
                runtime_src(
                    "contract",
                    "crates/contract/src/golden_tests.rs",
                    "src/golden_tests.rs",
                    "fn r() -> PathBuf {\nfoo.join(\"../..\")\n}\n",
                ),
                runtime_src(
                    "provider",
                    "crates/provider/tests/control.rs",
                    "tests/control.rs",
                    "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                ),
            ];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        (
            "an_explicit_tail_return_without_a_semicolon_reports_the_bare_root",
            || {
                // A trailing `return` without its semicolon is the body's value: the
                // hook pushes the tail whole, since a leading `return` never joins
                // the manifest-rooted receiver, and the bare root still reports.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/hooks_entries.rs",
                    "tests/hooks_entries.rs",
                    "fn r() -> PathBuf {\nreturn PathBuf::from(env!(\"CARGO_MANIFEST_DIR\")).join(\"../..\")\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/hooks_entries.rs: builds ../.. at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        ("a_format_without_the_manifest_dir_reports_nothing", || {
            // A format template with no manifest token is not manifest-rooted:
            // the probe arm needs the marker, while the paired control file
            // reports. Accepting any non-marker literal as the marker reports
            // it, so this pins that mutant.
            let files = [
                runtime_src(
                    "main",
                    "crates/main/tests/ask.rs",
                    "tests/ask.rs",
                    "fn f(x: &str) {\nformat!(\"{}/../../research/x.json\", env!(\"OTHER\"));\n}\n",
                ),
                runtime_src(
                    "provider",
                    "crates/provider/tests/control.rs",
                    "tests/control.rs",
                    "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                ),
            ];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        (
            "a_manifest_rooted_format_with_a_plain_path_suffix_reports_it",
            || {
                // A plain path suffix beside the manifest marker resolves as
                // written: the probe arm reports the static outside part. Skipping
                // path-like suffixes silences it, so this pins that mutant.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/ask.rs",
                    "tests/ask.rs",
                    "fn f() {\nformat!(\"{}/{}\", env!(\"CARGO_MANIFEST_DIR\"), \"../../research/x.json\");\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/ask.rs: builds ../../research/x.json at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        ("an_absolute_inline_base_reports_nothing", || {
            // An absolute segment replaces the receiver: the inline base is not
            // manifest-rooted, so the threading arm stays silent while the
            // paired control file reports.
            let files = [
                runtime_src(
                    "main",
                    "crates/main/tests/ask.rs",
                    "tests/ask.rs",
                    "fn load(path: &str) -> String {\nstd::fs::read_to_string(Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"/abs\").join(path)).unwrap()\n}\n",
                ),
                runtime_src(
                    "provider",
                    "crates/provider/tests/control.rs",
                    "tests/control.rs",
                    "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                ),
            ];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        (
            "a_nested_block_returning_the_bare_root_reports_nothing",
            || {
                // The definition-site hook scans the function body, not nested
                // blocks: a bare root built inside a nested block is no helper
                // contract, so it stays silent while the paired control file
                // reports. Hooking every group reports it, so this pins that mutant.
                let files = [
                    runtime_src(
                        "contract",
                        "crates/contract/src/golden_tests.rs",
                        "src/golden_tests.rs",
                        "fn f() {\n{ PathBuf::from(env!(\"CARGO_MANIFEST_DIR\")).join(\"../..\") }\n}\n",
                    ),
                    runtime_src(
                        "provider",
                        "crates/provider/tests/control.rs",
                        "tests/control.rs",
                        "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                    ),
                ];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_manifest_join_consumed_by_a_read_reports_once_with_the_reads_message",
            || {
                // The new escaping arm sees the bound research directory, but the
                // read already reports the same file through the old arm, so the
                // post-pass drops the new entry and the old message stands alone.
                let files = [runtime_src(
                    "provider",
                    "crates/provider/tests/responses.rs",
                    "tests/responses.rs",
                    "fn load() -> String {\nlet base = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\");\nstd::fs::read_to_string(base.join(\"probe.json\")).unwrap()\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/provider/tests/responses.rs: reads probe.json at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_two_level_chain_reaching_a_read_reports_once_with_the_reads_message",
            || {
                // The deeper chain reaches the read through two lets: the old arm
                // reports the final literals, so the new arm's bound-directory entry
                // drops and the old message stands alone.
                let files = [runtime_src(
                    "provider",
                    "crates/provider/tests/responses.rs",
                    "tests/responses.rs",
                    "fn load() -> String {\nlet a = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../docs\");\nlet b = a.join(\"page.md\");\nstd::fs::read_to_string(&b).unwrap()\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/provider/tests/responses.rs: reads page.md at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_same_named_write_in_another_function_leaves_a_read_reported",
            || {
                // The write-consumed mute is scoped to its enclosing function: the
                // read in the other function still reports.
                let files = [runtime_src(
                    "provider",
                    "crates/provider/tests/anthropic.rs",
                    "tests/anthropic.rs",
                    "fn a() -> String {\nlet p = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research/x.json\");\nstd::fs::read_to_string(&p).unwrap()\n}\nfn b() {\nlet p = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research/y.json\");\nstd::fs::write(&p, \"x\").unwrap();\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/provider/tests/anthropic.rs: reads ../../research/x.json at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_written_manifest_base_mentioned_elsewhere_stays_reported",
            || {
                // The mute needs no other mention: a manifest base written and then
                // read in the same function keeps its read report.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/ask.rs",
                    "tests/ask.rs",
                    "fn f() {\nlet root = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nstd::fs::write(root.join(\"out.txt\"), \"x\").unwrap();\nlet text = std::fs::read_to_string(root.join(\"../../research/x.json\")).unwrap();\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/ask.rs: reads ../../research/x.json at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_manifest_rooted_format_outside_a_read_reports_the_builds_message",
            || {
                // The picture child stages its input through a manifest-rooted
                // format outside any read: the old format arm only fires in read
                // arguments, so the new arm reports the suffix.
                let files = [runtime_src(
                    "picture",
                    "crates/picture/tests/image_child.rs",
                    "tests/image_child.rs",
                    "fn stage(dir: &Path) {\nlet input = dir.join(\"in.pdf\");\nstd::fs::copy(format!(\"{}/../../research/pdf-tool-results/text.pdf\", env!(\"CARGO_MANIFEST_DIR\")), &input).unwrap();\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/picture/tests/image_child.rs: builds /../../research/pdf-tool-results/text.pdf at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "an_in_crate_join_chain_with_a_parameter_stays_unreported",
            || {
                // Threading through a join-chain-bound base reports only outside
                // every member: this chain stays in its own crate.
                // The paired control file reports, so the test fails when the checker never runs.
                let files = [
                    runtime_src(
                        "main",
                        "crates/main/tests/ask.rs",
                        "tests/ask.rs",
                        "fn helper(name: &str) -> PathBuf {\nlet base = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"tests\");\nbase.join(name)\n}\n",
                    ),
                    runtime_src(
                        "provider",
                        "crates/provider/tests/control.rs",
                        "tests/control.rs",
                        "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                    ),
                ];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "a_packages_variable_join_stays_with_the_package_reader_check",
            || {
                // A variable join onto a packages base yields to the package-reader
                // check, like the inline allowance joins already do.
                // The paired control file reports, so the test fails when the checker never runs.
                let files = [
                    runtime_src(
                        "main",
                        "crates/main/tests/models.rs",
                        "tests/models.rs",
                        "fn package_file(name: &str) -> PathBuf {\nlet packages = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../providers\");\npackages.join(name)\n}\n",
                    ),
                    runtime_src(
                        "provider",
                        "crates/provider/tests/control.rs",
                        "tests/control.rs",
                        "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                    ),
                ];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        (
            "an_inline_package_chain_with_a_parameter_stays_exempt",
            || {
                // The full inline chain, receivers included, yields to packages, so
                // the models-dev committed join stays with the package-reader check.
                // The paired control file reports, so the test fails when the checker never runs.
                let files = [
                    runtime_src(
                        "xtask",
                        "xtask/tests/models_dev.rs",
                        "tests/models_dev.rs",
                        "fn committed(path: &str) -> String {\nlet manifest = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet file = manifest.join(\"../providers\").join(path);\nstd::fs::read_to_string(&file).unwrap()\n}\n",
                    ),
                    runtime_src(
                        "provider",
                        "crates/provider/tests/control.rs",
                        "tests/control.rs",
                        "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                    ),
                ];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        ("a_scripts_join_stays_an_executable_fixture", || {
            // A manifest-rooted chain resolving under scripts names a legitimate
            // executable fixture, so the gate leaves it alone.
            // The paired control file reports, so the test fails when the checker never runs.
            let files = [
                runtime_src(
                    "main",
                    "crates/main/tests/install_script.rs",
                    "tests/install_script.rs",
                    "fn script() -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../scripts/install.sh\")\n}\n",
                ),
                runtime_src(
                    "provider",
                    "crates/provider/tests/control.rs",
                    "tests/control.rs",
                    "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                ),
            ];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        (
            "an_include_macro_interior_is_built_outside_any_include",
            || {
                // A manifest-rooted join inside an include macro is built outside an
                // include macro in name only: the gate never reports include
                // interiors.
                // The paired control file reports, so the test fails when the checker never runs.
                let files = [
                    runtime_src(
                        "tui",
                        "crates/tui/src/theme_tests.rs",
                        "src/theme_tests.rs",
                        "fn doc() -> &'static str {\ninclude_str!(Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../docs/x.md\").as_str())\n}\n",
                    ),
                    runtime_src(
                        "provider",
                        "crates/provider/tests/control.rs",
                        "tests/control.rs",
                        "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                    ),
                ];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        ("a_write_only_bless_path_stays_unreported", || {
            // The command-reference bless write produces its committed file, so
            // the write-consumed path is muted: no read can compile in an output.
            // The paired control file reports, so the test fails when the checker never runs.
            let files = [
                runtime_src(
                    "main",
                    "crates/main/src/command_reference_tests.rs",
                    "src/command_reference_tests.rs",
                    "fn save(actual: &str) {\nlet path = PathBuf::from(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../docs/user/commands.md\");\nstd::fs::write(&path, actual).unwrap();\n}\n",
                ),
                runtime_src(
                    "provider",
                    "crates/provider/tests/control.rs",
                    "tests/control.rs",
                    "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                ),
            ];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_manifest_literal_without_a_join_is_not_a_path", || {
            // The manifest literal on its own names no file: only a join, concat
            // or format onto it builds a path.
            // The paired control file reports, so the test fails when the checker never runs.
            let files = [
                runtime_src(
                    "contract",
                    "crates/contract/src/lib.rs",
                    "src/lib.rs",
                    "fn tag() -> bool {\nlet dir: &str = env!(\"CARGO_MANIFEST_DIR\");\ndir.contains(\"crates\")\n}\n",
                ),
                runtime_src(
                    "provider",
                    "crates/provider/tests/control.rs",
                    "tests/control.rs",
                    "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                ),
            ];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("an_exact_root_passed_to_a_pack_stays_a_tree_name", || {
            // A manifest-rooted chain resolving exactly to the repository root
            // names the tree a pack call walks, not a file, so it stays
            // unreported unless a helper returns it.
            // The paired control file reports, so the test fails when the checker never runs.
            let files = [
                runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "fn pack() -> PathBuf {\nlet root = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../..\");\nrun_pack(&root)\n}\n",
                ),
                runtime_src(
                    "provider",
                    "crates/provider/tests/control.rs",
                    "tests/control.rs",
                    "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                ),
            ];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        ("a_two_level_in_crate_chain_stays_unreported", || {
            // A two-level bound chain resolving inside its own crate is no
            // run-time read of a shared file.
            // The paired control file reports, so the test fails when the checker never runs.
            let files = [
                runtime_src(
                    "main",
                    "crates/main/tests/install_script.rs",
                    "tests/install_script.rs",
                    "fn f() -> PathBuf {\nlet a = Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"tests\");\nlet b = a.join(\"install_fixture\");\nb\n}\n",
                ),
                runtime_src(
                    "provider",
                    "crates/provider/tests/control.rs",
                    "tests/control.rs",
                    "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                ),
            ];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
        (
            "a_typed_let_without_a_value_leaves_its_name_unbound_for_a_later_read",
            || {
                // `let p: PathBuf;` binds nothing: the `;` arm ends the annotation
                // scan, so the later manifest base never reaches `p` and the read
                // through `p.join(...)` stays unreported. Without that arm the scan
                // runs on into the next `let` and binds `p` to the manifest base, so
                // this pins that mutant.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let p: PathBuf;\nlet base = Path::new(env!(\"CARGO_MANIFEST_DIR\"));\nlet doc = std::fs::read_to_string(p.join(\"docs/x\")).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        (
            "a_manifest_expression_before_a_boundary_is_not_the_receiver_of_a_later_join",
            || {
                // `;` ends the receiver: the `x.join(...)` after it builds on `x`
                // alone, which binds nothing, so the escaping suffix stays
                // unreported. With the receiver leaking across the boundary the
                // manifest literal roots the join and the suffix reports, so this
                // pins the `walk` guard mutant and the `is_receiver_boundary` mutant.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "fn f() {\nPath::new(env!(\"CARGO_MANIFEST_DIR\"));\nx.join(\"../../research/x.json\");\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        (
            "a_leading_slash_before_dotdot_in_a_concat_suffix_stays_exempt",
            || {
                // A leading `/` adds no segment: `/../../providers/x` from
                // `crates/main` resolves to the root `providers/` path, which yields
                // to the package-reader check. Popping the pushed empty segment
                // instead resolves under `crates/`, so this pins that mutant.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "let doc = read_to_string(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../providers/x\")).unwrap();\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    Vec::<String>::new()
                );
            },
        ),
        (
            "a_joined_name_before_the_manifest_literal_is_not_an_inline_segment",
            || {
                // Only literals after the manifest literal count: `docs/pre.md`
                // sits before it, so the chain stays empty and the escaping suffix
                // resolves outside the members and reports. Collecting it moves the
                // resolution back under `crates/main`, silencing the report, so this
                // pins that mutant.
                let files = [runtime_src(
                    "main",
                    "crates/main/tests/release.rs",
                    "tests/release.rs",
                    "fn f() {\nPath::new(\"docs/pre.md\").join(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research/x.json\");\n}\n",
                )];
                assert_eq!(
                    runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                    [
                        "crates/main/tests/release.rs: builds ../../research/x.json at run time; compile it in with include_str! or include_bytes!"
                    ]
                );
            },
        ),
        ("a_helper_joining_a_parameter_base_stays_unreported", || {
            // The gate cannot see through a parameter base: a helper joining onto
            // a base it never binds is outside the check.
            // The paired control file reports, so the test fails when the checker never runs.
            let files = [
                runtime_src(
                    "main",
                    "crates/main/tests/ask.rs",
                    "tests/ask.rs",
                    "fn helper(base: &Path, name: &str) -> PathBuf {\nbase.join(name)\n}\n",
                ),
                runtime_src(
                    "provider",
                    "crates/provider/tests/control.rs",
                    "tests/control.rs",
                    "fn research(path: &str) -> PathBuf {\nPath::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../research\").join(path)\n}\n",
                ),
            ];
            assert_eq!(
                runtime_read_mismatches(&files, &members_with_tools()).unwrap(),
                [
                    "crates/provider/tests/control.rs: builds ../../research at run time; compile it in with include_str! or include_bytes!"
                ]
            );
        }),
    ];

    for (name, run) in cases {
        let result = std::panic::catch_unwind(run);
        if let Err(payload) = result {
            let message = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("non-string panic");
            panic!("case {name} failed: {message}");
        }
    }
}

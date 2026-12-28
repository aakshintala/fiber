use super::*;
use fakes::TempDir;

const SOURCE: &str = "docs/source.md";

const TARGET: &str = "# Target

## The gate

## `unsafe`

```
## Not a heading
```
";

fn check(source: &str) -> Vec<String> {
    let dir = TempDir::new("xtask-docs");
    dir.write("docs/target.md", TARGET);
    dir.write(SOURCE, source);
    dir.write("scripts/.keep", "");
    check_file(dir.path(), SOURCE, &mut DocCache::default()).unwrap()
}

#[test]
fn target_indexes_are_shared_across_source_files() {
    let dir = TempDir::new("xtask-doc-cache");
    dir.write("docs/target.md", TARGET);
    dir.write(
        SOURCE,
        "[link](target.md#the-gate) (`target.md`, \"The gate\")",
    );
    dir.write(
        "docs/other.md",
        "[link](target.md#missing) (`target.md`, \"Missing\")",
    );
    let mut cache = DocCache::default();
    assert!(
        check_file(dir.path(), SOURCE, &mut cache)
            .unwrap()
            .is_empty()
    );
    let failures = check_file(dir.path(), "docs/other.md", &mut cache).unwrap();
    assert_eq!(failures.len(), 2);
    assert_eq!(cache.targets.len(), 1);
}

#[test]
fn links_citations_and_paths_that_resolve_pass() {
    let source =
        "[t](target.md#the-gate) [u](target.md#unsafe) [s](#top) [x](https://example.com/nope)
[up](../docs/target.md) [dot](./target.md \"title\")
(`docs/target.md`, \"The gate\") (`target.md`, \"`unsafe`\")
`scripts/` `docs/<area>.md` `docs/*.md` `docs/a b`
[ref][r] [Collapsed][] [also ref][R]

[r]: target.md#the-gate
[collapsed]: <target.md>
# Top
";
    assert_eq!(check(source), Vec::<String>::new());
}

#[test]
fn a_link_to_a_missing_file_or_anchor_fails() {
    assert_eq!(
        check("[a](missing.md) [b](target.md#nope) [c](#nope)\n"),
        [
            format!("{SOURCE}:1: link to missing.md: no such file"),
            format!("{SOURCE}:1: link to target.md#nope: no such anchor"),
            format!("{SOURCE}:1: link to #nope: no such anchor"),
        ]
    );
}

#[test]
fn a_reference_link_to_a_missing_file_or_anchor_fails() {
    let source = "See [a][gone] and [b][bad-anchor].\n\n[gone]: missing.md\n  [bad-anchor]: target.md#nope\n";
    assert_eq!(
        check(source),
        [
            format!("{SOURCE}:3: link to missing.md: no such file"),
            format!("{SOURCE}:4: link to target.md#nope: no such anchor"),
        ]
    );
}

#[test]
fn a_definition_whose_target_is_on_the_next_line_is_checked() {
    let source = "A [shortcut] and a [collapsed][].\n\n[shortcut]:\n  missing.md\n[collapsed]:\ntarget.md#nope\n[fine]:\n   target.md#the-gate \"title\"\n";
    assert_eq!(
        check(source),
        [
            format!("{SOURCE}:3: link to missing.md: no such file"),
            format!("{SOURCE}:5: link to target.md#nope: no such anchor"),
        ]
    );
}

#[test]
fn a_definition_with_no_target_is_not_a_link() {
    assert_eq!(check("[x]:\n\n[x]:"), Vec::<String>::new());
}

#[test]
fn a_reference_with_no_definition_fails() {
    assert_eq!(
        check("[a][nowhere] and [Else][]\n"),
        [
            format!("{SOURCE}:1: reference [nowhere]: no definition"),
            format!("{SOURCE}:1: reference [else]: no definition")
        ]
    );
}

#[test]
fn brackets_that_are_not_a_reference_are_ignored() {
    assert_eq!(
        check("x][[y] [z][ ] [shortcut]\n\n[z]: target.md\n"),
        Vec::<String>::new()
    );
}

#[test]
fn a_reference_label_may_break_across_lines() {
    assert_eq!(
        check("[a][b\nc] [d][e\nf]\n\n[e f]: target.md\n"),
        [format!("{SOURCE}:1: reference [b c]: no definition")]
    );
}

#[test]
fn a_code_span_that_is_not_a_markdown_file_is_not_a_citation() {
    assert_eq!(
        check("`not md`, \"The gate\" and `a b.md`, \"x\"\n"),
        Vec::<String>::new()
    );
}

#[test]
fn a_citation_of_a_missing_heading_fails_even_across_lines() {
    let source =
        "Intro\n(`docs/target.md`,\n\"The\nold gate\")\n(`docs/target.md`, \"Not a heading\")\n";
    assert_eq!(
        check(source),
        [
            format!("{SOURCE}:2: citation of docs/target.md, \"The old gate\": no such heading"),
            format!("{SOURCE}:5: citation of docs/target.md, \"Not a heading\": no such heading"),
        ]
    );
}

#[test]
fn a_citation_of_a_missing_file_fails() {
    assert_eq!(
        check("(`docs/gone.md`, \"The gate\")\n"),
        [
            format!("{SOURCE}:1: citation of docs/gone.md: no such file"),
            format!("{SOURCE}:1: path docs/gone.md: does not exist"),
        ]
    );
}

#[test]
fn a_file_name_without_a_quoted_heading_is_not_a_citation() {
    assert_eq!(
        check("`gone.md`, then \"The gate\" and `gone.md`,\"x\" and `gone.md` \"x\"\n"),
        Vec::<String>::new()
    );
}

#[test]
fn a_backticked_path_that_does_not_exist_fails() {
    assert_eq!(
        check("`not a path` `scripts/check`\n"),
        [format!("{SOURCE}:1: path scripts/check: does not exist")]
    );
}

#[test]
fn fenced_code_is_ignored() {
    assert_eq!(
        check("```\n[a](missing.md) `scripts/nope`\n```\n~~~\n[b][none]\n~~~\n"),
        Vec::<String>::new()
    );
}

#[test]
fn anchors_follow_github() {
    assert_eq!(
        slug("Tests and development tools"),
        "tests-and-development-tools"
    );
    assert_eq!(slug("`unsafe`"), "unsafe");
    assert_eq!(slug("What a panic leaves"), "what-a-panic-leaves");
    assert_eq!(slug("snake_case, and-dashes"), "snake_case-and-dashes");
    let found: Vec<String> = anchors("# A\n## A\n### A ##\n").into_iter().collect();
    assert_eq!(found, ["a", "a-1", "a-2"]);
}

#[test]
fn headings_need_a_space_and_at_most_six_hashes() {
    assert_eq!(
        headings("#Not\n####### Not\n###### Six\n#\tTab\n"),
        ["Six", "Tab"]
    );
}

#[test]
fn the_checked_files_are_docs_and_the_root_guides() {
    let dir = TempDir::new("xtask-files");
    dir.write("docs/b.md", "");
    dir.write("docs/adr/a.md", "");
    dir.write("docs/notes.txt", "");
    dir.write("README.md", "");
    dir.write("research/x.md", "");
    assert_eq!(
        checked_files(dir.path()).unwrap(),
        ["docs/adr/a.md", "docs/b.md", "README.md"]
    );
}

#[test]
fn heading_ids_follow_document_order_with_github_dedup() {
    assert_eq!(
        heading_ids("# Two Words\n## Two Words\n### Two Words\n"),
        ["two-words", "two-words-1", "two-words-2"]
    );
    assert_eq!(heading_ids("# A\n# B\n# A\n"), ["a", "b", "a-1"]);
}

#[test]
fn anchors_collects_heading_ids() {
    let markdown = "# A\n## A\n### B\n";
    let ordered = heading_ids(markdown);
    let collected: Vec<String> = anchors(markdown).into_iter().collect();
    assert_eq!(ordered.len(), collected.len());
    for id in &ordered {
        assert!(collected.contains(id), "{id} is collected");
    }
}

#[test]
fn heading_failure_names_a_missing_file_or_heading() {
    assert_eq!(
        heading_failure("docs/x.md", "H", None),
        Some("citation of docs/x.md: no such file".to_owned())
    );
    assert_eq!(
        heading_failure("docs/x.md", "H", Some(&["A".to_owned()])),
        Some("citation of docs/x.md, \"H\": no such heading".to_owned())
    );
    assert_eq!(
        heading_failure("docs/x.md", "H", Some(&["H".to_owned()])),
        None
    );
}

#[test]
fn heading_index_names_the_heading_at_or_above_each_line() {
    let index = heading_index("intro\n# A\n\ntext\n## B\nmore\n");
    assert_eq!(index.above(1), None);
    assert_eq!(index.above(2), Some("A"));
    assert_eq!(index.above(3), Some("A"));
    assert_eq!(index.above(4), Some("A"));
    assert_eq!(index.above(5), Some("B"));
    assert_eq!(index.above(6), Some("B"));
    assert_eq!(index.above(99), Some("B"));
    let target = heading_index(TARGET);
    assert_eq!(target.above(8), Some("`unsafe`"));
}

#[test]
fn heading_index_names_match_headings() {
    for markdown in ["intro\n# A\n\ntext\n## B\nmore\n", TARGET] {
        assert_eq!(heading_index(markdown).names(), &headings(markdown));
    }
}

#[test]
fn cited_heading_returns_the_heading_and_its_length() {
    assert_eq!(
        cited_heading(", \"A  b\" tail"),
        Some(("A b".to_owned(), 8))
    );
    assert_eq!(cited_heading(", \"no end"), None);
}

//! Tests for skill discovery, shadowing, the listing and the
//! `skills_large` check, over places built in a temporary directory.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code; a failure is the test's"
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use contract::ErrorCode;
use contract::events::{CommandInfo, SkillListed, SkillSource, group_notices, grouped_lead};
use contract::shapes::ContentPart;
use fakes::clock::FakeClock;
use fakes::{Deadline, MUST_SUCCEED_WITHIN};

use super::{
    Cache, Found, commands, discover, discover_cached, entry, expand, ignored_entry_names, listing,
    personal_source_paths, size_notice, split_command,
};
use crate::prompt::PromptInputs;

/// A temporary tree: `top` is the repository's top level, `home` is
/// Fiber home, `person` the person's home.
struct Tree {
    _held: fakes::TempDir,
    root: PathBuf,
}

impl Tree {
    fn new() -> Self {
        let held = fakes::TempDir::new("fiber-skills");
        let root = held.path().canonicalize().unwrap();
        for dir in ["top", "home", "person"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        Self { _held: held, root }
    }

    fn top(&self) -> PathBuf {
        self.root.join("top")
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn person(&self) -> PathBuf {
        self.root.join("person")
    }

    fn inputs(&self) -> PromptInputs {
        let clock: Arc<dyn contract::clock::Clock> = FakeClock::new();
        let mut inputs = PromptInputs::new(
            self.home(),
            "/bin/sh".into(),
            self.root.join("events.jsonl").display().to_string(),
            clock,
            fakes::CONTEXT_WINDOW,
        );
        inputs.fiber_home_skills = Some(self.home().join("skills"));
        inputs.agents_home = Some(self.person());
        inputs
    }

    fn discover(&self) -> super::Discovered {
        discover(&self.inputs(), &self.top())
    }
}

/// Writes `<place>/<entry>/SKILL.md` with `name` and `description`, and
/// returns its path.
fn skill(place: &Path, entry: &str, name: &str, description: &str) -> PathBuf {
    write(
        place,
        entry,
        &format!("---\nname: {name}\ndescription: {description}\n---\nBody.\n"),
    )
}

fn write(place: &Path, entry: &str, text: &str) -> PathBuf {
    let dir = place.join(entry);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("SKILL.md");
    std::fs::write(&path, text).unwrap();
    path
}

fn names(found: &super::Discovered) -> Vec<&str> {
    found
        .skills
        .iter()
        .map(|found| found.listed.name.as_str())
        .collect()
}

fn messages(found: &super::Discovered) -> Vec<(ErrorCode, String)> {
    found
        .notices
        .iter()
        .map(|notice| (notice.code.clone(), notice.message.clone()))
        .collect()
}

fn path_of(found: &super::Discovered, name: &str) -> String {
    found
        .skills
        .iter()
        .find(|found| found.listed.name == name)
        .unwrap()
        .listed
        .path
        .clone()
}

#[test]
fn every_place_in_the_table_is_read() {
    // Source precedence: `docs/system-prompt.md`, "Skills".
    let tree = Tree::new();
    let top = tree.top();
    let repo = skill(&top.join(".agents/skills"), "repo", "repo", "d");
    let personal = skill(
        &tree.person().join(".agents/skills"),
        "personal",
        "personal",
        "d",
    );
    let extension = tree.root.join("ext/acme");
    let ext_skill = skill(&extension.join("skills"), "skill", "ext-skill", "d");
    let ext_prompt = skill(&extension.join("prompts"), "prompt", "ext-prompt", "d");
    let builtin = skill(&tree.home().join("docs/skills"), "builtin", "builtin", "d");
    let mut inputs = tree.inputs();
    inputs.extension_dirs = vec![("acme".into(), extension)];
    let found = discover(&inputs, &top);
    assert!(found.notices.is_empty(), "{:?}", messages(&found));
    let got: Vec<(String, String, SkillSource)> = found
        .skills
        .into_iter()
        .map(|found| (found.listed.name, found.listed.path, found.listed.source))
        .collect();
    let want =
        |name: &str, path: &Path, source| (name.to_owned(), path.display().to_string(), source);
    assert_eq!(
        got,
        [
            want("repo", &repo, SkillSource::Repository),
            want("personal", &personal, SkillSource::Personal),
            want("ext-skill", &ext_skill, SkillSource::Extension),
            want("ext-prompt", &ext_prompt, SkillSource::Extension),
            want("builtin", &builtin, SkillSource::Builtin),
        ]
    );
}

#[test]
fn skills_in_legacy_places_are_not_discovered_or_shadowed() {
    // Active places and their precedence: `docs/system-prompt.md`, "Skills".
    let tree = Tree::new();
    let top = tree.top();
    skill(&top.join(".fiber/skills"), "old-repo", "repo", "legacy");
    let repo = skill(&top.join(".agents/skills"), "repo", "repo", "current");
    skill(
        &tree.home().join("skills"),
        "old-personal",
        "personal",
        "legacy",
    );
    let personal = skill(
        &tree.person().join(".agents/skills"),
        "personal",
        "personal",
        "current",
    );

    let found = discover(&tree.inputs(), &top);

    assert_eq!(names(&found), ["repo", "personal"]);
    assert_eq!(path_of(&found, "repo"), repo.display().to_string());
    assert_eq!(path_of(&found, "personal"), personal.display().to_string());
    assert!(
        found
            .notices
            .iter()
            .all(|notice| notice.code != ErrorCode::SkillShadowed),
        "legacy places must not shadow current places: {:?}",
        messages(&found)
    );
}

#[test]
fn repository_legacy_skill_notice_names_its_path_and_move_target() {
    // Dropped-place notices: `docs/system-prompt.md`, "Skills"; one per code:
    // `docs/errors.md`, "Registry".
    let tree = Tree::new();
    let legacy = skill(&tree.top().join(".fiber/skills"), "old", "old", "d");
    let found = tree.discover();

    assert!(found.skills.is_empty());
    assert_eq!(
        messages(&found),
        [(
            ErrorCode::SkillDirIgnored,
            format!(
                "Skill directory {} is no longer read; move it to {}.",
                legacy.parent().unwrap().display(),
                tree.top().join(".agents/skills/old").display()
            )
        )]
    );
}

#[test]
fn personal_legacy_skill_notice_names_its_path_and_move_target() {
    // Dropped-place notices: `docs/system-prompt.md`, "Skills"; one per code:
    // `docs/errors.md`, "Registry".
    let tree = Tree::new();
    let legacy = skill(&tree.home().join("skills"), "old", "old", "d");
    let found = tree.discover();

    assert!(found.skills.is_empty());
    assert_eq!(
        messages(&found),
        [(
            ErrorCode::SkillDirIgnored,
            format!(
                "Skill directory {} is no longer read; move it to {}.",
                legacy.parent().unwrap().display(),
                tree.person().join(".agents/skills/old").display()
            )
        )]
    );
}

#[test]
fn ignored_legacy_skill_notices_group_with_each_path_and_destination() {
    // Grouping and one notice per code: `docs/errors.md`, "Registry";
    // dropped-place notices: `docs/system-prompt.md`, "Skills".
    let tree = Tree::new();
    let repo = skill(&tree.top().join(".fiber/skills"), "old-repo", "repo", "d");
    let personal = skill(&tree.home().join("skills"), "old-personal", "personal", "d");
    let found = tree.discover();

    assert!(found.skills.is_empty());
    let grouped = group_notices(found.notices, grouped_lead);
    assert_eq!(grouped.len(), 1);
    assert_eq!(grouped[0].code, ErrorCode::SkillDirIgnored);
    let message = &grouped[0].message;
    assert!(
        message.starts_with("2 skill directories are no longer read:"),
        "{message}"
    );
    for (path, target) in [
        (
            repo.parent().unwrap(),
            tree.top().join(".agents/skills/old-repo"),
        ),
        (
            personal.parent().unwrap(),
            tree.person().join(".agents/skills/old-personal"),
        ),
    ] {
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains(&target.display().to_string()), "{message}");
    }
}

#[test]
fn an_ignored_directory_without_skill_md_has_no_notice() {
    // Only directories with `SKILL.md` are noticed: `docs/system-prompt.md`, "Skills".
    let tree = Tree::new();
    let directory = tree.top().join(".fiber/skills/old");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("README.md"), "not a skill").unwrap();
    let not_a_file = tree.top().join(".fiber/skills/not-a-file");
    std::fs::create_dir_all(not_a_file.join("SKILL.md")).unwrap();
    std::fs::write(tree.top().join(".fiber/skills/plain"), "not a directory").unwrap();
    std::os::unix::fs::symlink(
        tree.root.join("missing"),
        tree.top().join(".fiber/skills/broken"),
    )
    .unwrap();

    let found = tree.discover();

    assert!(found.skills.is_empty());
    assert!(found.notices.is_empty(), "{:?}", messages(&found));
}

#[test]
fn a_legacy_path_already_loaded_from_a_personal_home_is_not_noticed() {
    // A canonical place is read once: `docs/system-prompt.md`, "Skills".
    let tree = Tree::new();
    let top = tree.top();
    let current = skill(&top.join(".agents/skills"), "current", "current", "d");
    let legacy_place = top.join(".fiber/skills");
    std::fs::create_dir_all(&legacy_place).unwrap();
    std::os::unix::fs::symlink(
        current.parent().unwrap(),
        legacy_place.join("same-directory"),
    )
    .unwrap();
    let mut inputs = tree.inputs();
    inputs.agents_home = Some(top.clone());

    let found = discover(&inputs, &top);

    assert_eq!(names(&found), ["current"]);
    assert!(
        found
            .notices
            .iter()
            .all(|notice| notice.code != ErrorCode::SkillDirIgnored),
        "{:?}",
        messages(&found)
    );
}

#[test]
fn a_shared_ignored_directory_gets_one_notice() {
    // One notice per code: `docs/errors.md`, "Registry".
    let tree = Tree::new();
    let place = tree.top().join(".fiber/skills");
    let skill_file = skill(&place, "old", "old", "d");
    let personal = tree.home().join("skills");
    std::fs::create_dir_all(&personal).unwrap();
    std::os::unix::fs::symlink(skill_file.parent().unwrap(), personal.join("shared")).unwrap();

    let found = tree.discover();

    let [notice] = found.notices.as_slice() else {
        panic!("{:?}", messages(&found));
    };
    assert_eq!(notice.code, ErrorCode::SkillDirIgnored);
}

#[test]
fn no_place_means_no_skills_and_no_notice() {
    let tree = Tree::new();
    let found = tree.discover();
    assert!(found.skills.is_empty());
    assert!(found.notices.is_empty());
}

#[test]
fn fiber_home_skills_are_not_checked_when_the_input_is_absent() {
    let tree = Tree::new();
    skill(&tree.home().join("skills"), "old", "old", "d");
    let clock: Arc<dyn contract::clock::Clock> = FakeClock::new();
    let mut inputs = PromptInputs::new(
        tree.home(),
        "/bin/sh".into(),
        tree.root.join("events.jsonl").display().to_string(),
        clock,
        fakes::CONTEXT_WINDOW,
    );
    inputs.agents_home = Some(tree.person());

    let found = discover(&inputs, &tree.top());

    // Fiber-home skills are checked only when prompt inputs name them:
    // `docs/system-prompt.md`, "Skills".
    assert!(found.skills.is_empty());
    // Without that input, Fiber raises no notice for the place:
    // `docs/system-prompt.md`, "Skills".
    assert!(found.notices.is_empty(), "{:?}", messages(&found));
}

#[test]
fn without_a_person_home_that_place_is_skipped() {
    let tree = Tree::new();
    skill(&tree.person().join(".agents/skills"), "a", "person", "d");
    let mut inputs = tree.inputs();
    inputs.agents_home = None;
    assert!(discover(&inputs, &tree.top()).skills.is_empty());
}

#[test]
fn only_the_entrys_skill_md_is_read() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    skill(&place, "real", "real", "d");
    // Two levels down: never opened.
    skill(&place.join("group"), "deep", "deep", "d");
    // A plain file in the place, and a directory without a SKILL.md.
    std::fs::write(place.join("notes.md"), "x").unwrap();
    std::fs::create_dir_all(place.join("empty")).unwrap();
    std::fs::write(place.join("empty/README.md"), "x").unwrap();
    let found = tree.discover();
    assert_eq!(names(&found), ["real"]);
    assert!(found.notices.is_empty(), "{:?}", messages(&found));
}

#[test]
fn a_symlinked_skill_directory_is_followed_and_keeps_its_listed_path() {
    let tree = Tree::new();
    let target = tree.root.join("elsewhere");
    skill(&target, "real", "linked", "d");
    let place = tree.top().join(".agents/skills");
    std::fs::create_dir_all(&place).unwrap();
    std::os::unix::fs::symlink(target.join("real"), place.join("link")).unwrap();
    // A link to nothing is no skill.
    std::os::unix::fs::symlink(tree.root.join("gone"), place.join("broken")).unwrap();
    let found = tree.discover();
    assert_eq!(names(&found), ["linked"]);
    assert_eq!(
        path_of(&found, "linked"),
        place.join("link/SKILL.md").display().to_string()
    );
    assert!(found.notices.is_empty(), "{:?}", messages(&found));
}

#[test]
fn entries_are_read_in_byte_order_of_their_directory_names() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    skill(&place, "c", "third", "d");
    skill(&place, "B", "first", "d");
    skill(&place, "a", "second", "d");
    assert_eq!(names(&tree.discover()), ["first", "second", "third"]);
}

#[test]
fn the_name_is_the_headers_not_the_directorys() {
    let tree = Tree::new();
    skill(
        &tree.top().join(".agents/skills"),
        "dir-name",
        "Header Name",
        "d",
    );
    assert_eq!(names(&tree.discover()), ["Header Name"]);
}

/// The four non-built-in places in order, most specific first, under `tree`.
fn four_places(tree: &Tree) -> [PathBuf; 4] {
    let extension = tree.root.join("ext/acme");
    [
        tree.top().join(".agents/skills"),
        tree.person().join(".agents/skills"),
        extension.join("skills"),
        extension.join("prompts"),
    ]
}

fn with_extension(tree: &Tree) -> PromptInputs {
    let mut inputs = tree.inputs();
    inputs.extension_dirs = vec![("acme".into(), tree.root.join("ext/acme"))];
    inputs
}

#[test]
fn a_clash_names_the_loser_and_the_winner_from_the_more_specific_place() {
    // Place precedence: `docs/system-prompt.md`, "Skills".
    for winner in 0..4 {
        for loser in winner + 1..4 {
            let tree = Tree::new();
            let places = four_places(&tree);
            let won = skill(&places[winner], "a", "same", "first");
            let lost = skill(&places[loser], "a", "same", "second");
            let found = discover(&with_extension(&tree), &tree.top());
            assert_eq!(names(&found), ["same"], "{winner} over {loser}");
            assert_eq!(found.skills[0].listed.description, "first");
            assert_eq!(
                messages(&found),
                [(
                    ErrorCode::SkillShadowed,
                    format!(
                        "Skill same at {} is shadowed by {}, which is used.",
                        lost.display(),
                        won.display()
                    )
                )],
                "{winner} over {loser}"
            );
        }
    }
}

#[test]
fn a_clash_inside_one_place_is_won_by_the_first_directory_name() {
    // A clash names its loser and winner: `docs/system-prompt.md`, "Skills";
    // one notice per code: `docs/errors.md`, "Registry".
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    let won = skill(&place, "a", "same", "first");
    let lost = skill(&place, "b", "same", "second");
    let found = tree.discover();
    assert_eq!(found.skills[0].listed.description, "first");
    assert_eq!(
        messages(&found),
        [(
            ErrorCode::SkillShadowed,
            format!(
                "Skill same at {} is shadowed by {}, which is used.",
                lost.display(),
                won.display()
            )
        )]
    );
}

#[test]
fn a_three_way_clash_raises_two_notices_naming_the_one_winner() {
    // A clash names each loser and its winner: `docs/system-prompt.md`, "Skills".
    let tree = Tree::new();
    let won = skill(&tree.top().join(".agents/skills"), "a", "same", "d");
    let second = skill(&tree.person().join(".agents/skills"), "a", "same", "d");
    let inputs = with_extension(&tree);
    let extension = tree.root.join("ext/acme");
    let third = skill(&extension.join("skills"), "a", "same", "d");
    let found = discover(&inputs, &tree.top());
    assert_eq!(names(&found), ["same"]);
    let want = |loser: &Path| {
        (
            ErrorCode::SkillShadowed,
            format!(
                "Skill same at {} is shadowed by {}, which is used.",
                loser.display(),
                won.display()
            ),
        )
    };
    assert_eq!(messages(&found), [want(&second), want(&third)]);
}

#[test]
fn a_place_reached_twice_is_read_once_and_shadows_nothing() {
    // A canonical place is read once: `docs/system-prompt.md`, "Skills".
    // The repository's top level is the person's home: `~/.agents/skills`
    // is the repository's `.agents/skills`.
    let tree = Tree::new();
    skill(&tree.top().join(".agents/skills"), "a", "same", "d");
    let mut inputs = tree.inputs();
    inputs.agents_home = Some(tree.top());
    let found = discover(&inputs, &tree.top());
    assert_eq!(names(&found), ["same"]);
    assert!(found.notices.is_empty(), "{:?}", messages(&found));
    assert_eq!(found.skills[0].listed.source, SkillSource::Personal);

    // An extension's `skills/` can also resolve to the personal place.
    // Discovery reads the canonical directory once, as Personal.
    let tree = Tree::new();
    skill(&tree.person().join(".agents/skills"), "a", "same", "d");
    let mut inputs = tree.inputs();
    inputs.extension_dirs = vec![("acme".into(), tree.person().join(".agents"))];
    let found = discover(&inputs, &tree.top());
    assert_eq!(names(&found), ["same"]);
    assert!(found.notices.is_empty(), "{:?}", messages(&found));
    assert_eq!(found.skills[0].listed.source, SkillSource::Personal);

    // A symlink to the same canonical directory is read once too.
    let tree = Tree::new();
    let repo = skill(&tree.top().join(".agents/skills"), "a", "same", "d");
    std::fs::create_dir_all(tree.person().join(".agents")).unwrap();
    std::os::unix::fs::symlink(
        tree.top().join(".agents/skills"),
        tree.person().join(".agents/skills"),
    )
    .unwrap();
    let found = tree.discover();
    assert_eq!(names(&found), ["same"]);
    assert!(found.notices.is_empty(), "{:?}", messages(&found));
    assert_eq!(found.skills[0].listed.path, repo.display().to_string());
    assert_eq!(found.skills[0].listed.source, SkillSource::Personal);
}

#[test]
fn two_distinct_places_with_one_name_raise_exactly_one_notice() {
    // One notice per code: `docs/errors.md`, "Registry".
    let tree = Tree::new();
    skill(&tree.top().join(".agents/skills"), "a", "same", "d");
    skill(&tree.person().join(".agents/skills"), "a", "same", "d");
    assert_eq!(tree.discover().notices.len(), 1);
}

#[test]
fn skill_header_validity_uses_the_loader_parser() {
    assert!(crate::valid_skill_header(
        "---\nname: review\ndescription: Reviews code.\n---\nBody.\n"
    ));
    assert!(!crate::valid_skill_header(
        "Instructions without a front matter header.\n"
    ));
    assert!(!crate::valid_skill_header("---\nname: review\n"));
    assert!(!crate::valid_skill_header(
        "---\nname: review\ndescription: [unterminated\n---\n"
    ));
}

#[test]
fn a_malformed_description_is_left_out_with_one_notice_naming_its_path() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    let malformed = write(
        &place,
        "a-malformed",
        "---\nname: malformed\ndescription: [unterminated\n---\n",
    );
    skill(&place, "b-fine", "fine", "d");

    let found = tree.discover();

    assert_eq!(names(&found), ["fine"]);
    let [notice] = found.notices.as_slice() else {
        panic!("{:?}", messages(&found));
    };
    assert_eq!(notice.code, ErrorCode::SkillInvalid);
    assert_eq!(
        notice.message,
        format!(
            "Skill {} was left out: its header does not parse.",
            malformed.display()
        )
    );
}

#[test]
fn a_header_that_does_not_parse_or_lacks_a_field_is_left_out_naming_its_path() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    let broken = write(&place, "a-broken", "no header at all\n");
    let nameless = write(&place, "b-nameless", "---\ndescription: d\n---\n");
    let blank = write(&place, "c-blank", "---\nname: n\ndescription: '  '\n---\n");
    skill(&place, "d-fine", "fine", "d");
    let found = tree.discover();
    assert_eq!(names(&found), ["fine"]);
    let invalid = |path: &Path, reason: &str| {
        (
            ErrorCode::SkillInvalid,
            format!("Skill {} was left out: {reason}.", path.display()),
        )
    };
    assert_eq!(
        messages(&found),
        [
            invalid(&broken, "its header does not parse"),
            invalid(&nameless, "it has no name"),
            invalid(&blank, "it has no description"),
        ]
    );
}

#[test]
fn an_invalid_skill_shadows_nothing() {
    let tree = Tree::new();
    write(
        &tree.top().join(".agents/skills"),
        "a",
        "---\nname: same\n---\n",
    );
    skill(&tree.person().join(".agents/skills"), "a", "same", "d");
    let found = tree.discover();
    assert_eq!(names(&found), ["same"]);
    assert_eq!(found.notices.len(), 1);
    assert_eq!(found.notices[0].code, ErrorCode::SkillInvalid);
}

#[test]
fn non_utf8_bytes_are_read_lossily() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    std::fs::create_dir_all(place.join("a")).unwrap();
    std::fs::write(
        place.join("a/SKILL.md"),
        b"---\nname: n\ndescription: bad \xff byte\n---\n",
    )
    .unwrap();
    let found = tree.discover();
    assert_eq!(found.skills[0].listed.description, "bad \u{fffd} byte");
}

#[test]
fn an_unreadable_skill_md_is_an_io_failed_notice_naming_it() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    // A directory where the file should be cannot be read as one.
    std::fs::create_dir_all(place.join("a/SKILL.md")).unwrap();
    skill(&place, "b", "fine", "d");
    let found = tree.discover();
    assert_eq!(names(&found), ["fine"]);
    let [notice] = found.notices.as_slice() else {
        panic!("{:?}", messages(&found));
    };
    assert_eq!(notice.code, ErrorCode::IoFailed);
    assert!(
        notice.message.starts_with(&format!(
            "Could not read skill {}",
            place.join("a/SKILL.md").display()
        )),
        "{}",
        notice.message
    );
    assert!(notice.message.ends_with('.'), "{}", notice.message);
}

#[test]
fn a_place_that_cannot_be_listed_is_an_io_failed_notice_naming_it() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    std::fs::create_dir_all(place.parent().unwrap()).unwrap();
    std::fs::write(&place, "not a directory").unwrap();
    skill(&tree.person().join(".agents/skills"), "a", "fine", "d");
    let found = tree.discover();
    assert_eq!(names(&found), ["fine"]);
    let [notice] = found.notices.as_slice() else {
        panic!("{:?}", messages(&found));
    };
    assert_eq!(notice.code, ErrorCode::IoFailed);
    assert!(
        notice
            .message
            .starts_with(&format!("Could not read skill {}", place.display())),
        "{}",
        notice.message
    );
}

fn listed_names<'a>(found: &'a [Found], disabled: &[&str]) -> Vec<&'a str> {
    let disabled: Vec<String> = disabled.iter().map(|name| (*name).to_owned()).collect();
    listing(found, &disabled)
        .into_iter()
        .map(|found| found.listed.name.as_str())
        .collect()
}

#[test]
fn a_skill_with_disable_model_invocation_true_is_not_listed_and_false_is() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    write(
        &place,
        "a",
        "---\nname: hidden\ndescription: d\ndisable-model-invocation: true\n---\n",
    );
    write(
        &place,
        "b",
        "---\nname: shown\ndescription: d\ndisable-model-invocation: false\n---\n",
    );
    skill(&place, "c", "plain", "d");
    let found = tree.discover();
    assert_eq!(names(&found), ["hidden", "shown", "plain"]);
    assert_eq!(listed_names(&found.skills, &[]), ["plain", "shown"]);
}

#[test]
fn a_skill_in_an_extensions_prompts_is_never_listed() {
    let tree = Tree::new();
    let extension = tree.root.join("ext/acme");
    let path = skill(&extension.join("prompts"), "a", "prompt", "d");
    skill(&extension.join("skills"), "a", "listed", "d");
    let mut inputs = tree.inputs();
    inputs.extension_dirs = vec![("acme".into(), extension)];
    let found = discover(&inputs, &tree.top());
    assert_eq!(names(&found), ["listed", "prompt"]);
    assert_eq!(path_of(&found, "prompt"), path.display().to_string());
    assert_eq!(listed_names(&found.skills, &[]), ["listed"]);
}

#[test]
fn a_prompts_skill_wins_over_a_skill_found_after_it() {
    // Only built-in skills come after an extension; the order inside an
    // extension is `skills/` then `prompts/`, so a `prompts/` skill wins
    // over a later extension's `skills/` of the same name.
    let tree = Tree::new();
    let first = tree.root.join("ext/aaa");
    let second = tree.root.join("ext/bbb");
    let won = skill(&first.join("prompts"), "a", "same", "d");
    let lost = skill(&second.join("skills"), "a", "same", "d");
    let mut inputs = tree.inputs();
    inputs.extension_dirs = vec![("bbb".into(), second), ("aaa".into(), first)];
    let found = discover(&inputs, &tree.top());
    assert!(listed_names(&found.skills, &[]).is_empty());
    assert_eq!(
        messages(&found),
        [(
            ErrorCode::SkillShadowed,
            format!(
                "Skill same at {} is shadowed by {}, which is used.",
                lost.display(),
                won.display()
            )
        )]
    );
}

#[test]
fn extensions_are_read_in_name_order() {
    let tree = Tree::new();
    skill(&tree.root.join("ext/zed/skills"), "a", "from-zed", "d");
    skill(&tree.root.join("ext/abe/skills"), "a", "from-abe", "d");
    let mut inputs = tree.inputs();
    inputs.extension_dirs = vec![
        ("zed".into(), tree.root.join("ext/zed")),
        ("abe".into(), tree.root.join("ext/abe")),
    ];
    let found = discover(&inputs, &tree.top());
    assert_eq!(names(&found), ["from-abe", "from-zed"]);
}

#[test]
fn a_switched_off_name_is_not_listed_even_when_it_won() {
    let tree = Tree::new();
    skill(&tree.top().join(".agents/skills"), "a", "same", "d");
    skill(&tree.person().join(".agents/skills"), "a", "same", "d");
    skill(&tree.person().join(".agents/skills"), "b", "other", "d");
    let found = tree.discover();
    // The clash is still reported.
    assert_eq!(found.notices.len(), 1);
    assert_eq!(listed_names(&found.skills, &["same"]), ["other"]);
    assert_eq!(listed_names(&found.skills, &["nothing"]), ["other", "same"]);
    assert!(listed_names(&found.skills, &["same", "other"]).is_empty());
}

#[test]
fn the_listing_is_sorted_by_name_in_byte_order() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    skill(&place, "1", "b", "d");
    skill(&place, "2", "B", "d");
    skill(&place, "3", "a", "d");
    skill(&tree.person().join(".agents/skills"), "1", "A", "d");
    let found = tree.discover();
    assert_eq!(listed_names(&found.skills, &[]), ["A", "B", "a", "b"]);
}

#[test]
fn an_entry_is_name_description_and_path() {
    let line = entry(&SkillListed {
        name: "review".into(),
        description: "Reviews a diff.".into(),
        path: "/repo/.agents/skills/review/SKILL.md".into(),
        source: SkillSource::Repository,
    });
    assert_eq!(
        line,
        "- review: Reviews a diff. (/repo/.agents/skills/review/SKILL.md)"
    );
}

/// A found skill whose listing line is exactly `bytes` long.
fn sized(name: &str, place: &str, bytes: usize) -> Found {
    // The line is `- {name}: {description} (p)`.
    let description = "x".repeat(bytes - name.len() - 8);
    let listed = SkillListed {
        name: name.into(),
        description,
        path: "p".into(),
        source: SkillSource::Repository,
    };
    assert_eq!(entry(&listed).len(), bytes);
    Found {
        file: PathBuf::from("p"),
        listed,
        model_invocable: true,
        argument_hint: None,
        place: place.into(),
        extension: None,
    }
}

fn large(found: &[Found], window: u64) -> Option<String> {
    let listed = listing(found, &[]);
    size_notice(&listed, window).map(|notice| {
        assert_eq!(notice.code, ErrorCode::SkillsLarge);
        notice.message
    })
}

#[test]
fn a_listing_of_exactly_ten_percent_is_not_large_and_one_byte_over_is() {
    // 40 bytes at four bytes a token is 10 tokens; 10% of 100 is 10.
    let one = [sized("a", "/p", 40)];
    assert_eq!(large(&one, 100), None);
    assert!(large(&one, 99).is_some());
    // Two entries and the line break between them: 20 + 1 + 19.
    let two = [sized("a", "/p", 20), sized("b", "/p", 19)];
    assert_eq!(large(&two, 100), None);
    assert!(large(&two, 99).is_some());
    // A window where `*` and `+` read differently.
    assert_eq!(large(&one, 2000), None);
}

#[test]
fn an_empty_listing_is_never_large() {
    assert_eq!(large(&[], 1), None);
}

#[test]
fn the_notice_names_the_three_largest_places_with_an_extensions_places_summed() {
    let found = [
        sized("a", "/small", 20),
        sized("b", "/big", 100),
        sized("c", "extension acme", 40),
        sized("d", "extension acme", 50),
        sized("e", "/mid", 60),
    ];
    // 20 + 100 + 40 + 50 + 60 and four line breaks: 274 bytes.
    let message = large(&found, 10).unwrap();
    assert_eq!(
        message,
        "The skills listing is about 68 tokens, over 10% of the 10-token context window. \
         Largest: /big (100 bytes), extension acme (90 bytes), /mid (60 bytes)."
    );
}

#[test]
fn a_skill_the_model_may_not_load_adds_nothing_to_the_size() {
    let mut hidden = sized("hidden", "/p", 400);
    hidden.model_invocable = false;
    let found = [sized("a", "/p", 40), hidden];
    assert_eq!(large(&found, 100), None);
}

fn builtin_dir(tree: &Tree) -> PathBuf {
    tree.home().join("docs/skills")
}

#[test]
fn a_built_in_skill_is_found_with_its_real_path() {
    let tree = Tree::new();
    let path = skill(&builtin_dir(&tree), "a", "built", "d");
    let found = tree.discover();
    assert_eq!(names(&found), ["built"]);
    assert!(found.notices.is_empty(), "{:?}", messages(&found));
    let skill = &found.skills[0];
    assert_eq!(skill.listed.source, SkillSource::Builtin);
    assert_eq!(skill.listed.path, path.display().to_string());
    assert!(skill.model_invocable);
    assert_eq!(skill.place, builtin_dir(&tree).display().to_string());
}

#[test]
fn without_docs_or_docs_skills_there_are_no_built_ins_and_no_notice() {
    let tree = Tree::new();
    let found = tree.discover();
    assert!(found.skills.is_empty());
    assert!(found.notices.is_empty());
    std::fs::create_dir_all(tree.home().join("docs")).unwrap();
    let found = tree.discover();
    assert!(found.skills.is_empty());
    assert!(found.notices.is_empty(), "{:?}", messages(&found));
}

#[test]
fn a_skill_of_any_other_place_wins_over_a_built_in_of_its_name() {
    for winner in 0..4 {
        let tree = Tree::new();
        let places = four_places(&tree);
        let won = skill(&places[winner], "a", "same", "mine");
        let lost = skill(&builtin_dir(&tree), "b", "same", "built-in");
        let found = discover(&with_extension(&tree), &tree.top());
        assert_eq!(names(&found), ["same"], "place {winner}");
        assert_eq!(found.skills[0].listed.description, "mine", "place {winner}");
        assert_ne!(
            found.skills[0].listed.source,
            SkillSource::Builtin,
            "place {winner}"
        );
        assert_eq!(
            messages(&found),
            [(
                ErrorCode::SkillShadowed,
                format!(
                    "Skill same at {} is shadowed by {}, which is used.",
                    lost.display(),
                    won.display()
                )
            )],
            "place {winner}"
        );
    }
}

#[test]
fn a_switched_off_built_in_is_left_out_and_the_other_stays() {
    let tree = Tree::new();
    skill(&builtin_dir(&tree), "a", "alpha", "d");
    skill(&builtin_dir(&tree), "b", "beta", "d");
    let found = tree.discover();
    assert_eq!(listed_names(&found.skills, &["alpha"]), ["beta"]);
    assert_eq!(listed_names(&found.skills, &[]), ["alpha", "beta"]);
}

#[test]
fn the_size_notice_names_the_built_in_directory() {
    let tree = Tree::new();
    skill(&builtin_dir(&tree), "a", "alpha", "d");
    skill(&builtin_dir(&tree), "b", "beta", "d");
    let found = tree.discover();
    let message = large(&found.skills, 10).unwrap();
    assert!(
        message.contains(&format!("Largest: {} (", builtin_dir(&tree).display())),
        "{message}"
    );
}

/// The shipped texts, checked where they ship (`docs/skills/`): each
/// parses, its name is its directory's, the model may load it and its
/// description is non-empty. A change to either text runs `loop` in CI
/// (`docs/ci.md`, "Selection").
const SHIPPED: [(&str, &str); 3] = [
    (
        "cache-warming",
        include_str!("../../../docs/skills/cache-warming/SKILL.md"),
    ),
    (
        "using-fiber",
        include_str!("../../../docs/skills/using-fiber/SKILL.md"),
    ),
    (
        "reviewer-setup",
        include_str!("../../../docs/skills/reviewer-setup/SKILL.md"),
    ),
];

#[test]
fn all_shipped_texts_parse_with_the_name_of_their_directory() {
    for (directory, text) in SHIPPED {
        let header = crate::skill_header::parse(text).unwrap();
        assert_eq!(&header.name, directory);
        assert!(header.model_invocable);
        assert!(!header.description.is_empty());
    }
}

/// Writes the `review-pr` skill with body `Review it.` into the
/// repository's `.agents/skills/`.
fn review_skill(tree: &Tree) {
    write(
        &tree.top().join(".agents/skills"),
        "review-pr",
        "---\nname: review-pr\ndescription: Reviews.\n---\nReview it.\n",
    );
}

fn text_only(text: &str) -> Vec<ContentPart> {
    vec![ContentPart::Text { text: text.into() }]
}

fn expand_text(
    tree: &Tree,
    inputs: &PromptInputs,
    content: &[ContentPart],
) -> Option<Vec<ContentPart>> {
    let Some(ContentPart::Text { text }) = content.first() else {
        return None;
    };
    let (name, _) = split_command(text)?;
    let file = crate::skill_set::SkillSet::new(inputs.clone(), &tree.top()).command(name)?;
    expand(&file, content)
}

fn expanded(content: &[ContentPart]) -> &str {
    let [ContentPart::Text { text }, ..] = content else {
        panic!("the first part is text: {content:?}");
    };
    text
}

#[test]
fn a_slash_command_expands_to_the_body_then_the_arguments() {
    let tree = Tree::new();
    review_skill(&tree);
    let out = expand_text(&tree, &tree.inputs(), &text_only("/review-pr 42")).unwrap();
    assert_eq!(expanded(&out), "Review it.\n\n42");
}

#[test]
fn a_bare_slash_command_sends_the_body_alone() {
    let tree = Tree::new();
    review_skill(&tree);
    for prompt in ["/review-pr", "/review-pr   "] {
        let out = expand_text(&tree, &tree.inputs(), &text_only(prompt)).unwrap();
        assert_eq!(expanded(&out), "Review it.", "{prompt:?}");
    }
}

#[test]
fn leading_whitespace_is_skipped_and_arguments_span_lines() {
    let tree = Tree::new();
    review_skill(&tree);
    let out = expand_text(&tree, &tree.inputs(), &text_only("  /review-pr\n42 more")).unwrap();
    assert_eq!(expanded(&out), "Review it.\n\n42 more");
    // Tabs are whitespace too, not only spaces.
    let out = expand_text(&tree, &tree.inputs(), &text_only("\t/review-pr\t42")).unwrap();
    assert_eq!(expanded(&out), "Review it.\n\n42");
}

#[test]
fn a_prompt_naming_no_skill_expands_nothing() {
    let tree = Tree::new();
    review_skill(&tree);
    let inputs = tree.inputs();
    for prompt in [
        "/nope x",
        "/",
        "/ x",
        "review-pr 42",
        "/Review-pr 42",
        "",
        "   ",
    ] {
        assert_eq!(
            expand_text(&tree, &inputs, &text_only(prompt)),
            None,
            "{prompt:?}"
        );
    }
}

#[test]
fn the_split_names_no_command_without_a_slash_or_a_name() {
    assert_eq!(split_command("/review-pr 42"), Some(("review-pr", "42")));
    assert_eq!(
        split_command("  /review-pr\n42 more"),
        Some(("review-pr", "42 more"))
    );
    assert_eq!(split_command("/review-pr"), Some(("review-pr", "")));
    assert_eq!(split_command("/review-pr   "), Some(("review-pr", "")));
    assert_eq!(split_command("/"), None);
    assert_eq!(split_command("/ x"), None);
    assert_eq!(split_command("review-pr 42"), None);
    assert_eq!(split_command(""), None);
}

#[test]
fn a_prompt_template_expands() {
    let tree = Tree::new();
    write(
        &tree.top().join(".agents/skills"),
        "template",
        "---\nname: template\ndescription: d\ndisable-model-invocation: true\n---\nFill this in.\n",
    );
    let out = expand_text(&tree, &tree.inputs(), &text_only("/template 42")).unwrap();
    assert_eq!(expanded(&out), "Fill this in.\n\n42");
}

#[test]
fn an_extension_prompt_expands() {
    let tree = Tree::new();
    let extension = tree.root.join("ext/acme");
    write(
        &extension.join("prompts"),
        "deploy",
        "---\nname: deploy\ndescription: d\n---\nDeploy it.\n",
    );
    let mut inputs = tree.inputs();
    inputs.extension_dirs = vec![("acme".into(), extension)];
    let out = expand_text(&tree, &inputs, &text_only("/deploy now")).unwrap();
    assert_eq!(expanded(&out), "Deploy it.\n\nnow");
}

#[test]
fn a_switched_off_skill_does_not_expand() {
    let tree = Tree::new();
    review_skill(&tree);
    let mut inputs = tree.inputs();
    inputs.skills_disabled = vec!["review-pr".into()];
    assert_eq!(
        expand_text(&tree, &inputs, &text_only("/review-pr 42")),
        None
    );
}

#[test]
fn a_shared_name_expands_the_winner() {
    let tree = Tree::new();
    write(
        &tree.top().join(".agents/skills"),
        "a",
        "---\nname: same\ndescription: d\n---\nRepository body.\n",
    );
    write(
        &tree.person().join(".agents/skills"),
        "a",
        "---\nname: same\ndescription: d\n---\nHome body.\n",
    );
    let out = expand_text(&tree, &tree.inputs(), &text_only("/same 42")).unwrap();
    assert_eq!(expanded(&out), "Repository body.\n\n42");
}

#[test]
fn only_the_first_text_part_expands_and_the_rest_is_kept() {
    let tree = Tree::new();
    review_skill(&tree);
    // A first part that is no text expands nothing.
    let image = ContentPart::Image {
        path: "artifacts/shot.png".into(),
        mime_type: "image/png".into(),
        width: 1,
        height: 1,
    };
    assert_eq!(
        expand_text(&tree, &tree.inputs(), std::slice::from_ref(&image)),
        None
    );
    // Later parts stay as they are, in order.
    let content = vec![
        ContentPart::Text {
            text: "/review-pr 42".into(),
        },
        ContentPart::Text {
            text: "kept".into(),
        },
        image.clone(),
    ];
    let out = expand_text(&tree, &tree.inputs(), &content).unwrap();
    assert_eq!(out.len(), 3);
    assert_eq!(expanded(&out), "Review it.\n\n42");
    assert_eq!(
        out[1],
        ContentPart::Text {
            text: "kept".into()
        }
    );
    assert_eq!(out[2], image);
}

fn row(name: &str, description: &str, hint: Option<&str>, tag: &str) -> CommandInfo {
    CommandInfo {
        extension: false,
        name: name.into(),
        description: description.into(),
        argument_hint: hint.map(str::to_owned),
        tag: tag.into(),
    }
}

#[test]
fn rows_tag_a_model_skill_skill_and_a_template_template() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    write(
        &place,
        "a",
        "---\nname: review\ndescription: Review a diff.\nargument-hint: [base]\n\
         disable-model-invocation: true\n---\n",
    );
    skill(&place, "b", "tdd", "Test first.");
    let extension = tree.root.join("ext/acme");
    write(
        &extension.join("prompts"),
        "a",
        "---\nname: ship\ndescription: Ship it.\nargument-hint: <tag>\n---\n",
    );
    let mut inputs = tree.inputs();
    inputs.extension_dirs = vec![("acme".into(), extension)];
    let found = discover(&inputs, &tree.top());
    assert_eq!(
        commands(&found.skills, &[]),
        [
            row("review", "Review a diff.", Some("[base]"), "template"),
            row("tdd", "Test first.", None, "skill"),
            row("ship", "Ship it.", Some("<tag>"), "template"),
        ]
    );
}

#[test]
fn a_switched_off_skill_or_template_has_no_row() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    skill(&place, "a", "off", "d");
    write(
        &place,
        "b",
        "---\nname: off-template\ndescription: d\ndisable-model-invocation: true\n---\n",
    );
    skill(&place, "c", "on", "d");
    let found = tree.discover();
    let disabled = vec!["off".to_owned(), "off-template".to_owned()];
    assert_eq!(
        commands(&found.skills, &disabled),
        [row("on", "d", None, "skill")]
    );
}

#[test]
fn a_shared_name_has_one_row_the_winners() {
    let tree = Tree::new();
    skill(&tree.top().join(".agents/skills"), "a", "same", "winner");
    write(
        &tree.person().join(".agents/skills"),
        "a",
        "---\nname: same\ndescription: loser\ndisable-model-invocation: true\n---\n",
    );
    let found = tree.discover();
    assert_eq!(
        commands(&found.skills, &[]),
        [row("same", "winner", None, "skill")]
    );
}

#[test]
fn the_session_commands_are_read_from_the_repository_top_level() {
    let tree = Tree::new();
    std::fs::create_dir_all(tree.top().join(".git")).unwrap();
    std::fs::write(tree.top().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let workspace = tree.top().join("sub");
    std::fs::create_dir_all(&workspace).unwrap();
    skill(&tree.top().join(".agents/skills"), "a", "top", "d");
    write(
        &workspace.join(".agents/skills"),
        "a",
        "---\nname: broken\n",
    );
    let mut inputs = tree.inputs();
    inputs.skills_disabled = vec!["gone".into()];
    skill(&tree.person().join(".agents/skills"), "a", "gone", "d");
    assert_eq!(
        crate::commands(&inputs, &workspace, &[], &[]).rows,
        [row("top", "d", None, "skill")]
    );
}

/// `discover_cached` over `tree` with `cache`.
fn cached(tree: &Tree, cache: &mut Cache) -> super::Discovered {
    discover_cached(&tree.inputs(), &tree.top(), cache)
}

/// The description discovery read for `name`.
fn description_of<'a>(found: &'a super::Discovered, name: &str) -> &'a str {
    &found
        .skills
        .iter()
        .find(|found| found.listed.name == name)
        .unwrap()
        .listed
        .description
}

#[cfg(unix)]
fn deny(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
}

#[cfg(unix)]
fn allow(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    // `0o755`, not `0o644`: a directory without its execute bit cannot
    // be traversed again.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn mtime_of(path: &Path) -> std::time::SystemTime {
    std::fs::metadata(path).unwrap().modified().unwrap()
}

fn restore_mtime(path: &Path, mtime: std::time::SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
}

#[test]
fn an_unchanged_skill_md_is_not_read_again() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    let path = skill(&place, "a", "same", "aaa");
    let mut cache = Cache::default();
    assert_eq!(description_of(&cached(&tree, &mut cache), "same"), "aaa");
    // Rewritten with the same byte length and the mtime restored: the
    // cached header wins, though the disk holds the new text.
    let mtime = mtime_of(&path);
    std::fs::write(&path, "---\nname: same\ndescription: bbb\n---\nBody.\n").unwrap();
    restore_mtime(&path, mtime);
    assert!(
        std::fs::read_to_string(&path).unwrap().contains("bbb"),
        "the rewrite changed the file"
    );
    assert_eq!(description_of(&cached(&tree, &mut cache), "same"), "aaa");
}

#[test]
fn a_size_change_re_reads_the_skill() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    let path = skill(&place, "a", "same", "aaa");
    let mut cache = Cache::default();
    assert_eq!(description_of(&cached(&tree, &mut cache), "same"), "aaa");
    // Longer, with the mtime restored: the size alone re-reads it.
    let mtime = mtime_of(&path);
    std::fs::write(
        &path,
        "---\nname: same\ndescription: a much longer description\n---\nBody.\n",
    )
    .unwrap();
    restore_mtime(&path, mtime);
    assert_eq!(
        description_of(&cached(&tree, &mut cache), "same"),
        "a much longer description"
    );
}

#[test]
fn an_mtime_change_alone_re_reads_the_skill() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    let path = skill(&place, "a", "same", "aaa");
    let mut cache = Cache::default();
    assert_eq!(description_of(&cached(&tree, &mut cache), "same"), "aaa");
    // Same byte length, only the mtime moved: re-read all the same.
    let mtime = mtime_of(&path);
    std::fs::write(&path, "---\nname: same\ndescription: bbb\n---\nBody.\n").unwrap();
    restore_mtime(&path, mtime + std::time::Duration::from_secs(60));
    assert_eq!(description_of(&cached(&tree, &mut cache), "same"), "bbb");
}

#[test]
fn a_deleted_skill_leaves_the_cache() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    let path = skill(&place, "a", "same", "aaa");
    let mtime = mtime_of(&path);
    let mut cache = Cache::default();
    assert_eq!(names(&cached(&tree, &mut cache)), ["same"]);
    std::fs::remove_dir_all(place.join("a")).unwrap();
    assert!(names(&cached(&tree, &mut cache)).is_empty());
    // Re-added with the same byte length and the old mtime: read fresh,
    // not from the deleted skill's entry.
    skill(&place, "a", "same", "bbb");
    restore_mtime(&path, mtime);
    assert_eq!(description_of(&cached(&tree, &mut cache), "same"), "bbb");
}

#[cfg(unix)]
#[test]
fn an_ignored_place_that_cannot_be_listed_raises_io_failed_naming_the_place() {
    // Filesystem failures produce `io_failed` naming the path:
    // `docs/errors.md`, "Registry".
    let tree = Tree::new();
    let place = tree.top().join(".fiber/skills");
    skill(&place, "hidden", "hidden", "d");
    deny(&place);

    let found = tree.discover();

    allow(&place);
    let [notice] = found.notices.as_slice() else {
        panic!("{:?}", messages(&found));
    };
    assert_eq!(notice.code, ErrorCode::IoFailed);
    assert!(
        notice.message.contains(&place.display().to_string()),
        "{}",
        notice.message
    );
}

#[cfg(unix)]
#[test]
fn an_ignored_skill_entry_with_unreadable_target_raises_io_failed() {
    // Filesystem failures produce `io_failed` naming the path:
    // `docs/errors.md`, "Registry".
    let tree = Tree::new();
    let place = tree.top().join(".fiber/skills");
    let target = tree.root.join("secret");
    let skill_file = skill(&target, "real", "hidden", "d");
    deny(&target);
    std::fs::create_dir_all(&place).unwrap();
    let entry = place.join("link");
    std::os::unix::fs::symlink(skill_file.parent().unwrap(), &entry).unwrap();

    let found = tree.discover();

    allow(&target);
    let [notice] = found.notices.as_slice() else {
        panic!("{:?}", messages(&found));
    };
    assert_eq!(notice.code, ErrorCode::IoFailed);
    assert!(
        notice.message.contains(&entry.display().to_string()),
        "{}",
        notice.message
    );
}

#[cfg(unix)]
#[test]
fn an_ignored_skill_md_with_unreadable_parent_raises_io_failed() {
    // Filesystem failures produce `io_failed` naming the path:
    // `docs/errors.md`, "Registry".
    let tree = Tree::new();
    let place = tree.top().join(".fiber/skills");
    let skill_file = skill(&place, "hidden", "hidden", "d");
    let entry = skill_file.parent().unwrap();
    deny(entry);

    let found = tree.discover();

    allow(entry);
    let [notice] = found.notices.as_slice() else {
        panic!("{:?}", messages(&found));
    };
    assert_eq!(notice.code, ErrorCode::IoFailed);
    assert!(
        notice.message.contains(&skill_file.display().to_string()),
        "{}",
        notice.message
    );
}

#[test]
fn an_ignored_place_entry_read_failure_raises_io_failed_naming_the_place() {
    // One notice per code and path-specific filesystem failures:
    // `docs/errors.md`, "Registry".
    let source = Path::new("/ignored/skills");
    let mut notices = Vec::new();
    let entries = [
        Ok(std::ffi::OsString::from("visible")),
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        )),
    ]
    .into_iter();

    let names = ignored_entry_names(entries, source, &mut notices);

    assert!(names.contains(&std::ffi::OsString::from("visible")));
    let [notice] = notices.as_slice() else {
        panic!("{notices:?}");
    };
    assert_eq!(notice.code, ErrorCode::IoFailed);
    assert!(
        notice.message.contains(&source.display().to_string()),
        "{}",
        notice.message
    );
}

#[cfg(unix)]
#[test]
fn an_unreadable_place_is_unread_and_a_missing_place_is_not() {
    let tree = Tree::new();
    skill(&tree.person().join(".agents/skills"), "a", "fine", "d");
    let place = tree.top().join(".agents/skills");
    std::fs::create_dir_all(&place).unwrap();
    deny(&place);
    let found = tree.discover();
    allow(&place);
    assert_eq!(names(&found), ["fine"]);
    assert_eq!(found.unread.len(), 1);
    assert_eq!(
        found.unread[0],
        crate::opening::canonical(&place),
        "only the denied place, never a missing one"
    );
    assert_eq!(found.notices.len(), 1);
    assert_eq!(found.notices[0].code, ErrorCode::IoFailed);
}

#[cfg(unix)]
#[test]
fn an_unreadable_skill_md_is_unread() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    skill(&place, "a", "fine", "d");
    let victim = skill(&place, "b", "dark", "d");
    deny(&victim);
    let found = tree.discover();
    allow(&victim);
    assert_eq!(names(&found), ["fine"]);
    let [unread] = found.unread.as_slice() else {
        panic!("one unread path, got {:?}", found.unread);
    };
    assert_eq!(unread, &victim);
    let [notice] = found.notices.as_slice() else {
        panic!("{:?}", messages(&found));
    };
    assert_eq!(notice.code, ErrorCode::IoFailed);
    assert!(
        notice.message.contains(&victim.display().to_string()),
        "{}",
        notice.message
    );
}

#[cfg(unix)]
#[test]
fn an_unreachable_entry_is_unread_without_a_notice_and_a_dangling_link_is_skipped() {
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    std::fs::create_dir_all(&place).unwrap();
    let target = tree.root.join("secret");
    skill(&target, "real", "kept", "d");
    deny(&target);
    std::os::unix::fs::symlink(target.join("real"), place.join("link")).unwrap();
    std::os::unix::fs::symlink(tree.root.join("gone"), place.join("broken")).unwrap();
    let found = tree.discover();
    allow(&target);
    assert!(names(&found).is_empty());
    assert_eq!(found.unread, [place.join("link")]);
    assert!(found.notices.is_empty(), "{:?}", messages(&found));
}

#[test]
fn a_raced_skill_read_does_not_pin_the_torn_header() {
    crate::read_stat::disarm();
    let tree = Tree::new();
    let place = tree.top().join(".agents/skills");
    // Torn (invalid) and final (valid) share size: the first line alone
    // decides validity, so a read landing mid-write parses as Invalid.
    let torn = "~~~\nname: same\ndescription: aaa\n---\nBody.\n";
    let final_text = "---\nname: same\ndescription: aaa\n---\nBody.\n";
    assert_eq!(
        torn.len(),
        final_text.len(),
        "the race hides in content, not size"
    );
    let path = write(&place, "a", torn);
    let pre_mtime = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
    let final_mtime = std::time::UNIX_EPOCH + std::time::Duration::from_secs(2_000);
    assert_ne!(pre_mtime, final_mtime, "pre/post stats must differ");
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(pre_mtime)
        .unwrap();
    let mut cache = Cache::default();
    let target = path.display().to_string();
    // Pre-stat edge, read-return edge, held hook edge, post-stat edge:
    // the worker reads the torn bytes and parks; the test writes the
    // final content before releasing it, so the post-stat is final.
    let first = std::thread::scope(|scope| {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let waiter = scope.spawn(|| {
            crate::read_stat::arm(&target, entered_tx, release_rx);
            cached(&tree, &mut cache)
        });
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv_or_fail(&entered_rx, "the skill read reached its read edge");
        std::fs::write(&path, final_text).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(final_mtime)
            .unwrap();
        let _sent = release_tx.send(());
        waiter.join().expect("the hooked skill read ends")
    });
    assert!(
        names(&first).is_empty(),
        "this turn serves the torn Invalid: {:?}",
        names(&first)
    );
    // The next turn start re-reads: the torn header was never pinned
    // under the final stat.
    let second = cached(&tree, &mut cache);
    assert_eq!(names(&second), ["same"], "the next turn offers the skill");
    assert_eq!(description_of(&second, "same"), "aaa");
}

/// Runs the already-read check over `dirs` with `home` as Fiber home
/// and `person` as the person's home.
fn already_read(
    home: &Path,
    person: Option<&Path>,
    dirs: &[PathBuf],
) -> BTreeMap<PathBuf, PathBuf> {
    let clock: Arc<dyn contract::clock::Clock> = FakeClock::new();
    personal_source_paths(home, person, dirs, clock)
}

/// Writes a source skill entry under `skills` and returns the checked
/// directory.
fn source_skill(skills: &Path, entry: &str, name: &str) -> PathBuf {
    let dir = skills.join(entry);
    skill(skills, entry, name, "Source skill.");
    dir
}

#[test]
fn a_matching_header_under_another_directory_name_diverts() {
    let tree = Tree::new();
    let logged = skill(
        &tree.person().join(".agents/skills"),
        "review",
        "review",
        "Reviews code.",
    );
    // The source directory's name never decides: the checked SKILL.md's
    // header name matches the agents-side skill's.
    let checked = source_skill(&tree.root.join("source/skills"), "mine", "review");
    let got = already_read(
        &tree.home(),
        Some(&tree.person()),
        std::slice::from_ref(&checked),
    );
    assert_eq!(got, BTreeMap::from([(checked, logged)]));
}

#[test]
fn an_agents_skill_without_a_name_does_not_divert() {
    let tree = Tree::new();
    write(
        &tree.person().join(".agents/skills"),
        "review",
        "---\ndescription: Reviews code.\n---\n\nBody.\n",
    );
    let checked = source_skill(&tree.root.join("source/skills"), "mine", "review");
    let got = already_read(&tree.home(), Some(&tree.person()), &[checked]);
    assert!(
        got.is_empty(),
        "a nameless skill is not already read: {got:?}"
    );
}

#[test]
fn an_agents_skill_without_a_description_does_not_divert() {
    let tree = Tree::new();
    write(
        &tree.person().join(".agents/skills"),
        "review",
        "---\nname: review\n---\n\nBody.\n",
    );
    let checked = source_skill(&tree.root.join("source/skills"), "mine", "review");
    let got = already_read(&tree.home(), Some(&tree.person()), &[checked]);
    assert!(
        got.is_empty(),
        "a descriptionless skill is not already read: {got:?}"
    );
}

#[test]
fn an_unparseable_agents_skill_does_not_divert() {
    let tree = Tree::new();
    write(
        &tree.person().join(".agents/skills"),
        "review",
        "This file holds no header at all.\n",
    );
    let checked = source_skill(&tree.root.join("source/skills"), "mine", "review");
    let got = already_read(&tree.home(), Some(&tree.person()), &[checked]);
    assert!(
        got.is_empty(),
        "an unparseable skill is not already read: {got:?}"
    );
}

#[test]
fn a_symlinked_source_directory_resolves_under_the_target_name() {
    let tree = Tree::new();
    let logged = skill(
        &tree.person().join(".agents/skills"),
        "review",
        "review",
        "Reviews code.",
    );
    // The source entry links into the agents place: discovery loads the
    // link's target under the target's name, and the check reports the
    // target's logged path for the link.
    let link = tree.root.join("source/skills/review");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(tree.person().join(".agents/skills/review"), &link).unwrap();
    let got = already_read(
        &tree.home(),
        Some(&tree.person()),
        std::slice::from_ref(&link),
    );
    assert_eq!(got, BTreeMap::from([(link, logged)]));
}

#[test]
fn a_model_disabled_agents_skill_still_diverts() {
    let tree = Tree::new();
    let logged = write(
        &tree.person().join(".agents/skills"),
        "review",
        "---\nname: review\ndescription: Reviews code.\ndisable-model-invocation: true\n---\n\nBody.\n",
    );
    let checked = source_skill(&tree.root.join("source/skills"), "mine", "review");
    let got = already_read(
        &tree.home(),
        Some(&tree.person()),
        std::slice::from_ref(&checked),
    );
    // The disabled switch leaves the skill out of the listing, never out
    // of loading: discovery still reads it, so it still diverts.
    assert_eq!(got, BTreeMap::from([(checked, logged)]));
}

#[test]
fn a_repository_winner_does_not_stop_the_diversion() {
    let tree = Tree::new();
    skill(
        &tree.top().join(".agents/skills"),
        "review",
        "review",
        "Repository copy.",
    );
    let logged = skill(
        &tree.person().join(".agents/skills"),
        "review",
        "review",
        "Personal copy.",
    );
    // The repository wins discovery, but the personal copy is still
    // already read and so the source directory still diverts.
    let checked = source_skill(&tree.root.join("source/skills"), "mine", "review");
    let got = already_read(
        &tree.home(),
        Some(&tree.person()),
        std::slice::from_ref(&checked),
    );
    assert_eq!(got, BTreeMap::from([(checked, logged)]));
}

#[test]
fn a_fiber_home_legacy_skill_does_not_divert() {
    let tree = Tree::new();
    skill(&tree.home().join("skills"), "review", "review", "My copy.");
    // Fiber home's legacy `skills/` is not a personal discovery place.
    let checked = source_skill(&tree.root.join("source/skills"), "mine", "review");
    let got = already_read(&tree.home(), Some(&tree.person()), &[checked]);
    assert!(
        got.is_empty(),
        "a Fiber-home legacy copy is not already read: {got:?}"
    );
}

#[test]
fn a_shared_header_name_diverts_to_a_logged_path() {
    let tree = Tree::new();
    let first = skill(
        &tree.person().join(".agents/skills"),
        "aaa",
        "review",
        "First.",
    );
    let second = skill(
        &tree.person().join(".agents/skills"),
        "zzz",
        "review",
        "Second.",
    );
    // docs/system-prompt.md sets precedence between sources, not order
    // within one source: either logged path counts, so the check passes
    // whichever copy discovery would load.
    let checked = source_skill(&tree.root.join("source/skills"), "mine", "review");
    let got = already_read(
        &tree.home(),
        Some(&tree.person()),
        std::slice::from_ref(&checked),
    );
    let logged = got.get(&checked).expect("the checked dir diverts");
    assert!(
        logged == &first || logged == &second,
        "the logged path is one discovery read: {got:?}",
    );
}

#[test]
fn a_missing_person_home_diverts_nothing() {
    let tree = Tree::new();
    let checked = source_skill(&tree.root.join("source/skills"), "mine", "review");
    let got = already_read(&tree.home(), None, &[checked]);
    assert!(got.is_empty(), "no personal place is read: {got:?}");
}

#[test]
fn a_repo_only_skill_does_not_divert() {
    let tree = Tree::new();
    skill(
        &tree.top().join(".agents/skills"),
        "solo",
        "solo",
        "Repo skill.",
    );
    // The repository is no personal source: only Fiber home and the
    // person's home decide.
    let checked = source_skill(&tree.root.join("source/skills"), "mine", "solo");
    let got = already_read(&tree.home(), Some(&tree.person()), &[checked]);
    assert!(got.is_empty(), "a repo skill is not already read: {got:?}");
}

#[test]
fn a_two_mebibyte_valid_pair_diverts_through_the_unbounded_read() {
    let tree = Tree::new();
    let body = "x".repeat(2 * 1024 * 1024);
    let agents_text = format!("---\nname: review\ndescription: Reviews code.\n---\n\n{body}");
    let logged = write(
        &tree.person().join(".agents/skills"),
        "review",
        &agents_text,
    );
    let source_text = format!("---\nname: review\ndescription: Source skill.\n---\n\n{body}");
    let checked = tree.root.join("source/skills/mine");
    write(&tree.root.join("source/skills"), "mine", &source_text);
    // Both sides exceed the import's 1 MiB file cap, which does not bind
    // this check: discovery reads them whole, so the pair still diverts.
    let got = already_read(
        &tree.home(),
        Some(&tree.person()),
        std::slice::from_ref(&checked),
    );
    assert_eq!(got, BTreeMap::from([(checked, logged)]));
}

#[test]
fn a_checked_dir_without_its_file_is_absent() {
    let tree = Tree::new();
    skill(
        &tree.person().join(".agents/skills"),
        "review",
        "review",
        "Reviews code.",
    );
    // A check-side read failure diverts nothing and fails nothing: the
    // entry follows the existing read path instead.
    let checked = tree.root.join("source/skills/mine");
    std::fs::create_dir_all(&checked).unwrap();
    let got = already_read(&tree.home(), Some(&tree.person()), &[checked]);
    assert!(
        got.is_empty(),
        "a missing file is not already read: {got:?}"
    );
}

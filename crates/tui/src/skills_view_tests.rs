//! Tests for `/skills`: one row per skill with its source and
//! visibility, the two switches writing `skills.disabled`, and the answer
//! matching its command (`docs/tui.md`, "Swapped views";
//! `docs/system-prompt.md`, "Skills"). Row order is not a contract, so
//! row checks find each row by its skill.

use std::path::{Path, PathBuf};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;

use super::{SkillEntry, Skills, Visibility, visibility};
use crate::configure::{SkillsDisabled, SwitchScope};
use crate::configure_fake::{Fake, SkillSwitched};
use crate::keys::{Edit, Key};
use crate::mouse::{Target, TargetId};
use crate::settings_view::{Act, Ctx};
use crate::swapped::{Spot, render};
use contract::events::{SkillInfo, SkillSource};

use crate::text;
use crate::theme::Role;

const ID: &str = "c_1";

/// One discovered skill, invocable and shadowing nothing.
fn skill(name: &str, description: &str, path: &str, source: SkillSource) -> SkillInfo {
    SkillInfo {
        name: name.to_owned(),
        description: description.to_owned(),
        path: path.to_owned(),
        source,
        extension: None,
        model_invocable: true,
        disabled: false,
        shadows: Vec::new(),
        shadowed_by: None,
    }
}

fn repository(name: &str) -> SkillInfo {
    skill(
        name,
        "Test first.",
        &format!("/w/.fiber/skills/{name}/SKILL.md"),
        SkillSource::Repository,
    )
}

/// A skill of `source` at `path`, with `extension` exactly when the
/// source is an extension.
fn sourced(name: &str, path: &str, source: SkillSource, extension: Option<&str>) -> SkillInfo {
    let mut info = skill(name, "Desc.", path, source);
    info.extension = extension.map(str::to_owned);
    info
}

/// The shadowed-source words for a winner shadowing `paths`.
fn shadowed_by(paths: &[String], infos: &[SkillInfo]) -> Option<Vec<String>> {
    super::shadow_sources(paths, infos)
}

fn personal(name: &str) -> SkillInfo {
    skill(
        name,
        "Mine.",
        &format!("/home/skills/{name}/SKILL.md"),
        SkillSource::Personal,
    )
}

/// An extension skill from `extension` that the model cannot load.
fn extension(name: &str, extension: &str) -> SkillInfo {
    let mut skill = skill(
        name,
        "Remember.",
        &format!("/ext/{extension}/skills/{name}/SKILL.md"),
        SkillSource::Extension,
    );
    skill.extension = Some(extension.to_owned());
    skill.model_invocable = false;
    skill
}

/// A built-in skill.
fn builtin(name: &str) -> SkillInfo {
    skill(
        name,
        "Built in.",
        &format!("/fiber/docs/skills/{name}/SKILL.md"),
        SkillSource::Builtin,
    )
}

/// A seam answering `off` for `skills.disabled`.
fn fake_with(off: SkillsDisabled) -> Fake {
    let fake = Fake::new(Vec::new());
    if let Ok(mut lists) = fake.skills_off.lock() {
        *lists = Ok(off);
    }
    fake
}

fn off(project: &[&str], everywhere: &[&str]) -> SkillsDisabled {
    SkillsDisabled {
        project: project.iter().map(|name| (*name).to_owned()).collect(),
        everywhere: everywhere.iter().map(|name| (*name).to_owned()).collect(),
    }
}

fn ctx(fake: &Fake) -> Ctx<'_> {
    Ctx {
        seam: fake,
        workspace: Path::new("/w"),
        canonical_workspace: None,
        home: None,
        widgets: Vec::new(),
        height: 22,
        width: 80,
        usage: None,
    }
}

/// The view over `fake` with `infos` answered.
fn opened(fake: &Fake, infos: &[SkillInfo]) -> Skills {
    let context = ctx(fake);
    let mut skills = Skills::open(ID.to_owned(), &context);
    skills.answered(ID, infos, &context);
    skills
}

/// Every row's cells joined.
fn rows(skills: &Skills, width: usize, height: usize) -> Vec<String> {
    let frame = skills.frame(width, height);
    frame
        .rows
        .into_iter()
        .enumerate()
        .filter(|(row, _)| matches!(skills.entries().get(*row), Some(SkillEntry::Skill(_))))
        .map(|(_, cells)| {
            cells
                .into_iter()
                .map(|(text, _, _)| text)
                .collect::<Vec<_>>()
                .join("")
        })
        .collect()
}

fn skill_row(skills: &Skills, name: &str) -> usize {
    skills
        .entries()
        .iter()
        .position(
            |entry| matches!(entry, SkillEntry::Skill(index) if skills.infos[*index].name == name),
        )
        .unwrap_or_else(|| panic!("missing skill {name:?}: {:?}", skills.entries()))
}

fn screen(skills: &Skills, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    render(
        &skills.frame(usize::from(width), usize::from(height)),
        area,
        &mut buf,
        &mut Vec::new(),
    );
    (0..height)
        .map(|y| buf_row(&buf, y, width))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn before_the_answer_it_says_reading_and_has_no_rows() {
    let fake = Fake::new(Vec::new());
    let skills = Skills::open(ID.to_owned(), &ctx(&fake));
    let frame = skills.frame(80, 22);
    assert_eq!(frame.rows.len(), 0);
    assert_eq!(frame.below, vec!["Reading the skills…".to_owned()]);
    assert_eq!(frame.title, "Skills");
}

#[test]
fn rows_show_source_and_visibility() {
    let fake = fake_with(off(&[], &[]));
    let skills = opened(
        &fake,
        &[
            repository("tdd"),
            personal("mine"),
            extension("recall", "memory"),
            builtin("built"),
        ],
    );
    let shown = rows(&skills, 80, 22);
    assert_eq!(shown.len(), 4, "one action row per skill: {shown:?}");
    for (name, mark) in [("tdd", "●"), ("mine", "●"), ("recall", "◌"), ("built", "●")] {
        let row = shown.iter().find(|row| row.contains(name)).expect(name);
        assert!(row.contains(mark), "{name}: {row:?}");
    }
    let screen = screen(&skills, 110, 24);
    for source in ["Repo", "Personal", "Extension · memory", "Built in"] {
        assert!(screen.contains(source), "{source}: {screen}");
    }
}

#[test]
fn skills_screen_groups_sources_and_sorts_names_within_each_group() {
    let fake = fake_with(off(&[], &[]));
    let skills = opened(
        &fake,
        &[
            personal("z-personal"),
            repository("z-repo"),
            extension("z-extension-skill", "zeta"),
            builtin("built-skill"),
            repository("a-repo"),
            personal("a-personal"),
            extension("a-extension-skill", "alpha"),
        ],
    );
    let area = Rect::new(0, 0, 110, 24);
    let mut buf = Buffer::empty(area);
    render(&skills.frame(110, 24), area, &mut buf, &mut Vec::new());
    let left_width = area.width / 2;
    let lines: Vec<_> = (0..area.height)
        .map(|y| {
            (0..left_width)
                .map(|x| buf[(x, y)].symbol().to_owned())
                .collect::<String>()
        })
        .collect();
    let expected = [
        "Repo",
        "a-repo",
        "z-repo",
        "Personal",
        "a-personal",
        "z-personal",
        "Extension · alpha",
        "a-extension-skill",
        "Extension · zeta",
        "z-extension-skill",
        "Built in",
        "built-skill",
    ];
    let positions: Vec<_> = expected
        .iter()
        .map(|needle| {
            lines
                .iter()
                .position(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("missing {needle:?}: {lines:#?}"))
        })
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "source groups and skill names are out of order: {lines:#?}"
    );
}

#[test]
fn skills_screen_marks_off_hidden_and_shadowed_state_without_double_counting() {
    let fake = fake_with(off(&["off-hidden"], &[]));
    let mut off_and_hidden = repository("off-hidden");
    off_and_hidden.model_invocable = false;
    let mut hidden = personal("declared-hidden");
    hidden.model_invocable = false;
    let mut shadowed = repository("shadowed");
    shadowed.shadowed_by = Some("/home/skills/shadowed/SKILL.md".to_owned());
    let skills = opened(
        &fake,
        &[off_and_hidden, hidden, shadowed, repository("visible")],
    );
    let area = Rect::new(0, 0, 110, 24);
    let mut buf = Buffer::empty(area);
    render(&skills.frame(110, 24), area, &mut buf, &mut Vec::new());
    let screen = (0..area.height)
        .map(|y| buf_row(&buf, y, area.width))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(screen.contains("○ off-hidden"), "{screen}");
    assert!(screen.contains("◌ declared-hidden"), "{screen}");
    assert!(screen.contains("● visible"), "{screen}");
    assert!(screen.contains("● shadowed"), "{screen}");
    assert!(screen.contains("4 skills · 1 off · 1 hidden"), "{screen}");
}

#[test]
fn skills_screen_shows_markdown_in_the_detail_pane_with_overflow() {
    let mut body_lines = vec!["# The skill rule".to_owned()];
    body_lines.extend((0..12).map(|index| format!("## markdown line {index}")));
    let fake = text_fake(&body_lines.join("\n"));
    let skills = opened(&fake, &[repository("markdown")]);
    let area = Rect::new(0, 0, 110, 14);
    let mut buf = Buffer::empty(area);
    render(&skills.frame(110, 14), area, &mut buf, &mut Vec::new());
    let lines: Vec<_> = (0..area.height)
        .map(|y| buf_row(&buf, y, area.width))
        .collect();
    let screen = lines.join("\n");

    assert!(screen.contains("seen by the model"), "{screen}");
    assert!(
        screen.contains("/w/.fiber/skills/markdown/SKILL.md"),
        "{screen}"
    );
    let rule = lines
        .iter()
        .position(|line| line.contains("rule"))
        .expect("the detail pane names the rule row");
    let text = lines
        .iter()
        .position(|line| line.contains("The skill rule"))
        .expect("the skill Markdown is rendered");
    assert!(rule < text, "the rule row precedes the text: {screen}");
    assert!(
        screen.contains("↓ ") && screen.contains("more lines"),
        "{screen}"
    );
}

#[test]
fn skills_screen_opens_shadowed_text_and_esc_returns_to_its_parent() {
    let personal_path = "/home/skills/old/SKILL.md";
    let builtin_path = "/fiber/docs/skills/old/SKILL.md";
    let mut winner = repository("winner");
    winner.shadows = vec![builtin_path.to_owned(), personal_path.to_owned()];
    let mut personal = sourced("old-personal", personal_path, SkillSource::Personal, None);
    personal.shadowed_by = Some(winner.path.clone());
    let mut builtin = sourced("old-builtin", builtin_path, SkillSource::Builtin, None);
    builtin.shadowed_by = Some(winner.path.clone());
    let fake = text_fake("# Skill text");
    let mut skills = opened(&fake, &[winner, personal, builtin]);
    let area = Rect::new(0, 0, 110, 24);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&skills.frame(110, 24), area, &mut buf, &mut targets);
    let before = (0..area.height)
        .map(|y| buf_row(&buf, y, area.width))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        before.contains("⤳ shadows personal old-personal"),
        "{before}"
    );
    assert!(
        before.find(personal_path) < before.find(builtin_path),
        "{before}"
    );
    let shadow_row = skill_row(&skills, "winner");
    let target = targets
        .iter()
        .find(|target| target.id == TargetId::View(Spot::Cell(shadow_row, 0)))
        .expect("the path and Enter hint are clickable");
    assert!(
        buf_row(&buf, target.rect.y, area.width).contains("Enter to read it"),
        "{before}"
    );

    skills.edit_key(&Edit::Right);
    assert!(matches!(skills.key(&Key::Enter, &ctx(&fake)), Act::Stay));
    let shadow = screen(&skills, 110, 24);
    assert!(shadow.contains(personal_path), "{shadow}");
    assert!(shadow.contains("Esc back"), "{shadow}");
    assert_eq!(
        skills.infos[skills.text.as_ref().expect("open skill text").info_index].name,
        "old-personal"
    );
    assert!(matches!(skills.key(&Key::Esc, &ctx(&fake)), Act::Stay));
    assert_eq!(
        skills.infos[skills.text.as_ref().expect("open skill text").info_index].name,
        "winner"
    );
    assert!(screen(&skills, 110, 24).contains("Esc close"));
}

#[test]
fn skills_filter_matches_names_and_descriptions_case_insensitively() {
    let fake = text_fake("# Body");
    let mut alpha = repository("alpha");
    alpha.description = "A Space Needle".to_owned();
    let skills = [alpha, personal("beta")];
    let mut view = opened(&fake, &skills);
    view.key(&Key::Char('/'), &ctx(&fake));
    assert!(screen(&view, 110, 24).contains("Type to search"));
    for char in "ALPHA".chars() {
        view.key(&Key::Char(char), &ctx(&fake));
    }
    let matched_name = screen(&view, 110, 24);
    assert!(matched_name.contains("alpha"), "{matched_name}");
    assert!(!matched_name.contains("beta"), "{matched_name}");
    view.key(&Key::Esc, &ctx(&fake));
    for char in "SPACE NEEDLE".chars() {
        view.key(&Key::Char(char), &ctx(&fake));
    }
    let matched_description = screen(&view, 110, 24);
    assert!(
        matched_description.contains("alpha"),
        "{matched_description}"
    );
    assert!(
        !matched_description.contains("beta"),
        "{matched_description}"
    );
    assert!(matches!(view.key(&Key::Esc, &ctx(&fake)), Act::Stay));
    assert!(screen(&view, 110, 24).contains("Personal"));
    assert!(matches!(view.key(&Key::Esc, &ctx(&fake)), Act::Stay));
    assert!(view.filter.is_none());
    assert!(matches!(view.key(&Key::Esc, &ctx(&fake)), Act::Close));
}

#[test]
fn skills_filter_shows_no_matches_and_esc_clears_then_closes_it() {
    let fake = text_fake("# Body");
    let mut view = opened(&fake, &[repository("alpha"), personal("beta")]);
    view.key(&Key::Char('/'), &ctx(&fake));
    for char in "missing".chars() {
        view.key(&Key::Char(char), &ctx(&fake));
    }
    let unmatched = screen(&view, 110, 24);
    assert!(unmatched.contains("No skills match."), "{unmatched}");
    assert!(!unmatched.contains("Repo"), "{unmatched}");
    assert!(!unmatched.contains("Personal"), "{unmatched}");
    assert!(matches!(view.key(&Key::Esc, &ctx(&fake)), Act::Stay));
    assert!(screen(&view, 110, 24).contains("alpha"));
    assert!(matches!(view.key(&Key::Esc, &ctx(&fake)), Act::Stay));
    assert!(view.filter.is_none());
    assert!(matches!(view.key(&Key::Esc, &ctx(&fake)), Act::Close));
}

#[test]
fn skills_text_scrolls_and_clamps_after_a_resize() {
    let body = (0..24)
        .map(|index| format!("## Markdown line {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let fake = text_fake(&body);
    let mut view = opened(&fake, &[repository("scroll")]);
    let narrow = Ctx {
        height: 12,
        width: 110,
        ..ctx(&fake)
    };
    for _ in 0..4 {
        view.key(&Key::PageDown, &narrow);
    }
    let scrolled = view.frame(110, 12);
    let scroll = scrolled
        .split_body
        .as_ref()
        .expect("wide split")
        .right_scroll;
    assert!(scroll > 0, "{scrolled:?}");
    let scrolled_screen = screen(&view, 110, 12);
    // `markdown::Writer::start` begins a block for each heading, and
    // `markdown::Writer::block` inserts a blank row between those blocks.
    assert!(
        scrolled_screen.contains("Markdown line 6"),
        "{scrolled_screen}"
    );
    let resized = view.frame(110, 24);
    let split = resized.split_body.as_ref().expect("wide split");
    assert!(split.right_scroll <= split.right_body.len().saturating_sub(1));
}

#[test]
fn skills_under_eighty_columns_keep_the_old_row_and_hide_the_pane() {
    let fake = text_fake("# Body");
    let mut long = repository("narrow");
    long.description = "A description that the narrow row must cut to fit.".to_owned();
    let view = opened(&fake, &[long]);
    let frame = view.frame(79, 24);
    assert!(frame.split_body.is_none());
    let line = frame.rows[1]
        .iter()
        .map(|(text, _, _)| text.as_str())
        .collect::<String>();
    assert!(line.contains("narrow"), "{line}");
    assert!(line.contains("[on]"), "{line}");
    assert!(line.contains("…"), "{line}");
    assert!(view.frame(80, 24).split_body.is_some());
}

#[test]
fn visibility_by_lists_shadowing_and_invocable() {
    // `off` wins over shadowing, shadowing over the header flag: off
    // lists, then shadowed, then invocable.
    for (invocable, listed, shadowed_by, want) in [
        (true, &[][..], false, Visibility::Model),
        (true, &["tdd"][..], false, Visibility::Off),
        (false, &[][..], false, Visibility::PersonOnly),
        (true, &[][..], true, Visibility::Shadowed),
        (true, &["tdd"][..], true, Visibility::Off),
    ] {
        let mut skill = repository("tdd");
        skill.model_invocable = invocable;
        if shadowed_by {
            skill.shadowed_by = Some("/home/skills/tdd/SKILL.md".to_owned());
        }
        for scope in [SwitchScope::Project, SwitchScope::Everywhere] {
            let off = match scope {
                SwitchScope::Project => off(listed, &[]),
                SwitchScope::Everywhere => off(&[], listed),
            };
            assert_eq!(visibility(&skill, &off), want, "{scope:?}");
        }
    }
    let fake = fake_with(off(&[], &[]));
    let skills = opened(&fake, &[repository("tdd")]);
    let shown = rows(&skills, 80, 22);
    assert!(shown[0].contains("●"), "{shown:?}");
}

#[test]
fn the_answers_disabled_is_ignored() {
    let fake = fake_with(off(&[], &[]));
    let mut skill = repository("tdd");
    skill.disabled = true;
    let skills = opened(&fake, &[skill]);
    let shown = rows(&skills, 80, 22);
    assert!(shown[0].contains("●"), "{shown:?}");
}

#[test]
fn off_and_shadowed_rows_read_hidden() {
    let fake = fake_with(off(&["tdd"], &[]));
    let skills = opened(&fake, &[repository("tdd")]);
    let shown = rows(&skills, 80, 22);
    assert!(shown[0].contains("○"), "{shown:?}");
    let fake = fake_with(off(&[], &[]));
    let mut shadowed = personal("tdd");
    shadowed.shadowed_by = Some("/w/.fiber/skills/tdd/SKILL.md".to_owned());
    let skills = opened(&fake, &[shadowed]);
    let shown = rows(&skills, 80, 22);
    assert!(shown[0].contains("●"), "{shown:?}");
    assert!(shown[0].contains("shadowed"), "{shown:?}");
}

/// Discovery fixtures for the shadow-source resolver: one skill per
/// source, all named `review`.
fn shadow_infos() -> Vec<SkillInfo> {
    vec![
        sourced(
            "review",
            "/fiber/docs/skills/review/SKILL.md",
            SkillSource::Builtin,
            None,
        ),
        sourced(
            "review",
            "/ext/review-kit/skills/review/SKILL.md",
            SkillSource::Extension,
            Some("review-kit"),
        ),
        sourced(
            "review",
            "/home/skills/review/SKILL.md",
            SkillSource::Personal,
            None,
        ),
        sourced(
            "review",
            "/w/.fiber/skills/review/SKILL.md",
            SkillSource::Repository,
            None,
        ),
    ]
}

#[test]
fn shadow_sources_names_one_source() {
    let infos = shadow_infos();
    let paths = vec!["/home/skills/review/SKILL.md".to_owned()];
    assert_eq!(
        shadowed_by(&paths, &infos),
        Some(vec!["personal".to_owned()])
    );
}

#[test]
fn shadow_sources_orders_repo_personal_extensions_then_builtin() {
    // Shuffled discovery order must not move the words: repo, personal,
    // extensions by extension name, then built in (`docs/tui.md`, "Swapped views").
    // Enter lists the same sources with their paths (`docs/tui.md`, "Swapped views").
    let infos = shadow_infos();
    let paths = vec![
        "/fiber/docs/skills/review/SKILL.md".to_owned(),
        "/ext/review-kit/skills/review/SKILL.md".to_owned(),
        "/home/skills/review/SKILL.md".to_owned(),
        "/w/.fiber/skills/review/SKILL.md".to_owned(),
    ];
    assert_eq!(
        shadowed_by(&paths, &infos),
        Some(vec![
            "repo".to_owned(),
            "personal".to_owned(),
            "review-kit".to_owned(),
            "built in".to_owned(),
        ])
    );
}

#[test]
fn shadow_sources_orders_extensions_by_name() {
    // Extensions list by extension name (`docs/tui.md`, "Swapped views").
    let infos = vec![
        sourced(
            "review",
            "/ext/zeta/skills/review/SKILL.md",
            SkillSource::Extension,
            Some("zeta"),
        ),
        sourced(
            "review",
            "/ext/alpha/skills/review/SKILL.md",
            SkillSource::Extension,
            Some("alpha"),
        ),
    ];
    let paths = vec![
        "/ext/zeta/skills/review/SKILL.md".to_owned(),
        "/ext/alpha/skills/review/SKILL.md".to_owned(),
    ];
    assert_eq!(
        shadowed_by(&paths, &infos),
        Some(vec!["alpha".to_owned(), "zeta".to_owned()])
    );
}

#[test]
fn shadow_sources_lists_two_paths_from_one_source_once() {
    // Each source lists once, however many paths map to it
    // (`docs/tui.md`, "Swapped views").
    let infos = vec![
        sourced(
            "review",
            "/home/skills/review/SKILL.md",
            SkillSource::Personal,
            None,
        ),
        sourced(
            "review",
            "/home/.agents/skills/review/SKILL.md",
            SkillSource::Personal,
            None,
        ),
    ];
    let paths = vec![
        "/home/skills/review/SKILL.md".to_owned(),
        "/home/.agents/skills/review/SKILL.md".to_owned(),
    ];
    assert_eq!(
        shadowed_by(&paths, &infos),
        Some(vec!["personal".to_owned()])
    );
}

#[test]
fn shadow_sources_omits_the_clause_unless_every_path_resolves() {
    // An unresolved path leaves out the whole clause (`docs/tui.md`, "Swapped views").
    let infos = shadow_infos();
    assert_eq!(
        shadowed_by(&["/nowhere/review/SKILL.md".to_owned()], &infos),
        None,
        "an unresolvable path leaves out the whole clause"
    );
    assert_eq!(
        shadowed_by(
            &[
                "/home/skills/review/SKILL.md".to_owned(),
                "/nowhere/review/SKILL.md".to_owned(),
            ],
            &infos,
        ),
        None,
        "one unresolvable path drops even a resolvable list"
    );
    assert_eq!(shadowed_by(&[], &infos), None, "no shadows, no clause");
}

#[test]
fn shadow_sources_treats_a_nameless_extension_as_unresolved() {
    // A nameless extension entry is unresolved, so the row leaves out the
    // whole clause (`docs/tui.md`, "Swapped views").
    let infos = vec![sourced(
        "review",
        "/ext/nameless/skills/review/SKILL.md",
        SkillSource::Extension,
        None,
    )];
    assert_eq!(
        shadowed_by(&["/ext/nameless/skills/review/SKILL.md".to_owned()], &infos),
        None,
        "a malformed extension entry drops the whole clause"
    );
}

#[test]
fn colliding_extension_names_keep_their_kind() {
    // An extension named after another source keeps its kind, so the two
    // never read the same; any other extension reads as its bare name
    // (`docs/tui.md`, "Swapped views").
    for name in ["repo", "personal", "built in"] {
        let info = sourced(
            "a",
            &format!("/ext/{name}/skills/a/SKILL.md"),
            SkillSource::Extension,
            Some(name),
        );
        assert_eq!(super::source_word(&info), format!("extension {name}"));
    }
    let plain = sourced(
        "a",
        "/ext/memory/skills/a/SKILL.md",
        SkillSource::Extension,
        Some("memory"),
    );
    assert_eq!(super::source_word(&plain), "memory");
    assert_eq!(super::source_word(&repository("a")), "repo");
    assert_eq!(super::source_word(&personal("a")), "personal");
    assert_eq!(super::source_word(&builtin("a")), "built in");
}

#[test]
fn shadow_sources_lists_a_personal_source_and_a_personal_named_extension() {
    // Deduplication is by source identity, not by display word: a personal
    // skill and an extension named `personal` are two sources. The
    // `extension <name>` collision prefix is `docs/tui.md`, "Swapped views"; each
    // source lists once in precedence order (`docs/tui.md`, "Swapped views").
    let infos = vec![
        sourced(
            "review",
            "/home/skills/review/SKILL.md",
            SkillSource::Personal,
            None,
        ),
        sourced(
            "review",
            "/ext/personal/skills/review/SKILL.md",
            SkillSource::Extension,
            Some("personal"),
        ),
    ];
    let paths = vec![
        "/home/skills/review/SKILL.md".to_owned(),
        "/ext/personal/skills/review/SKILL.md".to_owned(),
    ];
    assert_eq!(
        shadowed_by(&paths, &infos),
        Some(vec!["personal".to_owned(), "extension personal".to_owned()])
    );
}

/// A repository winner shadowing a personal, a long-named extension and a
/// built-in skill, all named `review`.
fn long_shadowed_view(fake: &Fake) -> Skills {
    let mut win = repository("review");
    win.description = "Checks a diff.".to_owned();
    win.shadows = vec![
        "/home/skills/review/SKILL.md".to_owned(),
        "/ext/review-kit/skills/review/SKILL.md".to_owned(),
        "/fiber/docs/skills/review/SKILL.md".to_owned(),
    ];
    let infos = vec![
        win,
        sourced(
            "review",
            "/home/skills/review/SKILL.md",
            SkillSource::Personal,
            None,
        ),
        sourced(
            "review",
            "/ext/review-kit/skills/review/SKILL.md",
            SkillSource::Extension,
            Some("review-kit"),
        ),
        sourced(
            "review",
            "/fiber/docs/skills/review/SKILL.md",
            SkillSource::Builtin,
            None,
        ),
    ];
    opened(fake, &infos)
}

#[test]
fn narrow_rows_cut_the_description_then_the_name_then_the_source() {
    // `repository("review")` is `review · Test first. · repo · seen`.
    let fake = fake_with(off(&[], &[]));
    let skills = opened(&fake, &[repository("review")]);
    // Only the description gives: the name and the source stay whole
    // while the description ends in `…`.
    let row = &rows(&skills, 79, 22)[0];
    assert!(row.contains("review · Test firs… · repo · seen"), "{row:?}");
    assert_eq!(row.matches("[on]").count(), 2, "{row:?}");
    assert!(text::width(row) <= 73, "{row:?}");
    // With the description gone, the name is cut while the source stays
    // whole.
    let row = &rows(&skills, 67, 22)[0];
    assert!(row.contains("rev… ·  · repo · seen"), "{row:?}");
    assert_eq!(row.matches("[on]").count(), 2, "{row:?}");
    assert!(text::width(row) <= 61, "{row:?}");
    // Last the source itself ends in `…`; both switches are still whole.
    let row = &rows(&skills, 62, 22)[0];
    assert!(row.contains("re… · seen"), "{row:?}");
    assert!(!row.contains("repo"), "{row:?}");
    assert_eq!(row.matches("[on]").count(), 2, "{row:?}");
    assert!(text::width(row) <= 56, "{row:?}");
}

#[test]
fn a_long_shadow_list_is_cut_after_the_switches() {
    let fake = fake_with(off(&[], &[]));
    let skills = long_shadowed_view(&fake);
    let row = &rows(&skills, 79, 22)[0];
    // The narrow fallback keeps the switches ahead of the cut shadow clause.
    let everywhere = row.find("everywhere").expect("switches first");
    let shadows = row.find("shadows").expect("the clause");
    assert!(shadows > everywhere, "{row:?}");
    assert!(row.contains("shadows"), "{row:?}");
    assert!(row.ends_with("…"), "{row:?}");
    assert_eq!(row.matches("[on]").count(), 2, "{row:?}");
    assert!(text::width(row) <= 98, "{row:?}");
}

#[test]
fn the_shadows_clause_drops_out_below_its_minimum() {
    let fake = fake_with(off(&[], &[]));
    let skills = long_shadowed_view(&fake);
    // At 67 columns the fixed fields and both switches leave exactly the
    // ` · shadows …` minimum, so the clause stays as that minimum.
    let kept = &rows(&skills, 71, 22)[0];
    assert!(kept.contains("shadows"), "{kept:?}");
    assert!(kept.ends_with("…"), "{kept:?}");
    assert_eq!(kept.matches("[on]").count(), 2, "{kept:?}");
    assert!(text::width(kept) <= 65, "{kept:?}");
    // One column narrower leaves less than the minimum, so the clause is
    // left out and the switches stay whole.
    let dropped = &rows(&skills, 70, 22)[0];
    assert!(!dropped.contains("shadows"), "{dropped:?}");
    assert_eq!(dropped.matches("[on]").count(), 2, "{dropped:?}");
    assert!(text::width(dropped) <= 64, "{dropped:?}");
}

#[test]
fn a_long_own_source_is_cut_last_with_switches_whole() {
    let fake = fake_with(off(&[], &[]));
    let mut info = sourced(
        "review",
        "/ext/a-very-long-extension-name/skills/review/SKILL.md",
        SkillSource::Extension,
        Some("a-very-long-extension-name"),
    );
    info.description = "Checks a diff.".to_owned();
    let skills = opened(&fake, &[info]);
    // The description and the name are gone before the long source is
    // touched.
    let row = &rows(&skills, 79, 22)[0];
    assert!(row.contains("a-very-long-extensi… · seen"), "{row:?}");
    assert!(!row.contains("Checks a"), "{row:?}");
    assert_eq!(row.matches("[on]").count(), 2, "{row:?}");
    assert!(text::width(row) <= 79, "{row:?}");
    // Narrower still, the source itself ends in `…`.
    let row = &rows(&skills, 68, 22)[0];
    assert!(row.contains("a-very-l… · seen"), "{row:?}");
    assert_eq!(row.matches("[on]").count(), 2, "{row:?}");
    assert!(text::width(row) <= 68, "{row:?}");
}

#[test]
fn selected_skill_markdown_and_shadows_show_in_detail_pane() {
    let fake = text_fake("Test first.");
    let mut one = repository("tdd");
    let shadow = personal("old");
    one.shadows = vec![shadow.path.clone()];
    let mut skills = opened(&fake, &[one, shadow]);
    skills.key(&Key::Enter, &ctx(&fake));
    let split = skills.frame(80, 22).split_body.expect("wide detail pane");
    assert!(
        split
            .right_body
            .iter()
            .flatten()
            .any(|cell| cell.0.contains("Test first.")),
        "{split:?}"
    );

    assert!(
        split
            .right_header
            .iter()
            .flatten()
            .any(|cell| cell.0.contains("shadows")),
        "{split:?}"
    );
    assert!(
        split
            .right_header
            .iter()
            .flatten()
            .any(|cell| cell.0.contains("/home/skills/old/SKILL.md")),
        "{split:?}"
    );

    let mut hidden = personal("tdd");
    hidden.shadowed_by = Some("/w/.fiber/skills/tdd/SKILL.md".to_owned());
    let skills = opened(&fake, &[hidden]);
    let split = skills.frame(80, 22).split_body.expect("wide detail pane");
    assert!(
        split
            .right_header
            .iter()
            .flatten()
            .any(|cell| cell.0 == "tdd"),
        "{split:?}"
    );
    assert!(
        rows(&skills, 80, 22)
            .iter()
            .any(|row| row.contains("shadowed")),
        "{}",
        screen(&skills, 80, 22)
    );
}

/// A winner shadowing `n` skills, selected.
fn shadowed_view(fake: &Fake, n: usize) -> Skills {
    let winner = "/w/.fiber/skills/tdd/SKILL.md";
    let mut infos = vec![repository("tdd")];
    let mut shadows = Vec::new();
    for index in 0..n {
        let path = format!("/home/skills/tdd-{index}/SKILL.md");
        shadows.push(path);
    }
    infos[0].shadows = shadows.clone();
    for (index, path) in shadows.iter().enumerate() {
        let mut shadowed = skill(
            &format!("tdd-{index}"),
            "Mine.",
            path,
            SkillSource::Personal,
        );
        shadowed.shadowed_by = Some(winner.to_owned());
        infos.push(shadowed);
    }
    let skills = opened(fake, &infos);
    let frame = skills.frame(80, 24);
    assert!(
        frame
            .rows
            .iter()
            .flatten()
            .any(|cell| cell.0.contains("tdd"))
    );
    skills
}

#[test]
fn many_shadows_keep_rows_shown_and_navigable() {
    for said in [
        vec!["Reaches the model at the next turn start.".to_owned()],
        vec!["config.json: not JSON".to_owned()],
    ] {
        let fake = fake_with(off(&[], &[]));
        let mut skills = shadowed_view(&fake, 30);
        skills.said = said.clone();
        for height in [24, 6, 5, 4, 3] {
            let frame = skills.frame(80, height);
            assert!(frame.below.len() <= 1, "height {height}: {frame:?}");
            if let Some(message) = frame.below.first() {
                assert_eq!(message, &said[0], "height {height}");
            }

            let area = Rect::new(0, 0, 80, u16::try_from(height).unwrap_or(u16::MAX));
            let mut buf = Buffer::empty(area);
            let mut targets = Vec::new();
            render(&frame, area, &mut buf, &mut targets);
            let has_row_target = targets
                .iter()
                .any(|target| matches!(target.id, TargetId::View(Spot::Row(_))));
            for target in &targets {
                if let TargetId::View(Spot::Row(at)) = target.id {
                    assert!(
                        frame.rows.get(at).is_some_and(|cells| cells
                            .iter()
                            .any(|(_, spot, _)| matches!(spot, Some(Spot::Row(_))))),
                        "height {height}"
                    );
                }
            }
            if height == 24 {
                assert!(
                    has_row_target,
                    "the full-height list remains clickable: {frame:?}"
                );
            }
        }
        let frame = skills.frame(80, 5);
        assert!(frame.below.len() <= 1, "{frame:?}");
        if let Some(message) = frame.below.first() {
            assert_eq!(message, &said[0], "{frame:?}");
        }
    }
    let fake = fake_with(off(&[], &[]));
    let mut skills = shadowed_view(&fake, 30);
    skills.said = vec!["Reaches the model at the next turn start.".to_owned()];
    let before = skills.list.selected();
    skills.key(&Key::Down, &ctx(&fake));
    assert_eq!(skills.list.selected(), skill_row(&skills, "tdd-0"));
    skills.key(&Key::Up, &ctx(&fake));
    assert_eq!(skills.list.selected(), before);
    // At a height fitting one row the frames follow the selection: the
    // navigation happens at that height, so the list scrolls to it.
    let mut skills = shadowed_view(&fake, 30);
    skills.said = vec!["Reaches the model at the next turn start.".to_owned()];
    let narrow = Ctx {
        height: 7,
        ..ctx(&fake)
    };
    skills.reread(&narrow);
    let winner = skills.list.selected();
    let frame = skills.frame(80, 7);
    assert!(frame_has_row(&frame, 7, winner), "{frame:?}");
    skills.key(&Key::Down, &narrow);
    let next = skill_row(&skills, "tdd-0");
    assert_eq!(skills.list.selected(), next);
    let frame = skills.frame(80, 7);
    assert!(frame_has_row(&frame, 7, next), "{frame:?}");
    skills.key(&Key::Up, &narrow);
    assert_eq!(skills.list.selected(), winner);
    let frame = skills.frame(80, 7);
    assert!(frame_has_row(&frame, 7, winner), "{frame:?}");
}

/// Whether `frame` built for `height` draws row `at` with its click
/// target: rendered at that height, so paging applies.
fn frame_has_row(frame: &crate::swapped::Frame, height: usize, at: usize) -> bool {
    let area = Rect::new(0, 0, 80, u16::try_from(height).unwrap_or(u16::MAX));
    let mut buf = Buffer::empty(area);
    let mut targets: Vec<Target> = Vec::new();
    render(frame, area, &mut buf, &mut targets);
    targets
        .iter()
        .any(|target| target.id == TargetId::View(Spot::Row(at)))
}

#[test]
fn only_the_answer_to_its_id_fills_the_view() {
    let fake = Fake::new(Vec::new());
    let context = ctx(&fake);
    let mut skills = Skills::open(ID.to_owned(), &context);
    skills.answered("c_2", &[repository("tdd")], &context);
    assert_eq!(skills.frame(79, 22).rows.len(), 0);
    skills.answered(ID, &[repository("tdd")], &context);
    assert_eq!(skills.frame(79, 22).rows.len(), 2);
}

#[test]
fn a_rejection_shows_its_message_only_for_its_id() {
    let fake = Fake::new(Vec::new());
    let context = ctx(&fake);
    let mut skills = Skills::open(ID.to_owned(), &context);
    skills.rejected("c_2", "busy");
    assert_eq!(
        skills.frame(80, 22).below,
        vec!["Reading the skills…".to_owned()]
    );
    skills.rejected(ID, "busy");
    assert_eq!(skills.frame(80, 22).below, vec!["busy".to_owned()]);
}

#[test]
fn a_failed_lists_read_says_why_and_the_rows_still_show() {
    let fake = Fake::new(Vec::new());
    if let Ok(mut lists) = fake.skills_off.lock() {
        *lists = Err(crate::configure::ConfigureError {
            code: contract::ErrorCode::IoFailed,
            message: "config.json: not JSON".to_owned(),
        });
    }
    let context = ctx(&fake);
    let mut skills = Skills::open(ID.to_owned(), &context);
    skills.answered(ID, &[repository("tdd")], &context);
    let frame = skills.frame(80, 22);
    assert!(frame.below.contains(&"config.json: not JSON".to_owned()));
}

#[test]
fn esc_closes() {
    let fake = Fake::new(Vec::new());
    let mut skills = opened(&fake, &[repository("tdd")]);
    assert!(matches!(skills.key(&Key::Esc, &ctx(&fake)), Act::Close));
}

#[test]
fn selection_clamps_two_past_the_end() {
    let fake = Fake::new(Vec::new());
    let mut skills = opened(
        &fake,
        &[
            repository("a"),
            repository("b"),
            repository("c"),
            repository("d"),
        ],
    );
    let first = skill_row(&skills, "a");
    let last = skill_row(&skills, "d");
    skills.click(Spot::Row(last + 2), &ctx(&fake));
    assert_eq!(
        skills.list.selected(),
        first,
        "a click beyond the last action is ignored"
    );
    skills.click(Spot::Row(last), &ctx(&fake));
    assert_eq!(skills.list.selected(), last);
    let context = Ctx {
        height: 4,
        ..ctx(&fake)
    };
    skills.click(Spot::Row(0), &context);
    assert_eq!(
        skills.list.selected(),
        last,
        "a group heading is not selectable"
    );
    skills.key(&Key::PageDown, &context);
    assert!(skills.list.selected() <= last);
    assert!(matches!(
        skills.entries().get(skills.list.selected()),
        Some(SkillEntry::Skill(_))
    ));
}

/// The switches asked for so far.
fn switched(fake: &Fake) -> Vec<(std::path::PathBuf, String, SwitchScope, bool)> {
    fake.skill_switched
        .lock()
        .map(|switched| {
            switched
                .iter()
                .map(|(workspace, name, scope, on)| (workspace.clone(), name.clone(), *scope, *on))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_switch_click_selects_focuses_and_flips() {
    for (edit, row, at, scope) in [
        (Edit::Left, 0, 1, SwitchScope::Everywhere),
        (Edit::Right, 1, 0, SwitchScope::Project),
    ] {
        let fake = fake_with(off(&[], &[]));
        let mut skills = opened(&fake, &[repository("a"), repository("b")]);
        let name = if row == 0 { "a" } else { "b" };
        let skill_row = skill_row(&skills, name);
        skills.click(Spot::Row(skill_row), &ctx(&fake));
        skills.edit_key(&edit);
        skills.click(Spot::Switch { row: skill_row, at }, &ctx(&fake));
        let asked: Vec<SkillSwitched> = switched(&fake);
        assert_eq!(asked.len(), 1, "{edit:?}");
        assert_eq!(asked[0].2, scope, "{edit:?}");
        let frame = skills.frame(80, 22);
        assert!(
            frame.split_body.as_ref().is_some_and(|split| {
                split
                    .right_header
                    .iter()
                    .any(|row| row.iter().any(|cell| cell.0.contains("[off]")))
                    && split
                        .right_header
                        .iter()
                        .any(|row| row.iter().any(|cell| cell.0.contains("[on]")))
            }),
            "{frame:?}"
        );
        let frame = skills.frame(79, 22);
        let cells = &frame.rows[skill_row];
        let focused = if at == 0 { 2 } else { 5 };
        assert_eq!(
            cells[focused].0, "›",
            "the focused switch follows its row label: {frame:?}"
        );
    }
}

#[test]
fn left_and_right_cycle_through_row_and_both_switches() {
    let fake = fake_with(off(&[], &[]));
    let mut skills = opened(&fake, &[repository("tdd")]);
    skills.edit_key(&Edit::Left);
    skills.key(&Key::Char(' '), &ctx(&fake));
    assert!(
        switched(&fake)
            .iter()
            .any(|change| change.2 == SwitchScope::Everywhere)
    );

    let row_fake = fake_with(off(&[], &[]));
    let mut skills = opened(&row_fake, &[repository("tdd")]);
    skills.edit_key(&Edit::Right);
    skills.edit_key(&Edit::Left);
    skills.key(&Key::Char(' '), &ctx(&row_fake));
    assert!(switched(&row_fake).is_empty());
    assert_eq!(skills.frame(80, 22).title, "Skills");

    let row_fake = fake_with(off(&[], &[]));
    let mut skills = opened(&row_fake, &[repository("tdd")]);
    skills.edit_key(&Edit::Left);
    skills.edit_key(&Edit::Right);
    skills.key(&Key::Char(' '), &ctx(&row_fake));
    assert!(switched(&row_fake).is_empty());
    assert_eq!(skills.frame(80, 22).title, "Skills");
}

#[test]
fn space_and_row_click_open_the_selected_skill_text() {
    let fake = text_fake("Test first.");
    let mut by_space = opened(&fake, &[repository("tdd")]);
    by_space.key(&Key::Char(' '), &ctx(&fake));
    assert!(screen(&by_space, 80, 22).contains("Test first."));

    let mut by_click = opened(&fake, &[repository("tdd")]);
    let row = skill_row(&by_click, "tdd");
    by_click.click(Spot::Row(row), &ctx(&fake));
    assert!(screen(&by_click, 80, 22).contains("Test first."));
    assert!(switched(&fake).is_empty());
    by_click.key(&Key::Char(' '), &ctx(&fake));
    assert!(switched(&fake).is_empty());
}

#[test]
fn a_switch_rereads_and_says_next_turn_start() {
    let fake = fake_with(off(&[], &[]));
    let mut skills = opened(&fake, &[repository("tdd")]);
    skills.edit_key(&Edit::Right);
    skills.key(&Key::Char(' '), &ctx(&fake));
    let frame = skills.frame(80, 22);
    assert!(
        frame.split_body.as_ref().is_some_and(|split| {
            split.right_header.iter().any(|row| {
                row.iter().any(|cell| cell.0.contains("[off]"))
                    && row.iter().any(|cell| cell.0.contains("[on]"))
            })
        }),
        "{frame:?}"
    );
}

#[test]
fn space_on_an_empty_view_writes_nothing() {
    let fake = fake_with(off(&[], &[]));
    let mut skills = opened(&fake, &[]);
    skills.key(&Key::Char(' '), &ctx(&fake));
    assert!(switched(&fake).is_empty());
}

#[test]
fn a_shadowed_rows_switch_writes_its_name() {
    let winner = "/w/.fiber/skills/tdd/SKILL.md";
    let fake = fake_with(off(&[], &[]));
    let mut shadowed = personal("tdd");
    shadowed.shadowed_by = Some(winner.to_owned());
    let mut win = repository("tdd");
    win.shadows = vec!["/home/skills/tdd/SKILL.md".to_owned()];
    let mut skills = opened(&fake, &[win, shadowed]);
    let shadowed_row = skills
        .entries()
        .iter()
        .position(|entry| matches!(entry, SkillEntry::Skill(index) if *index == 1))
        .expect("personal shadowed skill row");
    skills.click(Spot::Row(shadowed_row), &ctx(&fake));
    skills.click(
        Spot::Switch {
            row: shadowed_row,
            at: 0,
        },
        &ctx(&fake),
    );
    assert_eq!(
        switched(&fake),
        vec![(
            Path::new("/w").to_path_buf(),
            "tdd".to_owned(),
            SwitchScope::Project,
            false
        )]
    );
    let frame = skills.frame(79, 22);
    assert!(
        frame
            .rows
            .iter()
            .flatten()
            .any(|cell| cell.0.contains("[off]")),
        "{frame:?}"
    );
}

#[test]
fn other_edits_do_nothing() {
    let fake = fake_with(off(&[], &[]));
    let mut skills = opened(&fake, &[repository("tdd")]);
    for edit in [
        Edit::ShiftEnter,
        Edit::CtrlJ,
        Edit::WordLeft,
        Edit::WordRight,
        Edit::DeleteWord,
        Edit::LineStart,
        Edit::LineEnd,
        Edit::Delete,
        Edit::Paste("x".to_owned()),
    ] {
        skills.edit_key(&edit);
    }
    skills.key(&Key::Char(' '), &ctx(&fake));
    assert!(switched(&fake).is_empty());
}

/// A seam answering `body` for every skill text.
fn text_fake(body: &str) -> Fake {
    let fake = fake_with(off(&[], &[]));
    if let Ok(mut texts) = fake.texts.lock() {
        *texts = Ok(body.to_owned());
    }
    fake
}

/// The view over `fake` with `infos` answered and the selected row's
/// text open.
fn entered(fake: &Fake, infos: &[SkillInfo]) -> Skills {
    let mut skills = opened(fake, infos);
    skills.key(&Key::Enter, &ctx(fake));
    skills
}

#[test]
fn enter_shows_the_text_and_esc_returns_then_closes() {
    let fake = text_fake("Test first.\nSecond line.");
    let mut skills = opened(&fake, &[repository("tdd")]);
    assert!(matches!(skills.key(&Key::Enter, &ctx(&fake)), Act::Stay));
    let frame = skills.frame(80, 22);
    assert_eq!(frame.title, "Skills");
    let split = frame.split_body.expect("wide view has a detail pane");
    assert!(
        split
            .right_header
            .iter()
            .any(|row| row.iter().any(|cell| cell.0 == "tdd"))
    );
    assert!(
        split
            .right_body
            .iter()
            .flatten()
            .any(|cell| cell.0.contains("Test first."))
    );
    assert!(matches!(skills.key(&Key::Esc, &ctx(&fake)), Act::Close));
}

#[test]
fn enter_on_a_read_error_stays_on_the_rows_with_the_message() {
    let fake = fake_with(off(&[], &[]));
    if let Ok(mut texts) = fake.texts.lock() {
        *texts = Err(crate::configure::ConfigureError {
            code: contract::ErrorCode::IoFailed,
            message: "Could not read /tdd/SKILL.md: gone.".to_owned(),
        });
    }
    let mut skills = opened(&fake, &[repository("tdd")]);
    assert!(matches!(skills.key(&Key::Enter, &ctx(&fake)), Act::Stay));
    let frame = skills.frame(80, 22);
    assert_eq!(frame.title, "Skills");
    assert_eq!(frame.rows.len(), 2, "source heading plus skill row");
    assert!(
        frame
            .below
            .contains(&"Could not read /tdd/SKILL.md: gone.".to_owned()),
        "{frame:?}"
    );
}

#[test]
fn enter_lists_every_shadow_path_before_the_text() {
    // Enter shows the text after every shadowed skill with its source and
    // path (`docs/tui.md`, "Swapped views"); unresolved paths keep the path-only
    // line.
    let fake = text_fake("The text.");
    let skills = entered(&fake, shadowed_infos(30).as_slice());
    let frame = skills.frame(80, 22);
    let split = frame.split_body.expect("wide view has a detail pane");
    let lines: Vec<String> = split
        .right_header
        .iter()
        .chain(split.right_body.iter())
        .map(|row| row.iter().map(|cell| cell.0.as_str()).collect())
        .collect();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("/home/skills/tdd-0/SKILL.md"))
    );
    assert!(lines.iter().any(|line| line.contains("The text.")));
}

#[test]
fn enter_lists_each_shadow_source_and_path_above_the_text() {
    // Shadow order is the winner's path order, not precedence order, and
    // every path gets its own line, including a repeated source. Enter
    // shows each shadowed skill's source and path (`docs/tui.md`, "Swapped views").
    // Precedence order, for contrast, is `docs/tui.md`, "Swapped views".
    let fake = text_fake("The text.");
    let mut win = repository("review");
    win.shadows = vec![
        "/fiber/docs/skills/review/SKILL.md".to_owned(),
        "/ext/review-kit/skills/review/SKILL.md".to_owned(),
        "/home/skills/review/SKILL.md".to_owned(),
        "/home/other/review/SKILL.md".to_owned(),
    ];
    let infos = vec![
        win,
        sourced(
            "review",
            "/fiber/docs/skills/review/SKILL.md",
            SkillSource::Builtin,
            None,
        ),
        sourced(
            "review",
            "/ext/review-kit/skills/review/SKILL.md",
            SkillSource::Extension,
            Some("review-kit"),
        ),
        sourced(
            "review",
            "/home/skills/review/SKILL.md",
            SkillSource::Personal,
            None,
        ),
        sourced(
            "review",
            "/home/other/review/SKILL.md",
            SkillSource::Personal,
            None,
        ),
    ];
    let skills = entered(&fake, &infos);
    let frame = skills.frame(80, 22);
    let split = frame.split_body.expect("wide view has a detail pane");
    let lines: Vec<String> = split
        .right_header
        .iter()
        .chain(split.right_body.iter())
        .map(|row| row.iter().map(|cell| cell.0.as_str()).collect())
        .collect();
    for path in [
        "/fiber/docs/skills/review/SKILL.md",
        "/ext/review-kit/skills/review/SKILL.md",
        "/home/skills/review/SKILL.md",
        "/home/other/review/SKILL.md",
    ] {
        assert!(
            lines.iter().any(|line| line.contains(path)),
            "{path}: {lines:?}"
        );
    }
    assert!(
        lines.iter().any(|line| line.contains("The text.")),
        "{lines:?}"
    );
}

#[test]
fn enter_renders_a_nameless_extension_shadow_path_only() {
    // A nameless extension entry is unresolved, as the row's whole-clause
    // omission treats it (`docs/tui.md`, "Swapped views"): the pane keeps
    // the path-only line rather than `shadows extension · <path>`.
    let fake = text_fake("The text.");
    let mut win = repository("review");
    win.shadows = vec!["/ext/nameless/skills/review/SKILL.md".to_owned()];
    let infos = vec![
        win,
        sourced(
            "review",
            "/ext/nameless/skills/review/SKILL.md",
            SkillSource::Extension,
            None,
        ),
    ];
    let skills = entered(&fake, &infos);
    let frame = skills.frame(80, 22);
    let split = frame.split_body.expect("wide view has a detail pane");
    assert!(split.right_header.iter().any(|row| {
        row.iter()
            .any(|cell| cell.0.contains("/ext/nameless/skills/review/SKILL.md"))
    }));
    assert!(
        split
            .right_body
            .iter()
            .flatten()
            .any(|cell| cell.0.contains("The text."))
    );
}

/// A winner shadowing `n` skills, without opening the view.
fn shadowed_infos(n: usize) -> Vec<SkillInfo> {
    let mut infos = vec![repository("tdd")];
    let mut shadows = Vec::new();
    for index in 0..n {
        shadows.push(format!("/home/skills/tdd-{index}/SKILL.md"));
    }
    infos[0].shadows = shadows;
    infos
}

#[test]
fn the_text_wraps_to_the_width() {
    let fake = text_fake(&"e".repeat(100));
    let skills = opened(&fake, &[repository("tdd")]);
    let narrow = skills
        .frame(80, 22)
        .split_body
        .expect("wide pane")
        .right_body
        .len();
    let wide = skills
        .frame(120, 22)
        .split_body
        .expect("wide pane")
        .right_body
        .len();
    assert!(
        narrow > wide,
        "right pane wraps less at 120 columns: {narrow} to {wide}"
    );
}

#[test]
fn a_new_width_rewraps_on_the_next_key() {
    let fake = text_fake(&"e".repeat(100));
    let mut skills = opened(&fake, &[repository("tdd")]);
    let narrow = skills
        .frame(80, 22)
        .split_body
        .expect("wide pane")
        .right_body
        .len();
    let wider = Ctx {
        width: 120,
        ..ctx(&fake)
    };
    skills.key(&Key::Down, &wider);
    let wide = skills
        .frame(120, 22)
        .split_body
        .expect("wide pane")
        .right_body
        .len();
    assert!(narrow > wide, "resized pane rewraps: {narrow} to {wide}");
}

#[test]
fn text_scrolls_and_clamps_two_past_the_end() {
    let body: Vec<String> = (0..24).map(|n| format!("line {n}")).collect();
    let fake = text_fake(&body.join("\n\n"));
    let mut skills = opened(&fake, &[repository("tdd")]);
    for _ in 0..30 {
        skills.key(&Key::PageDown, &ctx(&fake));
    }
    let frame = skills.frame(80, 22);
    let split = frame.split_body.expect("wide pane");
    assert!(split.right_scroll > 0, "PageDown scrolls Markdown");
    assert!(
        split.right_scroll < split.right_body.len(),
        "scroll is clamped"
    );
    for _ in 0..30 {
        skills.key(&Key::PageUp, &ctx(&fake));
    }
    assert_eq!(
        skills
            .frame(80, 22)
            .split_body
            .expect("wide pane")
            .right_scroll,
        0
    );
}

#[test]
fn ctrl_g_opens_the_selected_skill_md() {
    let fake = text_fake("Test first.");
    let mut skills = opened(&fake, &[repository("tdd")]);
    let file = PathBuf::from("/w/.fiber/skills/tdd/SKILL.md");
    assert!(matches!(
        skills.key(&Key::CtrlG, &ctx(&fake)),
        Act::Open(path) if path == file
    ));
    skills.key(&Key::Enter, &ctx(&fake));
    assert!(matches!(
        skills.key(&Key::CtrlG, &ctx(&fake)),
        Act::Open(path) if path == file
    ));
}

#[test]
fn ctrl_g_with_no_rows_opens_nothing() {
    let fake = Fake::new(Vec::new());
    let mut skills = opened(&fake, &[]);
    assert!(matches!(skills.key(&Key::CtrlG, &ctx(&fake)), Act::Stay));
}

#[test]
fn shortening_the_open_text_clamps_the_pane_and_keeps_the_row() {
    let body: Vec<String> = (0..24).map(|n| format!("line {n}")).collect();
    let fake = text_fake(&body.join("\n\n"));
    let mut skills = opened(&fake, &[repository("tdd")]);
    for _ in 0..20 {
        skills.key(&Key::PageDown, &ctx(&fake));
    }
    let selected = skills.list.selected();
    assert!(
        skills
            .frame(80, 22)
            .split_body
            .expect("wide pane")
            .right_scroll
            > 0
    );

    if let Ok(mut texts) = fake.texts.lock() {
        *texts = Ok("only".to_owned());
    }
    let narrow = Ctx {
        height: 6,
        ..ctx(&fake)
    };
    skills.reread(&narrow);
    assert_eq!(
        skills.list.selected(),
        selected,
        "the skill row is unchanged"
    );
    let split = skills.frame(80, 22).split_body.expect("wide pane");

    assert_eq!(split.right_scroll, 0);
    assert!(
        split
            .right_body
            .iter()
            .flatten()
            .any(|cell| cell.0 == "only")
    );
}

#[test]
fn rereading_the_same_skill_keeps_its_detail_scroll_position() {
    let body = (0..30)
        .map(|line| format!("## Markdown line {line}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let fake = text_fake(&body);
    let mut view = opened(&fake, &[repository("alpha")]);
    let short = Ctx {
        height: 12,
        ..ctx(&fake)
    };
    for _ in 0..5 {
        view.key(&Key::PageDown, &short);
    }
    let before = screen(&view, 110, 12);
    let scroll = view
        .frame(110, 12)
        .split_body
        .expect("wide detail pane")
        .right_scroll;
    assert!(scroll > 0, "the detail pane has scrolled: {before}");

    view.reread(&short);

    let after = screen(&view, 110, 12);
    assert_eq!(
        view.frame(110, 12)
            .split_body
            .expect("wide detail pane")
            .right_scroll,
        scroll,
        "rereading the same skill preserves its detail position"
    );
    assert_eq!(after, before, "the rendered view remains at the same line");
}

/// Four skills each with two details lines, so every selection shrinks
/// the frame.
fn detailed_infos() -> Vec<SkillInfo> {
    let mut infos = Vec::new();
    for name in ["a", "b", "c", "d"] {
        let mut info = repository(name);
        info.shadows = vec![format!("/home/skills/{name}/SKILL.md")];
        infos.push(info);
    }
    infos
}

#[test]
fn navigation_keeps_the_selected_row_visible_at_small_heights() {
    for height in [7usize, 6] {
        for key in [Key::PageDown, Key::Down] {
            let fake = fake_with(off(&[], &[]));
            let mut skills = opened(&fake, &detailed_infos());
            let context = Ctx {
                height,
                ..ctx(&fake)
            };
            assert_eq!(skills.list.selected(), skill_row(&skills, "a"));
            skills.key(&key, &context);
            let selected = skills.list.selected();
            assert!(selected > 0, "height {height} key {key:?}");
            let frame = skills.frame(80, height);
            assert!(
                frame_has_row(&frame, height, selected),
                "height {height} key {key:?} selected {selected} {frame:?}"
            );
            // Two past the last row clamps to it and stays visible.
            let rows = skills.frame(80, height).rows.len();
            skills.click(Spot::Row(rows + 1), &context);
            assert_eq!(skills.frame(80, height).title, "Skills");

            let frame = skills.frame(80, height);
            assert!(frame_has_row(&frame, height, selected));
            assert_eq!(
                skills.list.selected(),
                selected,
                "Esc leaves the selected row in place"
            );
        }
    }
}

#[test]
fn skills_text_80x24() {
    let fake = text_fake("Test first, then write the test.\nA second paragraph.");
    let mut win = repository("tdd");
    win.shadows = vec!["/home/skills/tdd/SKILL.md".to_owned()];
    let mut skills = opened(&fake, &[win]);
    skills.key(&Key::Enter, &ctx(&fake));
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    render(&skills.frame(80, 24), area, &mut buf, &mut Vec::new());
    let text: Vec<String> = (0..24)
        .map(|y| {
            (0..80)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();
    insta::assert_snapshot!("skills_text_80x24", text.join("\n"));
}

#[test]
fn skills_80x24() {
    let fake = fake_with(off(&[], &["built"]));
    let winner = "/w/.fiber/skills/tdd/SKILL.md";
    let mut win = repository("tdd");
    win.shadows = vec!["/home/skills/tdd/SKILL.md".to_owned()];
    let mut lost = personal("tdd");
    lost.shadowed_by = Some(winner.to_owned());
    let mut skills = opened(
        &fake,
        &[win, lost, extension("recall", "memory"), builtin("built")],
    );
    skills.key(&Key::Down, &ctx(&fake));
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    render(&skills.frame(80, 24), area, &mut buf, &mut Vec::new());
    let text: Vec<String> = (0..24)
        .map(|y| {
            (0..80)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();
    insta::assert_snapshot!("skills_80x24", text.join("\n"));
}

/// Row `y` of `buf` as text, `width` columns wide.
fn buf_row(buf: &Buffer, y: u16, width: u16) -> String {
    (0..width)
        .map(|x| buf[(x, y)].symbol().to_owned())
        .collect::<String>()
}

/// The rendered title and footer for `/skills` at 80 by 24.
fn rendered_title_and_footer(skills: &Skills) -> (String, String) {
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    render(&skills.frame(80, 24), area, &mut buf, &mut Vec::new());
    (
        buf_row(&buf, 0, 80).trim_end().to_owned(),
        buf_row(&buf, 23, 80).trim_end().to_owned(),
    )
}

#[test]
fn skills_rows_name_esc_close_only_in_the_footer() {
    let fake = Fake::new(Vec::new());
    let skills = opened(&fake, &[repository("tdd")]);
    let (title, footer) = rendered_title_and_footer(&skills);
    assert!(title.starts_with(" Skills  /skills"), "{title:?}");
    assert!(title.ends_with("1 skills"), "{title:?}");
    assert_eq!(
        skills.frame(80, 24).footer,
        "↑↓ move · ←→ switch · Enter/Space toggle · PgUp PgDn scroll text · / filter · Ctrl+G open file · Esc close"
    );
    assert_eq!(footer, "Ctrl+G open file · Esc close");
}

#[test]
fn skills_filter_footer_names_space_and_the_current_esc_action() {
    let fake = Fake::new(Vec::new());
    let mut skills = opened(&fake, &[repository("tdd")]);
    skills.key(&Key::Char('/'), &ctx(&fake));
    assert_eq!(
        skills.frame(80, 24).footer,
        "↑↓ move · ←→ query · Space type · Backspace erase · PgUp PgDn scroll text · Ctrl+G open file · Esc close"
    );

    skills.key(&Key::Char('a'), &ctx(&fake));
    assert_eq!(
        skills.frame(80, 24).footer,
        "↑↓ move · ←→ query · Space type · Backspace erase · PgUp PgDn scroll text · Ctrl+G open file · Esc cancel"
    );
    skills.key(&Key::Esc, &ctx(&fake));
    assert_eq!(
        skills.frame(80, 24).footer,
        "↑↓ move · ←→ query · Space type · Backspace erase · PgUp PgDn scroll text · Ctrl+G open file · Esc close"
    );
}

#[test]
fn skills_text_names_esc_back_only_in_the_footer() {
    let fake = text_fake("Skill text");
    let mut skills = opened(&fake, &[repository("tdd")]);
    skills.key(&Key::Enter, &ctx(&fake));
    let (title, footer) = rendered_title_and_footer(&skills);
    assert!(title.starts_with(" Skills  /skills"), "{title:?}");
    assert!(title.ends_with("1 skills"), "{title:?}");
    assert_eq!(footer, "Ctrl+G open file · Esc close");
}

#[test]
fn the_footer_esc_target_is_for_app_dispatch() {
    let fake = Fake::new(Vec::new());
    let mut skills = opened(&fake, &[repository("tdd")]);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&skills.frame(80, 24), area, &mut buf, &mut targets);
    let esc = targets
        .iter()
        .find(|target| target.id == TargetId::View(Spot::Esc))
        .expect("the footer draws Esc close");
    assert_eq!(
        crate::mouse::hit(&targets, esc.rect.x, esc.rect.y),
        Some(TargetId::View(Spot::Esc))
    );
    assert!(
        targets
            .iter()
            .all(|target| target.id != TargetId::View(Spot::Close))
    );
    assert!(matches!(skills.click(Spot::Esc, &ctx(&fake)), Act::Stay));
}

#[test]
fn clicking_the_text_footer_returns_to_the_rows() {
    let fake = text_fake("Skill text");
    let mut skills = opened(&fake, &[repository("tdd")]);
    skills.key(&Key::Enter, &ctx(&fake));
    assert!(matches!(skills.key(&Key::Esc, &ctx(&fake)), Act::Close));
}

#[test]
fn focused_skill_row_uses_surface_tint_and_accent_gutter() {
    let fake = fake_with(off(&[], &[]));
    let skills = opened(&fake, &[repository("focused")]);
    let frame = skills.frame(110, 24);
    let selected = skill_row(&skills, "focused");
    assert_eq!(frame.list.selected(), selected);
    assert!(frame.list.is_gutter());
    assert!(frame.list.has_surface_selection());

    let area = Rect::new(0, 0, 110, 24);
    let mut buf = Buffer::empty(area);
    render(&frame, area, &mut buf, &mut Vec::new());

    // The title and blank row take two lines; each entry takes one line.
    let y = u16::try_from(2 + selected - frame.list.top()).expect("a screen row");
    let mark = &buf[(2, y)];
    assert_eq!(mark.symbol(), "›");
    assert_eq!(mark.fg, Role::Accent.color());
    assert_eq!(mark.bg, Role::Surface.color());
    assert!(mark.modifier.contains(Modifier::BOLD));
    for x in 2..53 {
        assert_eq!(
            buf[(x, y)].bg,
            Role::Surface.color(),
            "selected row is not tinted at column {x}"
        );
        assert!(
            !buf[(x, y)].modifier.contains(Modifier::REVERSED),
            "selected row is inverted at column {x}"
        );
    }
}

#[test]
fn initial_frame_selects_the_first_skill() {
    let winner = "/w/.fiber/skills/review/SKILL.md";
    let mut win = repository("review");
    win.description = "Checks a diff.".to_owned();
    win.shadows = vec![
        "/home/skills/review/SKILL.md".to_owned(),
        "/ext/review-kit/skills/review/SKILL.md".to_owned(),
        "/fiber/docs/skills/review/SKILL.md".to_owned(),
    ];
    let mut shadowed = personal("review");
    shadowed.shadowed_by = Some(winner.to_owned());
    let mut kit = extension("review", "review-kit");
    kit.shadowed_by = Some(winner.to_owned());
    let mut docs = builtin("review");
    docs.shadowed_by = Some(winner.to_owned());
    let fake = fake_with(off(&[], &["notes"]));
    let skills = opened(&fake, &[win, shadowed, kit, docs, repository("notes")]);
    let frame = skills.frame(160, 22);
    assert_eq!(frame.rows.len(), 9);
    assert_eq!(
        frame.list.selected(),
        1,
        "first actionable skill is selected"
    );
    assert!(frame.list.is_gutter());
    assert!(
        frame_has_row(&frame, 22, 1),
        "the first skill row is actionable"
    );
    assert!(frame.split_body.as_ref().is_some_and(|split| {
        split
            .right_header
            .iter()
            .any(|row| row.iter().any(|cell| cell.0 == "notes"))
    }));
}

#[test]
fn an_unresolvable_shadow_path_leaves_the_row_without_a_clause() {
    let mut win = repository("review");
    win.shadows = vec!["/nowhere/review/SKILL.md".to_owned()];
    let fake = fake_with(off(&[], &[]));
    let skills = opened(&fake, &[win]);
    let frame = skills.frame(160, 22);
    assert!(
        !frame.rows[0]
            .iter()
            .any(|(text, _, _)| text.contains("shadows")),
        "{frame:?}"
    );
}

#[test]
fn resize_redraws_rows_details_and_text_at_the_new_width() {
    let description = "A description long enough to cut when the view narrows to sixty-four.";
    let fake = fake_with(off(&["b"], &[]));
    let mut a = repository("a");
    a.description = description.to_owned();
    let skills = opened(&fake, &[a, repository("b")]);
    let full = skills.frame(80, 22);
    assert!(full.split_body.is_some());
    let narrow = rows(&skills, 68, 22);
    let row = narrow.iter().find(|row| row.contains("a")).expect("a row");
    assert!(row.contains("…"), "{row:?}");
    assert!(row.contains("[on]"), "{row:?}");
    assert!(
        narrow
            .iter()
            .any(|row| row.contains("b") && row.contains("[off]")),
        "{narrow:?}"
    );
    let text_fake = text_fake(&"e".repeat(100));
    let entered = opened(&text_fake, &[repository("tdd")]);
    let narrow_body = entered
        .frame(80, 22)
        .split_body
        .expect("wide pane")
        .right_body
        .len();
    let wide_body = entered
        .frame(120, 22)
        .split_body
        .expect("wide pane")
        .right_body
        .len();
    assert!(narrow_body > wide_body, "{narrow_body} to {wide_body}");
}

/// The wheel shifts the visible rows three a step, keeping a visible
/// selection where it was (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_shifts_three_rows_and_keeps_a_visible_selection() {
    let fake = fake_with(off(&[], &[]));
    let infos: Vec<SkillInfo> = (0..30)
        .map(|n| repository(&format!("skill-{n:02}")))
        .collect();
    let mut skills = opened(&fake, &infos);
    let selected = skill_row(&skills, "skill-10");
    skills.click(Spot::Row(selected), &ctx(&fake));
    assert_eq!(skills.list.selected(), selected);
    let top = skills.list.top();
    assert!(matches!(skills.wheel(false, &ctx(&fake)), Act::Stay));
    assert_eq!(skills.list.top(), top + 3);
    assert_eq!(
        skills.list.selected(),
        selected,
        "a visible selection stays"
    );
}

#[test]
fn wheel_move_clears_and_clamp_preserves_what_was_said() {
    let fake = fake_with(off(&[], &[]));
    let infos: Vec<SkillInfo> = (0..30)
        .map(|n| repository(&format!("skill-{n:02}")))
        .collect();
    let mut skills = opened(&fake, &infos);
    let selected = skill_row(&skills, "skill-10");
    skills.click(Spot::Row(selected), &ctx(&fake));
    skills.said = vec!["noted".to_owned()];
    let top = skills.list.top();
    assert!(matches!(skills.wheel(false, &ctx(&fake)), Act::Stay));
    assert_eq!(skills.list.top(), top + 3);
    assert!(skills.said.is_empty(), "a moving wheel clears the message");
    for _ in 0..40 {
        let before = skills.list.top();
        skills.wheel(false, &ctx(&fake));
        if skills.list.top() == before {
            break;
        }
    }
    skills.click(Spot::Row(skill_row(&skills, "skill-29")), &ctx(&fake));
    for _ in 0..40 {
        let before = skills.list.top();
        skills.wheel(false, &ctx(&fake));
        if skills.list.top() == before {
            break;
        }
    }
    skills.said = vec!["held".to_owned()];
    skills.wheel(false, &ctx(&fake));
    skills.said = vec!["held".to_owned()];

    let clamped = (skills.list.top(), skills.list.selected());
    assert!(matches!(skills.wheel(false, &ctx(&fake)), Act::Stay));
    assert_eq!((skills.list.top(), skills.list.selected()), clamped);
    assert_eq!(skills.said, ["held"]);
}

#[test]
fn filter_backspace_and_delete_obey_both_caret_edges() {
    let fake = text_fake("filter body");
    let mut view = opened(&fake, &[repository("alpha"), personal("beta")]);
    view.key(&Key::Char('/'), &ctx(&fake));
    for char in "abcd".chars() {
        view.key(&Key::Char(char), &ctx(&fake));
    }
    view.edit_key(&Edit::LineStart);
    view.edit_key(&Edit::Right);
    view.edit_key(&Edit::Right);
    view.key(&Key::Backspace, &ctx(&fake));
    view.key(&Key::Char('x'), &ctx(&fake));
    assert_eq!(
        view.filter.as_ref().map(|filter| filter.query.as_str()),
        Some("axcd")
    );
    assert!(screen(&view, 110, 24).contains("axcd"));

    view.edit_key(&Edit::LineStart);
    view.edit_key(&Edit::Right);
    view.edit_key(&Edit::Right);
    view.edit_key(&Edit::Delete);
    assert_eq!(
        view.filter.as_ref().map(|filter| filter.query.as_str()),
        Some("axd")
    );
    assert!(screen(&view, 110, 24).contains("axd"));
    view.edit_key(&Edit::LineEnd);
    view.edit_key(&Edit::Delete);
    assert_eq!(
        view.filter.as_ref().map(|filter| filter.query.as_str()),
        Some("axd")
    );
    assert!(screen(&view, 110, 24).contains("axd"));
}

#[test]
fn backspace_at_the_start_is_a_noop_that_keeps_the_selected_result() {
    let fake = text_fake("filter body");
    let mut view = opened(&fake, &[repository("alpha"), personal("beta")]);
    view.key(&Key::Char('/'), &ctx(&fake));
    view.key(&Key::Down, &ctx(&fake));
    let selected = view.list.selected();
    view.key(&Key::Backspace, &ctx(&fake));
    assert_eq!(
        view.list.selected(),
        selected,
        "an empty backspace does not refresh results"
    );
    assert_eq!(
        view.filter.as_ref().map(|filter| filter.query.as_str()),
        Some("")
    );
    let rendered = screen(&view, 110, 24);
    assert!(rendered.contains("Type to search"), "{rendered}");
    assert!(
        rendered.contains("beta"),
        "the selected result remains visible: {rendered}"
    );
}

#[test]
fn filter_delete_word_and_paste_keep_the_caret_after_the_changed_text() {
    let fake = text_fake("filter body");
    let mut word = opened(&fake, &[repository("alpha")]);
    word.key(&Key::Char('/'), &ctx(&fake));
    for char in "one two".chars() {
        word.key(&Key::Char(char), &ctx(&fake));
    }
    word.edit_key(&Edit::DeleteWord);
    word.key(&Key::Char('X'), &ctx(&fake));
    assert_eq!(
        word.filter.as_ref().map(|filter| filter.query.as_str()),
        Some("one X")
    );
    assert!(screen(&word, 110, 24).contains("one X"));

    let mut paste = opened(&fake, &[repository("alpha")]);
    paste.key(&Key::Char('/'), &ctx(&fake));
    for char in "abcd".chars() {
        paste.key(&Key::Char(char), &ctx(&fake));
    }
    paste.edit_key(&Edit::LineStart);
    paste.edit_key(&Edit::Right);
    paste.edit_key(&Edit::Right);
    paste.edit_key(&Edit::Paste("X\n\tYZ".to_owned()));
    paste.key(&Key::Char('!'), &ctx(&fake));
    assert_eq!(
        paste.filter.as_ref().map(|filter| filter.query.as_str()),
        Some("abXYZ!cd")
    );
    let rendered = screen(&paste, 110, 24);
    assert!(rendered.contains("abXYZ!cd"), "{rendered}");
}

#[test]
fn filter_refresh_selects_the_first_result() {
    let fake = text_fake("ALPHA BODY");
    let mut alpha = repository("alpha");
    alpha.description = "first".to_owned();
    let mut beta = personal("beta");
    beta.description = "second".to_owned();
    let mut view = opened(&fake, &[alpha, beta]);
    let beta_row = skill_row(&view, "beta");
    view.click(Spot::Row(beta_row), &ctx(&fake));
    view.key(&Key::Char('/'), &ctx(&fake));
    for char in "alpha".chars() {
        view.key(&Key::Char(char), &ctx(&fake));
    }
    let filtered = screen(&view, 110, 24);
    assert!(filtered.contains("alpha"), "{filtered}");
    assert!(!filtered.contains("beta · Personal"), "{filtered}");
    assert_eq!(
        view.selected_info().map(|info| info.name.as_str()),
        Some("alpha")
    );
    assert!(view.text.is_some());
}

#[test]
fn filter_edit_clears_stale_text_before_the_new_selection_has_an_answer() {
    let fake = text_fake("STALE ALPHA BODY");
    let mut alpha = repository("alpha");
    alpha.description = "first".to_owned();
    let mut beta = personal("beta");
    beta.description = "second".to_owned();
    let mut view = opened(&fake, &[alpha, beta]);
    view.key(&Key::Char('/'), &ctx(&fake));
    assert_eq!(
        view.selected_info().map(|info| info.name.as_str()),
        Some("alpha")
    );
    let stale = screen(&view, 110, 24);
    assert!(stale.contains("STALE ALPHA BODY"), "{stale}");

    // The beta text is not answered until after this edit. A synchronous
    // read, if one happened, would return different text.
    if let Ok(mut texts) = fake.texts.lock() {
        *texts = Ok("FRESH BETA BODY".to_owned());
    }
    view.edit_key(&Edit::Paste("beta".to_owned()));
    assert_eq!(
        view.selected_info().map(|info| info.name.as_str()),
        Some("beta")
    );
    assert!(
        view.text.is_none(),
        "selection change clears the pane until the new text answer arrives"
    );
    let changed = screen(&view, 110, 24);
    assert!(changed.contains("beta"), "{changed}");
    assert!(!changed.contains("STALE ALPHA BODY"), "{changed}");
    assert!(!changed.contains("FRESH BETA BODY"), "{changed}");
}

#[test]
fn shadow_focus_wraps_in_both_directions_and_cell_clicks_require_the_selected_row() {
    let personal_a_path = "/home/skills/old-personal-a/SKILL.md";
    let personal_b_path = "/home/skills/old-personal-b/SKILL.md";
    let builtin_path = "/fiber/docs/skills/old-builtin/SKILL.md";
    let mut winner = repository("winner");
    winner.shadows = vec![
        personal_a_path.to_owned(),
        personal_b_path.to_owned(),
        builtin_path.to_owned(),
    ];
    let mut personal_a = sourced(
        "old-personal-a",
        personal_a_path,
        SkillSource::Personal,
        None,
    );
    personal_a.shadowed_by = Some(winner.path.clone());
    let mut personal_b = sourced(
        "old-personal-b",
        personal_b_path,
        SkillSource::Personal,
        None,
    );
    personal_b.shadowed_by = Some(winner.path.clone());
    let mut builtin = sourced("old-builtin", builtin_path, SkillSource::Builtin, None);
    builtin.shadowed_by = Some(winner.path.clone());
    let fake = text_fake("shadow body");
    let mut view = opened(&fake, &[winner, personal_a, personal_b, builtin]);
    let winner_row = skill_row(&view, "winner");

    assert!(matches!(
        view.click(Spot::Cell(winner_row + 1, 0), &ctx(&fake)),
        Act::Stay
    ));
    assert_eq!(
        view.infos[view.text.as_ref().expect("open skill text").info_index].name,
        "winner",
        "a cell on another row is inert"
    );
    assert!(screen(&view, 110, 24).contains("Esc close"));
    assert!(matches!(
        view.click(Spot::Cell(winner_row, 0), &ctx(&fake)),
        Act::Stay
    ));
    assert_eq!(
        view.infos[view.text.as_ref().expect("open skill text").info_index].name,
        "old-personal-a"
    );

    view.key(&Key::Esc, &ctx(&fake));
    view.edit_key(&Edit::Right);
    view.key(&Key::Down, &ctx(&fake));
    let second = screen(&view, 110, 24);
    assert!(
        second
            .lines()
            .any(|line| line.contains("› ⤳ shadows") && line.contains("old-personal-b")),
        "{second}"
    );
    view.key(&Key::Down, &ctx(&fake));
    let third = screen(&view, 110, 24);
    assert!(
        third
            .lines()
            .any(|line| line.contains("› ⤳ shadows") && line.contains("old-builtin")),
        "{third}"
    );
    view.key(&Key::Down, &ctx(&fake));
    let wrapped_down = screen(&view, 110, 24);
    assert!(
        wrapped_down
            .lines()
            .any(|line| line.contains("› ⤳ shadows") && line.contains("old-personal-a")),
        "{wrapped_down}"
    );
    view.key(&Key::Up, &ctx(&fake));
    let wrapped_up = screen(&view, 110, 24);
    assert!(
        wrapped_up
            .lines()
            .any(|line| line.contains("› ⤳ shadows") && line.contains("old-builtin")),
        "{wrapped_up}"
    );
    view.key(&Key::Enter, &ctx(&fake));
    assert_eq!(
        view.infos[view.text.as_ref().expect("open skill text").info_index].name,
        "old-builtin"
    );
}

#[test]
fn rereading_shadow_text_keeps_the_child_open_and_switch_focus_blurs_the_row() {
    let shadow_path = "/home/skills/old/SKILL.md";
    let mut winner = repository("winner");
    winner.shadows = vec![shadow_path.to_owned()];
    let mut shadow = sourced("old", shadow_path, SkillSource::Personal, None);
    shadow.shadowed_by = Some(winner.path.clone());
    let fake = text_fake("detail body");
    let mut view = opened(&fake, &[winner, shadow]);
    view.key(&Key::Enter, &ctx(&fake));
    view.edit_key(&Edit::Right);
    view.key(&Key::Enter, &ctx(&fake));
    assert_eq!(
        view.infos[view.text.as_ref().expect("open skill text").info_index].name,
        "old"
    );
    view.reread(&ctx(&fake));
    assert_eq!(
        view.infos[view.text.as_ref().expect("open skill text").info_index].name,
        "old",
        "clamping must not replace open shadow text"
    );
    let after_reread = screen(&view, 110, 24);
    assert!(after_reread.contains("Esc back"), "{after_reread}");
    assert!(
        view.frame(110, 24)
            .split_body
            .as_ref()
            .is_some_and(|split| {
                split
                    .right_header
                    .iter()
                    .any(|line| line.iter().any(|cell| cell.0 == "old"))
            })
    );

    view.key(&Key::Esc, &ctx(&fake));
    view.edit_key(&Edit::Right);
    let focused = screen(&view, 110, 24);
    let left = focused
        .lines()
        .map(|line| line.chars().take(50).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !left.contains("›"),
        "a switch-focused row is blurred: {left}"
    );
    view.edit_key(&Edit::Left);
    let selected = screen(&view, 110, 24);
    let left = selected
        .lines()
        .map(|line| line.chars().take(50).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        left.contains("› ● winner"),
        "row focus restores the visible marker: {left}"
    );
}

#[test]
fn scrolling_the_list_does_not_reread_matching_detail_text() {
    let fake = text_fake("detail body");
    let infos: Vec<_> = (0..16)
        .map(|index| repository(&format!("x{index:02}")))
        .collect();
    let context = Ctx {
        width: 110,
        height: 10,
        ..ctx(&fake)
    };
    let mut view = opened(&fake, &infos);
    let selected = skill_row(&view, "x04");
    assert!(view.list.selected() < selected);
    view.click(Spot::Row(selected), &context);
    assert_eq!(view.list.top(), 0);
    assert!(view.text.is_some());
    let before = screen(&view, 110, 10);
    assert!(before.contains("detail body"), "{before}");

    if let Ok(mut texts) = fake.texts.lock() {
        *texts = Err(crate::configure::ConfigureError {
            code: contract::ErrorCode::IoFailed,
            message: "unexpected detail reread".to_owned(),
        });
    }
    view.wheel(false, &context);

    assert_eq!(view.list.selected(), selected);
    assert_eq!(
        view.list.top(),
        3,
        "the list window moved without selection"
    );
    assert!(view.text.is_some());
    let after = screen(&view, 110, 10);
    assert!(after.contains("detail body"), "{after}");
    assert!(!after.contains("unexpected detail reread"), "{after}");
}

#[test]
fn changing_the_selected_skill_starts_its_detail_text_at_the_top() {
    let body = (0..30)
        .map(|line| format!("## Markdown line {line}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let fake = text_fake(&body);
    let mut view = opened(&fake, &[repository("alpha"), personal("beta")]);
    let short = Ctx {
        height: 12,
        ..ctx(&fake)
    };
    for _ in 0..5 {
        view.key(&Key::PageDown, &short);
    }
    let before = screen(&view, 110, 12);
    assert!(
        !before.contains("Markdown line 0"),
        "the first detail line has scrolled out: {before}"
    );
    let beta_row = skill_row(&view, "beta");
    view.click(Spot::Row(beta_row), &short);
    let split = view.frame(110, 12).split_body.expect("wide detail pane");
    assert_eq!(split.right_scroll, 0, "a different skill starts at the top");
    let after = screen(&view, 110, 12);
    assert!(after.contains("Markdown line 0"), "{after}");
}

#[test]
fn hidden_and_shadowed_names_are_muted_in_the_rendered_skill_rows() {
    let fake = text_fake("detail body");
    let mut hidden = repository("hidden-skill");
    hidden.model_invocable = false;
    let mut shadowed = repository("shadowed-skill");
    shadowed.shadowed_by = Some("/home/skills/shadowed-skill/SKILL.md".to_owned());
    let view = opened(&fake, &[repository("visible-skill"), hidden, shadowed]);
    let area = Rect::new(0, 0, 110, 24);
    let mut buf = Buffer::empty(area);
    render(&view.frame(110, 24), area, &mut buf, &mut Vec::new());
    for (name, should_dim) in [
        ("visible-skill", false),
        ("hidden-skill", true),
        ("shadowed-skill", true),
    ] {
        let found = (0..area.height).find_map(|y| {
            (0..(area.width / 2).saturating_sub(u16::try_from(name.len()).unwrap_or(u16::MAX)))
                .find(|x| {
                    name.chars().enumerate().all(|(offset, char)| {
                        buf[(*x + u16::try_from(offset).unwrap_or(u16::MAX), y)].symbol()
                            == char.to_string()
                    })
                })
                .map(|x| (x, y))
        });
        let (x, y) =
            found.unwrap_or_else(|| panic!("{name} is not rendered:\n{}", screen(&view, 110, 24)));
        assert_eq!(
            buf[(x, y)].modifier.contains(Modifier::DIM),
            should_dim,
            "dim state of {name} at ({x}, {y}): {}",
            screen(&view, 110, 24)
        );
    }
}

#[test]
fn a_switch_click_on_another_row_uses_that_rows_skill() {
    let fake = fake_with(off(&[], &[]));
    let mut alpha = repository("alpha");
    alpha.description = "alpha description".to_owned();
    let mut beta = personal("beta");
    beta.description = "beta description".to_owned();
    let mut view = opened(&fake, &[alpha, beta]);
    let beta_row = skill_row(&view, "beta");
    assert_ne!(view.list.selected(), beta_row);

    view.click(
        Spot::Switch {
            row: beta_row,
            at: 0,
        },
        &ctx(&fake),
    );

    assert_eq!(
        switched(&fake).last().map(|change| change.1.as_str()),
        Some("beta"),
        "the click switches the row it selected"
    );
    let rendered = screen(&view, 110, 24);
    assert!(rendered.contains("beta · personal"), "{rendered}");
}

#[test]
fn a_switch_click_retries_missing_text_before_leaving_a_shadow() {
    let fake = text_fake("detail body");
    let shadow_path = "/home/skills/old/SKILL.md";
    let mut winner = repository("winner");
    winner.shadows = vec![shadow_path.to_owned()];
    let mut shadow = sourced("old", shadow_path, SkillSource::Personal, None);
    shadow.shadowed_by = Some(winner.path.clone());
    let mut view = opened(&fake, &[winner, shadow]);
    view.edit_key(&Edit::Right);
    view.key(&Key::Enter, &ctx(&fake));
    if let Ok(mut texts) = fake.texts.lock() {
        *texts = Err(crate::configure::ConfigureError {
            code: contract::ErrorCode::IoFailed,
            message: "skill text is unavailable".to_owned(),
        });
    }
    view.reread(&ctx(&fake));
    assert!(screen(&view, 110, 24).contains("Esc back"));
    let selected = view.list.selected();

    view.click(
        Spot::Switch {
            row: selected,
            at: 0,
        },
        &ctx(&fake),
    );

    assert_eq!(
        switched(&fake).last().map(|change| change.1.as_str()),
        Some("winner")
    );
    let rendered = screen(&view, 110, 24);
    assert!(
        rendered.contains("Esc close"),
        "the valid switch click leaves shadow text: {rendered}"
    );
    assert!(
        !rendered.contains("Esc back"),
        "the parent is no longer a shadow stack entry: {rendered}"
    );
}

#[test]
fn list_navigation_uses_the_footer_rows_the_screen_actually_draws() {
    let fake = fake_with(off(&[], &[]));
    let infos: Vec<_> = (0..60)
        .map(|index| repository(&format!("x{index:02}")))
        .collect();
    for width in [100usize, 140] {
        let height = 24usize;
        let context = Ctx {
            width,
            height,
            ..ctx(&fake)
        };
        let mut view = opened(&fake, &infos);
        let frame = view.frame(width, height);
        let footer_rows = crate::swapped::wrapped_footer_rows(
            &[(frame.footer.clone(), ratatui::style::Style::default())],
            u16::try_from(width).unwrap_or(u16::MAX),
        )
        .len();
        let drawn = crate::swapped::rows_height(&frame, height)
            .saturating_sub(footer_rows.saturating_sub(1));
        assert!(drawn > 1, "width {width}: {footer_rows} footer rows");
        assert_eq!(view.shown(&context), drawn, "width {width}");
        for _ in 0..drawn.saturating_sub(1) {
            view.key(&Key::Down, &context);
        }
        let rendered = screen(
            &view,
            u16::try_from(width).unwrap_or(u16::MAX),
            u16::try_from(height).unwrap_or(u16::MAX),
        );
        assert!(
            rendered.contains("x00"),
            "the first skill stays in the visible window at width {width}: {rendered}"
        );
        assert!(
            rendered.contains("Esc close"),
            "the wrapped footer remains visible: {rendered}"
        );
    }
}

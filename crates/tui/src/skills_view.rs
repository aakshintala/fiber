//! `/skills` (`docs/tui.md`, "Swapped views"; `docs/system-prompt.md`,
//! "Skills"): a grouped, filterable list with the focused skill's Markdown
//! and visibility controls beside it. Project and everywhere switches write
//! `skills.disabled` (`docs/configuration.md`, "Layers").

use std::path::{Path, PathBuf};

use contract::events::{SkillInfo, SkillSource};
use ratatui::style::Style;

use crate::configure::{SkillsDisabled, SwitchScope};
use crate::keys::{Edit, Key};
use crate::scope_switches::ScopeSwitches;
use crate::settings_view::{Act, Ctx, applies_text};
use crate::swapped::{
    Frame, GUTTER, Ink, List, SplitBody, SplitCells, Spot, TitleAccessory, rows_height,
    wrapped_footer_rows,
};
use crate::text;
use crate::theme::Role;

/// A switch at its widest, as the room the row leaves for the switches
/// counts it, as on `/tools`.
const WIDEST_SWITCH: &str = "[off]";

/// The shadows clause at its shortest: the row keeps room for this much
/// before it leaves the clause out.
const SHADOWS_MIN: &str = " · shadows …";

/// Whether the model can load a skill (`docs/system-prompt.md`,
/// "Skills").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Visibility {
    /// The model can load it.
    Model,
    /// Only the person can run it.
    PersonOnly,
    /// `skills.disabled` names it in either person file.
    Off,
    /// Another skill shadows it.
    Shadowed,
}

/// A skill's visibility: `off` when either `skills.disabled` list names
/// it, else `shadowed` when another skill shadows it (the model cannot
/// load a shadowed skill), else whether its header and place let the
/// model load it. The answer's `disabled` is fixed at session start, so
/// the view never reads it.
pub(crate) fn visibility(info: &SkillInfo, off: &SkillsDisabled) -> Visibility {
    if off.project.iter().any(|name| name == &info.name)
        || off.everywhere.iter().any(|name| name == &info.name)
    {
        Visibility::Off
    } else if info.shadowed_by.is_some() {
        Visibility::Shadowed
    } else if info.model_invocable {
        Visibility::Model
    } else {
        Visibility::PersonOnly
    }
}

/// A visibility as the rows show it: only `seen` and `hidden`. Switches
/// communicate disabled state and the `shadows` clause communicates
/// shadowing, so no third word is needed.
fn visibility_word(visibility: Visibility) -> &'static str {
    match visibility {
        Visibility::Model => "seen",
        Visibility::PersonOnly | Visibility::Off | Visibility::Shadowed => "hidden",
    }
}

/// The mark for a skill's own enabled and declared-visibility state.
fn status_mark(info: &SkillInfo, off: &SkillsDisabled) -> (&'static str, Ink) {
    if visibility(info, off) == Visibility::Off {
        ("○", Ink::Role(Role::Error))
    } else if !info.model_invocable {
        ("◌", Ink::Muted)
    } else {
        ("●", Ink::Role(Role::Added))
    }
}

/// Where a skill comes from, as the rows show it
/// (`docs/tui.md`, "Swapped views"): the bare extension name, unless that
/// name is taken by another source, when the kind keeps them apart.
fn source_word(info: &SkillInfo) -> String {
    match info.source {
        SkillSource::Repository => "repo".to_owned(),
        SkillSource::Personal => "personal".to_owned(),
        SkillSource::Extension => match &info.extension {
            Some(name) if name == "repo" || name == "personal" || name == "built in" => {
                format!("extension {name}")
            }
            Some(name) => name.clone(),
            None => "extension".to_owned(),
        },
        SkillSource::Builtin => "built in".to_owned(),
    }
}

/// The shadowed sources a row names, in precedence order: repo, personal,
/// extensions by extension name, then built in (`docs/tui.md`, "Swapped
/// views"). Each source appears once, however many shadow paths map to it:
/// two entries sharing a display word but not a source stay separate.
/// `None` when no path maps, or when any path fails to: a path with no
/// matching skill entry, or an extension entry with no extension name, is a
/// data inconsistency, so the row leaves out the whole `shadows` clause
/// rather than show an invented word or a partial list.
fn shadow_sources(shadows: &[String], infos: &[SkillInfo]) -> Option<Vec<String>> {
    if shadows.is_empty() {
        return None;
    }
    let mut seen: Vec<(u8, String, String)> = Vec::new();
    for path in shadows {
        let info = infos.iter().find(|info| info.path == *path)?;
        let (rank, key) = match info.source {
            SkillSource::Repository => (0, String::new()),
            SkillSource::Personal => (1, String::new()),
            SkillSource::Extension => (2, info.extension.clone()?),
            SkillSource::Builtin => (3, String::new()),
        };
        if !seen
            .iter()
            .any(|(ranked, keyed, _)| (*ranked, keyed) == (rank, &key))
        {
            seen.push((rank, key, source_word(info)));
        }
    }
    seen.sort();
    Some(seen.into_iter().map(|(_, _, word)| word).collect())
}

/// The skill currently shown in the right pane.
#[derive(Debug, Clone)]
struct Text {
    /// The matching entry in `Skills::infos`.
    info_index: usize,
    /// Its `SKILL.md`.
    path: PathBuf,
    /// The file's unmodified Markdown.
    raw: String,
    /// The scrolled line.
    list: List,
}

/// The `/skills` view's state.
#[derive(Debug)]
pub(crate) struct Skills {
    /// The `skills` command's id until its answer arrives.
    awaiting: Option<String>,
    /// The answer's skills, in discovery order.
    infos: Vec<SkillInfo>,
    /// Each person file's own `skills.disabled`, re-read after each
    /// switch.
    off: SkillsDisabled,
    /// One per skill: the first skill is selected at open, and the
    /// focused row's mark never sits on a non-skill row, since there is
    /// no header row.
    list: List,
    /// The focused row or switch.
    focus: SkillsFocus,
    /// The text shown in the focused skill pane.
    text: Option<Text>,
    /// Parent pane contents restored when Esc leaves a shadowed skill.
    shadow_stack: Vec<Text>,
    /// The filter line while it is open.
    filter: Option<Filter>,
    /// What the last action said, shown below the rows.
    said: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SkillEntry {
    Filter,
    Message(String),
    Group(String, Ink),
    Skill(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Filter {
    query: String,
    caret: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkillsFocus {
    Row,
    Shadow(usize),
    Switch(SwitchScope),
}

#[derive(Debug)]
struct SkillGroup {
    key: (u8, String),
    title: String,
    ink: Ink,
    indices: Vec<usize>,
}

fn source_group(info: &SkillInfo) -> (u8, String, String, Ink) {
    match info.source {
        SkillSource::Repository => (0, String::new(), "Repo".to_owned(), Ink::Bold(Role::Added)),
        SkillSource::Personal => (
            1,
            String::new(),
            "Personal".to_owned(),
            Ink::Bold(Role::Accent),
        ),
        SkillSource::Extension => {
            let name = info.extension.clone().unwrap_or_default();
            let title = if name.is_empty() {
                "Extension".to_owned()
            } else {
                format!("Extension · {name}")
            };
            (2, name, title, Ink::Bold(Role::Secondary))
        }
        SkillSource::Builtin => (
            3,
            String::new(),
            "Built in".to_owned(),
            Ink::Bold(Role::Heading),
        ),
    }
}

impl Skills {
    /// The view opening with the `skills` command `id` sent: the
    /// `skills.disabled` lists read; a failed read says why.
    pub(crate) fn open(id: String, ctx: &Ctx<'_>) -> Self {
        let (off, said) = match ctx.seam.skills_disabled(ctx.workspace) {
            Ok(off) => (off, Vec::new()),
            Err(error) => (SkillsDisabled::default(), vec![error.message]),
        };
        let mut skills = Self {
            awaiting: Some(id),
            infos: Vec::new(),
            off,
            list: List::default().gutter_surface(),
            focus: SkillsFocus::Row,
            text: None,
            shadow_stack: Vec::new(),
            filter: None,
            said,
        };
        skills.clamp(ctx);
        skills
    }

    /// The number of rows drawn by the current frame.
    fn shown(&self, ctx: &Ctx<'_>) -> usize {
        let frame = self.frame(ctx.width, ctx.height);
        // removed: the footer breaker handles separators inside one intact span.
        let parts = vec![(frame.footer.clone(), Style::default())];
        let footer_extra =
            wrapped_footer_rows(&parts, u16::try_from(ctx.width).unwrap_or(u16::MAX))
                .len()
                .saturating_sub(1);
        rows_height(&frame, ctx.height).saturating_sub(footer_extra)
    }

    /// Source headings and sorted skill rows in display order.
    fn entries(&self) -> Vec<SkillEntry> {
        let query = self
            .filter
            .as_ref()
            .map(|filter| filter.query.to_lowercase());
        let mut groups: Vec<SkillGroup> = Vec::new();
        for (index, info) in self.infos.iter().enumerate() {
            if query.as_ref().is_some_and(|query| {
                let name = info.name.to_lowercase();
                let description = info.description.to_lowercase();
                !name.contains(query) && !description.contains(query)
            }) {
                continue;
            }
            let (rank, key, title, ink) = source_group(info);
            let group_key = (rank, key);
            if let Some(group) = groups.iter_mut().find(|group| group.key == group_key) {
                group.indices.push(index);
            } else {
                groups.push(SkillGroup {
                    key: group_key,
                    title,
                    ink,
                    indices: vec![index],
                });
            }
        }
        groups.sort_by(|left, right| left.key.cmp(&right.key));
        let mut entries = Vec::with_capacity(self.infos.len() + groups.len() + 2);
        if self.filter.is_some() {
            entries.push(SkillEntry::Filter);
        }
        for SkillGroup {
            title,
            ink,
            mut indices,
            ..
        } in groups
        {
            indices.sort_by_cached_key(|index| {
                self.infos
                    .get(*index)
                    .map_or_else(String::new, |info| info.name.to_lowercase())
            });
            entries.push(SkillEntry::Group(title, ink));
            entries.extend(indices.into_iter().map(SkillEntry::Skill));
        }
        if entries
            .iter()
            .all(|entry| !matches!(entry, SkillEntry::Skill(_)))
            && self
                .filter
                .as_ref()
                .is_some_and(|filter| !filter.query.is_empty())
        {
            entries.push(SkillEntry::Message("No skills match.".to_owned()));
        }
        entries
    }

    /// The display rows that take Enter or a switch action.
    fn skill_rows(entries: &[SkillEntry]) -> Vec<usize> {
        entries
            .iter()
            .enumerate()
            .filter_map(|(row, entry)| matches!(entry, SkillEntry::Skill(_)).then_some(row))
            .collect()
    }

    /// The skill at a display row, if it is a skill row.
    fn info_at(&self, entries: &[SkillEntry], row: usize) -> Option<&SkillInfo> {
        match entries.get(row) {
            Some(SkillEntry::Skill(index)) => self.infos.get(*index),
            Some(SkillEntry::Filter | SkillEntry::Message(_) | SkillEntry::Group(_, _)) | None => {
                None
            }
        }
    }

    /// The selected skill: none with no answer or a group heading selected.
    fn selected_info(&self) -> Option<&SkillInfo> {
        self.info_at(&self.entries(), self.list.selected())
    }

    /// Handles list, filter, switch, shadow-line and text-scroll keys.
    pub(crate) fn key(&mut self, key: &Key, ctx: &Ctx<'_>) -> Act {
        if *key == Key::Esc {
            return self.escape(ctx);
        }
        if *key == Key::CtrlG {
            return self.open_file();
        }
        if matches!(key, Key::PageUp | Key::PageDown) {
            self.scroll_text(key, ctx);
            return Act::Stay;
        }
        if self.filter.is_some() {
            let changed = match key {
                Key::Char(char) => self.insert_filter(&char.to_string()),
                Key::Backspace => self.backspace_filter(),
                Key::Enter
                | Key::Esc
                | Key::CtrlC
                | Key::CtrlO
                | Key::PageUp
                | Key::PageDown
                | Key::End
                | Key::Up
                | Key::Down
                | Key::AltA
                | Key::Tab
                | Key::BackTab
                | Key::F1
                | Key::CtrlG
                | Key::CtrlR
                | Key::CtrlF
                | Key::AltUp
                | Key::AltDown
                | Key::ShiftUp
                | Key::ShiftDown
                | Key::AltX
                | Key::AltP
                | Key::AltR
                | Key::AltDigit(_)
                | Key::CtrlV
                | Key::CtrlL => false,
            };
            if changed {
                self.refresh_filter(ctx);
            }
            if matches!(key, Key::Char(_) | Key::Backspace | Key::Enter) {
                return Act::Stay;
            }
        } else if *key == Key::Char('/') {
            self.filter = Some(Filter {
                query: String::new(),
                caret: 0,
            });
            self.refresh_filter(ctx);
            return Act::Stay;
        }
        if key.is_enter_or_space() {
            return match self.focus {
                SkillsFocus::Row => Act::Stay,
                SkillsFocus::Shadow(at) => self.enter_shadow(at, ctx),
                SkillsFocus::Switch(_) => self.switch(ctx),
            };
        }
        if matches!(self.focus, SkillsFocus::Shadow(_)) && matches!(key, Key::Up | Key::Down) {
            self.move_shadow_focus(matches!(key, Key::Down));
            return Act::Stay;
        }
        if matches!(key, Key::Up | Key::Down) {
            let shown = self.shown(ctx);
            let entries = self.entries();
            let takes = Self::skill_rows(&entries);
            let before = self.list.selected();
            self.list.key_over(key, entries.len(), shown, &takes);
            self.list.rest_on(&takes, entries.len(), shown);
            if self.list.selected() != before {
                self.focus = SkillsFocus::Row;
                self.said.clear();
                self.clamp(ctx);
            }
        }
        Act::Stay
    }

    /// Adds text at the filter's caret.
    fn insert_filter(&mut self, inserted: &str) -> bool {
        let Some(filter) = &mut self.filter else {
            return false;
        };
        let mut chars: Vec<char> = filter.query.chars().collect();
        let caret = filter.caret.min(chars.len());
        let inserted: Vec<char> = inserted.chars().collect();
        chars.splice(caret..caret, inserted.iter().copied());
        filter.caret = caret + inserted.len();
        filter.query = chars.into_iter().collect();
        true
    }

    /// Removes the character before the filter's caret.
    fn backspace_filter(&mut self) -> bool {
        let Some(filter) = &mut self.filter else {
            return false;
        };
        let mut chars: Vec<char> = filter.query.chars().collect();
        let caret = filter.caret.min(chars.len());
        if caret == 0 {
            return false;
        }
        chars.remove(caret - 1);
        filter.caret = caret - 1;
        filter.query = chars.into_iter().collect();
        true
    }

    /// Moves or edits the filter caret without changing the selected result.
    fn edit_filter(&mut self, edit: &Edit) {
        let Some(filter) = &mut self.filter else {
            return;
        };
        let mut chars: Vec<char> = filter.query.chars().collect();
        let len = chars.len();
        let caret = filter.caret.min(len);
        let next = match edit {
            Edit::Left | Edit::WordLeft => caret.saturating_sub(1),
            Edit::Right | Edit::WordRight => caret.saturating_add(1).min(len),
            Edit::LineStart => 0,
            Edit::LineEnd => len,
            Edit::DeleteToLineStart => {
                chars.drain(..caret);
                filter.query = chars.into_iter().collect();
                filter.caret = 0;
                return;
            }
            Edit::Delete => {
                if caret < len {
                    chars.remove(caret);
                    filter.query = chars.into_iter().collect();
                    filter.caret = caret;
                    return;
                }
                caret
            }
            Edit::DeleteWord => {
                let start = chars
                    .iter()
                    .take(caret)
                    .rposition(|char| char.is_whitespace())
                    .map_or(0, |at| at + 1);
                chars.drain(start..caret);
                filter.query = chars.into_iter().collect();
                filter.caret = start;
                return;
            }
            Edit::Paste(text) => {
                let pasted: Vec<char> = text
                    .chars()
                    .filter(|char| *char != '\n' && *char != '\t')
                    .collect();
                chars.splice(caret..caret, pasted.iter().copied());
                filter.query = chars.into_iter().collect();
                filter.caret = caret + pasted.len();
                return;
            }
            Edit::ShiftEnter | Edit::CtrlJ => caret,
        };
        filter.caret = next;
    }

    /// Clears or closes the filter before leaving shadow text or the view.
    fn escape(&mut self, ctx: &Ctx<'_>) -> Act {
        if let Some(filter) = &mut self.filter {
            if !filter.query.is_empty() {
                filter.query.clear();
                filter.caret = 0;
                self.refresh_filter(ctx);
            } else {
                self.filter = None;
                self.refresh_filter(ctx);
            }
            return Act::Stay;
        }
        if let Some(parent) = self.shadow_stack.pop() {
            self.text = Some(parent);
            self.focus = SkillsFocus::Row;
            return Act::Stay;
        }
        Act::Close
    }

    /// Selects the first result after a filter change.
    fn refresh_filter(&mut self, ctx: &Ctx<'_>) {
        self.focus = SkillsFocus::Row;
        self.said.clear();
        self.shadow_stack.clear();
        let entries = self.entries();
        let takes = Self::skill_rows(&entries);
        let selected = takes.first().copied().unwrap_or_default();
        self.list.select(selected, entries.len(), self.shown(ctx));
        self.load_selected_text(ctx);
    }

    /// Scrolls the right pane's Markdown body independently from the list.
    fn scroll_text(&mut self, key: &Key, ctx: &Ctx<'_>) {
        let frame = self.frame(ctx.width, ctx.height);
        let shown = rows_height(&frame, ctx.height);
        let Some(split) = frame.split_body.as_ref() else {
            return;
        };
        let body_height = shown.saturating_sub(split.right_header.len());
        if let Some(text) = &mut self.text {
            text.list.key(key, split.right_body.len(), body_height);
        }
    }

    /// Shifts the list viewport three rows, clamping selection to a skill.
    pub(crate) fn wheel(&mut self, up: bool, ctx: &Ctx<'_>) -> Act {
        let shown = self.shown(ctx);
        let entries = self.entries();
        let takes = Self::skill_rows(&entries);
        let before = (self.list.top(), self.list.selected());
        self.list.wheel(up, entries.len(), shown, 3);
        self.list.rest_on(&takes, entries.len(), shown);
        if (self.list.top(), self.list.selected()) != before {
            self.said.clear();
            self.focus = SkillsFocus::Row;
            self.clamp(ctx);
        }
        Act::Stay
    }

    /// Cycles between the list, shadow links and the two switches.
    pub(crate) fn edit_key(&mut self, edit: &Edit) {
        if self.filter.is_some() {
            let old_selected = self.selected_info().map(|info| info.path.clone());
            self.edit_filter(edit);
            let entries = self.entries();
            let takes = Self::skill_rows(&entries);
            let selected = takes.first().copied().unwrap_or_default();
            self.list.select(selected, entries.len(), usize::MAX);
            if self.selected_info().map(|info| &info.path) != old_selected.as_ref() {
                self.text = None;
                self.shadow_stack.clear();
            }
            return;
        }
        let stops = self.focus_stops();
        if stops.is_empty() {
            return;
        }
        let at = stops
            .iter()
            .position(|stop| *stop == self.focus)
            .unwrap_or(0);
        let next = match edit {
            Edit::Left => (at + stops.len() - 1) % stops.len(),
            Edit::Right => (at + 1) % stops.len(),
            Edit::ShiftEnter
            | Edit::CtrlJ
            | Edit::WordLeft
            | Edit::WordRight
            | Edit::DeleteWord
            | Edit::DeleteToLineStart
            | Edit::LineStart
            | Edit::LineEnd
            | Edit::Delete
            | Edit::Paste(_) => return,
        };
        if let Some(next_focus) = stops.get(next) {
            self.focus = *next_focus;
        }
    }

    fn focus_stops(&self) -> Vec<SkillsFocus> {
        let mut stops = Vec::new();
        if self.selected_info().is_some() {
            stops.push(SkillsFocus::Row);
            if let Some(info) = self.display_info() {
                stops.extend(
                    self.shadow_rows(info)
                        .iter()
                        .enumerate()
                        .filter_map(|(at, (_, index))| index.map(|_| SkillsFocus::Shadow(at))),
                );
            }
            stops.push(SkillsFocus::Switch(SwitchScope::Project));
            stops.push(SkillsFocus::Switch(SwitchScope::Everywhere));
        }
        stops
    }

    fn display_info(&self) -> Option<&SkillInfo> {
        self.text
            .as_ref()
            .and_then(|text| self.infos.get(text.info_index))
            .or_else(|| self.selected_info())
    }

    /// Shadow links ordered from the most-specific source to the broadest.
    fn shadow_rows(&self, info: &SkillInfo) -> Vec<(String, Option<usize>)> {
        let mut rows: Vec<_> = info
            .shadows
            .iter()
            .map(|path| {
                let index = self.infos.iter().position(|entry| entry.path == *path);
                let key = index.map_or_else(
                    || (4, String::new(), path.clone()),
                    |index| {
                        self.infos.get(index).map_or_else(
                            || (4, String::new(), path.clone()),
                            |info| {
                                let (rank, name, _, _) = source_group(info);
                                (rank, name, info.path.clone())
                            },
                        )
                    },
                );
                (key, path.clone(), index)
            })
            .collect();
        rows.sort_by(|left, right| left.0.cmp(&right.0));
        rows.into_iter()
            .map(|(_, path, index)| (path, index))
            .collect()
    }

    fn move_shadow_focus(&mut self, down: bool) {
        let stops = self.focus_stops();
        let shadows: Vec<_> = stops
            .iter()
            .copied()
            .filter(|stop| matches!(stop, SkillsFocus::Shadow(_)))
            .collect();
        if shadows.is_empty() {
            self.focus = SkillsFocus::Row;
            return;
        }
        let at = shadows
            .iter()
            .position(|stop| *stop == self.focus)
            .unwrap_or_default();
        let next = if down {
            (at + 1) % shadows.len()
        } else {
            (at + shadows.len() - 1) % shadows.len()
        };
        self.focus = shadows.get(next).copied().unwrap_or(SkillsFocus::Row);
    }

    /// A click selects a skill, opens a shadow link or flips a switch.
    pub(crate) fn click(&mut self, spot: Spot, ctx: &Ctx<'_>) -> Act {
        match spot {
            Spot::Close => {
                if let Some(parent) = self.shadow_stack.pop() {
                    self.text = Some(parent);
                    self.focus = SkillsFocus::Row;
                    Act::Stay
                } else {
                    Act::Close
                }
            }
            Spot::Row(at) => {
                let entries = self.entries();
                if self.info_at(&entries, at).is_none() {
                    return Act::Stay;
                }
                self.list.select(at, entries.len(), self.shown(ctx));
                self.focus = SkillsFocus::Row;
                self.said.clear();
                self.load_selected_text(ctx);
                Act::Stay
            }
            Spot::Cell(row, at) if row == self.list.selected() => {
                self.focus = SkillsFocus::Shadow(at);
                self.enter_shadow(at, ctx)
            }
            Spot::Switch { row, at } => {
                let entries = self.entries();
                if self.info_at(&entries, row).is_none() {
                    return Act::Stay;
                }
                let changed = self.list.selected() != row;
                self.list.select(row, entries.len(), self.shown(ctx));
                if changed || self.text.is_none() {
                    self.load_selected_text(ctx);
                }
                self.focus = SkillsFocus::Switch(ScopeSwitches::scope_for_at(at));
                self.switch(ctx)
            }
            Spot::Esc | Spot::Revoke(_) | Spot::Cell(_, _) | Spot::Item(_) => Act::Stay,
        }
    }

    fn selected_info_index(&self) -> Option<usize> {
        match self.entries().get(self.list.selected()) {
            Some(SkillEntry::Skill(index)) => Some(*index),
            _ => None,
        }
    }

    fn load_selected_text(&mut self, ctx: &Ctx<'_>) {
        self.shadow_stack.clear();
        match self.selected_info_index() {
            Some(index) => self.read_text(index, ctx),
            None => self.text = None,
        }
    }

    fn read_text(&mut self, index: usize, ctx: &Ctx<'_>) {
        let Some(info) = self.infos.get(index).cloned() else {
            self.text = None;
            return;
        };
        let previous = self
            .text
            .as_ref()
            .filter(|text| text.info_index == index)
            .map_or_else(List::default, |text| text.list);
        match ctx.seam.skill_text(Path::new(&info.path)) {
            Ok(raw) => {
                self.text = Some(Text {
                    info_index: index,
                    path: PathBuf::from(info.path),
                    raw,
                    list: previous,
                });
            }
            Err(error) => {
                self.text = None;
                self.said = vec![error.message];
            }
        }
    }

    /// Opens the text for the focused shadow link and keeps its parent.
    fn enter_shadow(&mut self, at: usize, ctx: &Ctx<'_>) -> Act {
        let Some(info) = self.display_info() else {
            return Act::Stay;
        };
        let Some((_, Some(index))) = self.shadow_rows(info).get(at).cloned() else {
            return Act::Stay;
        };
        if let Some(parent) = self.text.take() {
            self.shadow_stack.push(parent);
        } else if let Some(index) = self.selected_info_index() {
            let parent = self.infos.get(index).cloned().and_then(|info| {
                ctx.seam
                    .skill_text(Path::new(&info.path))
                    .ok()
                    .map(|raw| Text {
                        info_index: index,
                        path: PathBuf::from(info.path),
                        raw,
                        list: List::default(),
                    })
            });
            if let Some(parent) = parent {
                self.shadow_stack.push(parent);
            }
        }
        self.read_text(index, ctx);
        self.focus = SkillsFocus::Row;
        Act::Stay
    }

    /// Opens the focused skill's file, including a shadow link's file.
    fn open_file(&self) -> Act {
        if let Some(text) = &self.text {
            return Act::Open(text.path.clone());
        }
        match self.selected_info() {
            Some(info) => Act::Open(PathBuf::from(&info.path)),
            None => Act::Stay,
        }
    }

    /// Flips the focused switch of the selected row. The switch is by
    /// name, so a winner and the rows it shadows flip together.
    fn switch(&mut self, ctx: &Ctx<'_>) -> Act {
        let Some(info) = self.display_info().cloned() else {
            return Act::Stay;
        };
        let name = info.name.clone();
        let SkillsFocus::Switch(scope) = self.focus else {
            return Act::Stay;
        };
        ScopeSwitches::write_then_reread(
            scope,
            self,
            |view, scope| view.on_in_scope(&name, scope),
            |_view, scope, on| ctx.seam.switch_skill(ctx.workspace, &name, scope, on),
            |view| view.reread(ctx),
            |view| view.said = vec![applies_text("skills.disabled", None)],
            // A write may have landed before the error, so the rows
            // show what the files hold before the message does.
            |view, error| view.said = vec![error],
        );
        Act::Stay
    }

    /// Whether `name` is on in `scope`'s own list: a file with no list
    /// starts from none, never an inherited list, since both lists apply
    /// (`docs/configuration.md`, "Layers").
    fn on_in_scope(&self, name: &str, scope: SwitchScope) -> bool {
        let listed = match scope {
            SwitchScope::Project => &self.off.project,
            SwitchScope::Everywhere => &self.off.everywhere,
        };
        !listed.iter().any(|listed| listed == name)
    }

    /// Reads the lists again and refreshes the text currently shown in the
    /// right pane, keeping the selection where it was.
    pub(crate) fn reread(&mut self, ctx: &Ctx<'_>) {
        if let Ok(off) = ctx.seam.skills_disabled(ctx.workspace) {
            self.off = off;
        }
        let index = self.text.as_ref().map(|text| text.info_index);
        if let Some(index) = index {
            self.read_text(index, ctx);
        }
        self.clamp(ctx);
    }

    /// Keeps list and pane scroll positions inside the current layout.
    fn clamp(&mut self, ctx: &Ctx<'_>) {
        let entries = self.entries();
        let takes = Self::skill_rows(&entries);
        let selected = self.list.selected();
        let shown = rows_height(&self.frame(ctx.width, ctx.height), ctx.height);
        self.list.select(selected, entries.len(), shown);
        self.list.rest_on(&takes, entries.len(), shown);
        let frame = self.frame(ctx.width, ctx.height);
        let body_height = frame.split_body.as_ref().map_or(0, |split| {
            rows_height(&frame, ctx.height).saturating_sub(split.right_header.len())
        });
        if self.selected_info().is_none() {
            self.text = None;
            self.shadow_stack.clear();
            return;
        }
        if self.shadow_stack.is_empty()
            && self
                .text
                .as_ref()
                .is_none_or(|text| Some(text.info_index) != self.selected_info_index())
        {
            self.load_selected_text(ctx);
        }
        if let Some(text) = &mut self.text {
            let width = pane_width(ctx.width);
            let lines = crate::markdown::render(&text.raw, crate::text::to_u16(width))
                .lines
                .len();
            let selected = text.list.selected();
            text.list.select(selected, lines, body_height);
        }
    }

    /// The answer to the sent command: any other answer, and an answer to
    /// an older id, is ignored.
    pub(crate) fn answered(&mut self, id: &str, skills: &[SkillInfo], ctx: &Ctx<'_>) {
        if self.awaiting.as_deref() != Some(id) {
            return;
        }
        self.infos = skills.to_vec();
        self.awaiting = None;
        self.clamp(ctx);
    }

    /// The sent command's rejection: only for its id.
    pub(crate) fn rejected(&mut self, id: &str, message: &str) {
        if self.awaiting.as_deref() != Some(id) {
            return;
        }
        self.awaiting = None;
        self.said = vec![message.to_owned()];
    }

    /// The source values read by the skills body, without selection or
    /// scroll position.
    pub(crate) fn slot_value(&self) -> serde_json::Value {
        let text = self.text.as_ref().and_then(|text| {
            self.infos.get(text.info_index).map(|info| {
                serde_json::json!({
                    "open": true,
                    "name": info.name,
                    "path": text.path.to_string_lossy(),
                    "text": text.raw,
                })
            })
        });
        serde_json::json!({
            "skills": self.infos,
            "disabled": {"project": self.off.project, "everywhere": self.off.everywhere},
            "text": text.unwrap_or_else(|| serde_json::json!({"open": false})),
        })
    }

    /// The shared frame: a grouped list and, when it fits, the focused
    /// skill's metadata and Markdown text in a separate pane.
    pub(crate) fn frame(&self, width: usize, height: usize) -> Frame {
        let narrow = width < 80;
        let entries = self.entries();
        let rows = entries
            .iter()
            .enumerate()
            .map(|(row, entry)| match entry {
                SkillEntry::Filter => self.filter_cells(),
                SkillEntry::Message(message) => vec![(message.clone(), None, Ink::Muted)],
                SkillEntry::Group(title, ink) => vec![(title.clone(), None, *ink)],
                SkillEntry::Skill(index) if narrow => {
                    self.infos.get(*index).map_or_else(Vec::new, |info| {
                        self.skill_cells(row, info, body_width(width).saturating_sub(GUTTER))
                    })
                }
                SkillEntry::Skill(index) => self
                    .infos
                    .get(*index)
                    .map_or_else(Vec::new, |info| self.list_cells(row, info)),
            })
            .collect();
        let mut below = self.said.clone();
        if self.awaiting.is_some() {
            below.insert(0, "Reading the skills…".to_owned());
        }
        let split_body = (!narrow).then(|| SplitBody {
            minimum_width: 80,
            right_header: self.right_header(),
            right_body: self.right_body(pane_width(width)),
            right_scroll: self.text.as_ref().map_or(0, |text| text.list.top()),
        });
        let footer = if let Some(filter) = &self.filter {
            if filter.query.is_empty() {
                "↑↓ move · ←→ query · Space type · Backspace erase · PgUp PgDn scroll text · Ctrl+G open file · Esc close"
            } else {
                "↑↓ move · ←→ query · Space type · Backspace erase · PgUp PgDn scroll text · Ctrl+G open file · Esc cancel"
            }
        } else if self.shadow_stack.is_empty() {
            "↑↓ move · ←→ switch · Enter/Space toggle · PgUp PgDn scroll text · / filter · Ctrl+G open file · Esc close"
        } else {
            "↑↓ move · ←→ switch · Enter/Space toggle · PgUp PgDn scroll text · / filter · Ctrl+G open file · Esc back"
        };
        let mut frame = Frame {
            joins: Vec::new(),
            split_body,
            title_accessory: Some(self.title_accessory()),
            chrome: None,
            title: "Skills".to_owned(),
            command: "/skills".to_owned(),
            rows,
            list: if self.focus == SkillsFocus::Row && self.selected_info().is_some() {
                self.list
            } else {
                self.list.blur()
            },
            gutter_mark: ratatui::style::Style::new()
                .fg(Role::Accent.color())
                .add_modifier(ratatui::style::Modifier::BOLD),
            below,
            field: None,
            footer: footer.to_owned(),
            footer_action: true,
        };
        let shown = rows_height(&frame, height);
        if let Some(split) = &mut frame.split_body {
            let body_height = shown.saturating_sub(split.right_header.len());
            let max_scroll = if body_height == 0 {
                0
            } else {
                split
                    .right_body
                    .len()
                    .saturating_sub(body_height.saturating_sub(1))
            };
            split.right_scroll = split.right_scroll.min(max_scroll);
        }
        frame
    }

    fn filter_cells(&self) -> Vec<(String, Option<Spot>, Ink)> {
        let Some(filter) = &self.filter else {
            return Vec::new();
        };
        if filter.query.is_empty() {
            vec![("Type to search".to_owned(), None, Ink::Muted)]
        } else {
            vec![(filter.query.clone(), None, Ink::Plain)]
        }
    }

    /// One compact row in the split layout.
    fn list_cells(&self, row: usize, info: &SkillInfo) -> Vec<(String, Option<Spot>, Ink)> {
        let (mark, mark_ink) = status_mark(info, &self.off);
        let name_ink = if !info.model_invocable || info.shadowed_by.is_some() {
            Ink::Muted
        } else {
            Ink::Plain
        };
        let mut cells = vec![
            (format!("{mark} "), None, mark_ink),
            (info.name.clone(), Some(Spot::Row(row)), name_ink),
        ];
        if !info.shadows.is_empty() {
            cells.push((" ⤳".to_owned(), None, Ink::Role(Role::Warning)));
        }
        if info.shadowed_by.is_some() {
            cells.push((" shadowed".to_owned(), None, Ink::Muted));
        }
        cells
    }

    fn right_header(&self) -> Vec<SplitCells> {
        let Some(info) = self.display_info() else {
            return Vec::new();
        };
        let mut rows = vec![vec![
            (info.name.clone(), None, Ink::Bold(Role::Accent).style()),
            (" · ".to_owned(), None, Ink::Muted.style()),
            (source_word(info), None, source_group(info).3.style()),
            (" · ".to_owned(), None, Ink::Muted.style()),
            (
                if info.model_invocable {
                    "seen by the model".to_owned()
                } else {
                    "hidden from the model".to_owned()
                },
                None,
                Ink::Muted.style(),
            ),
        ]];
        rows.push(vec![(info.path.clone(), None, Ink::Muted.style())]);
        let shadow_rows = self.shadow_rows(info);
        for (at, (path, index)) in shadow_rows.iter().enumerate() {
            let focused = self.focus == SkillsFocus::Shadow(at);
            let background = ratatui::style::Style::new().bg(Role::Surface.color());
            let marker = if focused {
                ratatui::style::Style::new()
                    .fg(Role::Accent.color())
                    .bg(Role::Surface.color())
                    .add_modifier(ratatui::style::Modifier::BOLD)
            } else {
                ratatui::style::Style::default()
            };
            let mut line = vec![
                (if focused { "› " } else { "  " }.to_owned(), None, marker),
                (
                    "⤳ shadows ".to_owned(),
                    None,
                    Ink::Role(Role::Warning).style(),
                ),
            ];
            if let Some(index) = index {
                if let Some(shadow) = self.infos.get(*index) {
                    line.push((source_word(shadow), None, source_group(shadow).3.style()));
                    line.push((
                        format!(" {}", shadow.name),
                        None,
                        Ink::Role(Role::Warning).style(),
                    ));
                }
            } else {
                line.push((path.clone(), None, Ink::Role(Role::Warning).style()));
            }
            if focused {
                for (_, _, style) in line.iter_mut().skip(1) {
                    *style = style.patch(background);
                }
            }
            rows.push(line);
            let path_style = if focused {
                Ink::Muted.style().patch(background)
            } else {
                Ink::Muted.style()
            };
            rows.push(vec![(
                format!("  {path} · Enter to read it"),
                index.map(|_| Spot::Cell(self.list.selected(), at)),
                path_style,
            )]);
        }
        rows.push(self.switch_cells(info));
        rows.push(vec![(
            "rule".to_owned(),
            None,
            Ink::Bold(Role::Warning).style(),
        )]);
        rows
    }

    fn switch_cells(&self, info: &SkillInfo) -> SplitCells {
        let row = self.list.selected();
        let surface = ratatui::style::Style::new().bg(Role::Surface.color());
        let mut cells = Vec::new();
        for (at, (label, scope)) in [
            ("this project", SwitchScope::Project),
            ("everywhere", SwitchScope::Everywhere),
        ]
        .into_iter()
        .enumerate()
        {
            if at > 0 {
                cells.push((" · ".to_owned(), None, Ink::Muted.style()));
            }
            cells.push((format!("{label} "), None, Ink::Muted.style()));
            let focused = self.focus == SkillsFocus::Switch(scope);
            let mark_style = if focused {
                ratatui::style::Style::new()
                    .fg(Role::Accent.color())
                    .bg(Role::Surface.color())
                    .add_modifier(ratatui::style::Modifier::BOLD)
            } else {
                ratatui::style::Style::default()
            };
            cells.push((
                if focused { "› " } else { "  " }.to_owned(),
                None,
                mark_style,
            ));
            let on = self.on_in_scope(&info.name, scope);
            let switch_style = ratatui::style::Style::new().fg(if on {
                Role::Added.color()
            } else {
                Role::Error.color()
            });
            cells.push((
                if on { "[on]" } else { "[off]" }.to_owned(),
                Some(Spot::Switch { row, at }),
                if focused {
                    switch_style.patch(surface)
                } else {
                    switch_style
                },
            ));
        }
        cells
    }

    fn right_body(&self, width: usize) -> Vec<SplitCells> {
        let Some(text) = &self.text else {
            return Vec::new();
        };
        crate::markdown::render(&text.raw, crate::text::to_u16(width))
            .lines
            .into_iter()
            .map(|line| {
                if line.spans.is_empty() {
                    return vec![(String::new(), None, line.style)];
                }
                line.spans
                    .into_iter()
                    .map(|span| (span.content.to_string(), None, span.style.patch(line.style)))
                    .collect()
            })
            .collect()
    }

    /// The counts shown at the right of the title.
    fn title_accessory(&self) -> TitleAccessory {
        let off = self
            .infos
            .iter()
            .filter(|info| visibility(info, &self.off) == Visibility::Off)
            .count();
        let hidden = self
            .infos
            .iter()
            .filter(|info| visibility(info, &self.off) != Visibility::Off && !info.model_invocable)
            .count();
        let mut text = format!("{} skills", self.infos.len());
        if off > 0 {
            text.push_str(&format!(" · {off} off"));
        }
        if hidden > 0 {
            text.push_str(&format!(" · {hidden} hidden"));
        }
        TitleAccessory {
            text,
            style: Ink::Muted.style(),
        }
    }

    /// One narrow row keeps today's description and switches, cutting text
    /// from the tail where the terminal leaves no room.
    fn skill_cells(
        &self,
        index: usize,
        info: &SkillInfo,
        width: usize,
    ) -> Vec<(String, Option<Spot>, Ink)> {
        let selected = index == self.list.selected();
        let visibility = visibility_word(visibility(info, &self.off));
        let full = match shadow_sources(&info.shadows, &self.infos) {
            Some(sources) => format!(" · shadows {}", sources.join(", ")),
            None => String::new(),
        };
        let project = " · this project";
        let everywhere = " · everywhere";
        // Each switch follows a column holding the focus mark, in the
        // place of the space before it, as on `/tools`.
        let widest = format!("{project} {WIDEST_SWITCH}{everywhere} {WIDEST_SWITCH}");
        // The fixed fields exclude the renderer's gutter; `width` is the
        // text area after that gutter.
        let fixed = 3 * text::width(" · ") + text::width(visibility) + text::width(&widest);
        // The clause stays when the fixed fields and both switches leave
        // at least its shortest form; else the fields take that room.
        let keep = !full.is_empty() && width.saturating_sub(fixed) >= text::width(SHADOWS_MIN);
        let room = if keep {
            width.saturating_sub(fixed + text::width(SHADOWS_MIN))
        } else {
            width.saturating_sub(fixed)
        };
        let source = source_word(info);
        let description_room = room.saturating_sub(text::width(&info.name) + text::width(&source));
        let description = text::cut(&info.description, description_room, "…");
        let name_room = room.saturating_sub(text::width(&description) + text::width(&source));
        let name = text::cut(&info.name, name_room, "…");
        let source_room = room.saturating_sub(text::width(&description) + text::width(&name));
        let source = text::cut(&source, source_room, "…");
        let head = format!("{name} · {description} · {source} · {visibility}");
        // Past the switches the clause shows what fits, tail-cut.
        let shadows = if keep {
            let leftover = width.saturating_sub(text::width(&head) + text::width(&widest));
            text::cut(&full, leftover, "…")
        } else {
            String::new()
        };
        let switch = |scope: SwitchScope, at: usize| {
            let (text, ink) =
                ScopeSwitches::mark(selected, self.focus == SkillsFocus::Switch(scope));
            let mark = (text, None, ink);
            let (word, ink) = if self.on_in_scope(&info.name, scope) {
                ("[on]", Ink::Strong)
            } else {
                ("[off]", Ink::Muted)
            };
            [
                mark,
                (word.to_owned(), Some(Spot::Switch { row: index, at }), ink),
            ]
        };
        let [project_mark, project_switch] = switch(SwitchScope::Project, 0);
        let [everywhere_mark, everywhere_switch] = switch(SwitchScope::Everywhere, 1);
        vec![
            {
                let (mark, ink) = status_mark(info, &self.off);
                (format!("{mark} "), None, ink)
            },
            (format!("{head}{project}"), None, Ink::Plain),
            project_mark,
            project_switch,
            (everywhere.to_owned(), None, Ink::Plain),
            everywhere_mark,
            everywhere_switch,
            (shadows, None, Ink::Plain),
        ]
    }
}

/// The shared frame's body width after its two-column inset on each side.
fn body_width(width: usize) -> usize {
    width.saturating_sub(4)
}

/// The right pane's content width at a given terminal width.
fn pane_width(width: usize) -> usize {
    let body = body_width(width);
    body.saturating_sub(body / 2).saturating_sub(2)
}

#[cfg(test)]
#[path = "skills_view_tests.rs"]
mod tests;

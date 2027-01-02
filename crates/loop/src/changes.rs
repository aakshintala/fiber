//! Instruction files changing mid-session (`docs/system-prompt.md`, "When
//! something changes", and "The date"): the turn-start check, the own-edit
//! tracking after a call whose declared paths include a known file, the
//! subdirectory files those paths reach, and the resume fold that rebuilds
//! the same state from the log.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use contract::clock::Clock;
use contract::events::{
    DateChanged, Event, InstructionFile, InstructionReason, InstructionSent, Notice, OpeningMessage,
};
use contract::shapes::{DeclaredEffects, Effect};
use contract::{ActionId, Envelope, ErrorCode};

use crate::Error;
use crate::opening;
use crate::prompt::PromptInputs;

/// A subdirectory instruction file over this many raw bytes is sent as
/// a stub (path, size, headings) instead of its full text, the first
/// time a call touches its directory. At or under the limit it is sent
/// in full, as are all top-level files whatever their size.
const SUBDIRECTORY_STUB_BYTES: u64 = 32768;

/// The `instructions_large` notice for a stubbed subdirectory file: it
/// names the path and size and says a stub was sent. The wording stays
/// true for a later send of a stubbed path at any size: a stubbed path
/// stays a stub whatever its size now.
fn stub_notice(path: &str, size: u64) -> Notice {
    Notice {
        code: ErrorCode::InstructionsLarge,
        message: format!(
            "Instruction file {path} is {size} bytes, so it was sent as a stub instead of the full text."
        ),
        extension: None,
    }
}

/// A file's size and modification time when last read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Stat {
    size: u64,
    mtime: Option<SystemTime>,
}

/// `path`'s size and modification time now. `None` when they cannot be
/// read: the read below says whether the file is gone or unreadable.
pub(crate) fn stat_of(path: &str) -> Option<Stat> {
    let meta = std::fs::metadata(path).ok()?;
    Some(Stat {
        size: meta.len(),
        mtime: meta.modified().ok(),
    })
}

/// What the loop remembers per instruction file path: its size and time
/// when last read, and the size and time of the last `io_failed` notice
/// naming it. The content the model last had lives beside it in
/// [`State::had`], updated as instruction lines render.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Tracked {
    stat: Option<Stat>,
    /// The failing size and time of the last `io_failed` notice naming
    /// the path: `Some(None)` when even the sizes could not be read.
    /// `None` means no notice yet, which differs from a failure whose
    /// sizes are unknown, so the first failure is always named.
    noticed: Option<Option<Stat>>,
}

/// One extension section's files for the turn-start check and the prune
/// check: the extension's name, its files' paths as the manifest names
/// them, and its byte budget, when the manifest gives one.
#[derive(Debug)]
struct Section {
    extension: String,
    paths: Vec<String>,
    budget: Option<u64>,
}

/// The instruction files the model was sent and the directories checked,
/// carried across turns and rebuilt from the log on resume.
#[derive(Debug)]
pub(crate) struct State {
    /// One entry per path the model was sent or a check met, in path
    /// order. A path read as absent stays tracked with `stat: None`: when
    /// it exists again it is `created`, never a diff against the version
    /// before deletion.
    files: BTreeMap<String, Tracked>,
    /// Every directory checked: Fiber home and the repository chain, plus
    /// each subdirectory a call's paths reached. Canonical.
    dirs: BTreeSet<PathBuf>,
    /// The Fiber home and repository-chain directories, whose instruction
    /// files remain uncapped. Subdirectory candidates are capped.
    top_level: BTreeSet<PathBuf>,
    /// The session's added folders, canonical, in log order: never walked
    /// at a build, only through [`State::touch_subdirs`] when a call's
    /// declared paths reach them
    /// (`docs/system-prompt.md`, "Added folders").
    added: Vec<PathBuf>,
    /// The date last given, `YYYY-MM-DD`.
    date: String,
    /// The session's date zone, shared with its opening message.
    time_zone: jiff::tz::TimeZone,
    /// Canonical Fiber home: its directory holds only `AGENTS.md`.
    home: PathBuf,
    /// Whether the home directory's `AGENTS.md` is left out
    /// (`instructions.global`).
    omit_global: bool,
    /// The content the model last had per path, updated as instruction
    /// lines render, live and in `rebuild`.
    pub(crate) had: BTreeMap<String, String>,
    /// Every extension section's files and budget, in send order.
    sections: Vec<Section>,
    /// The subdirectory lines a call queued, written at the next step
    /// start.
    queued: Vec<Event>,
    /// Every path sent as a stub, in path order: a later send of one
    /// stays a stub, whatever its size now. Only grows within a
    /// context; restored from the log's stub lines on resume.
    stubbed: BTreeSet<String>,
}

/// What one turn-start check found.
#[derive(Debug)]
pub(crate) struct Check {
    /// One `instruction_file` per change, in path order.
    pub(crate) files: Vec<InstructionFile>,
    /// One `io_failed` per unreadable tracked file.
    pub(crate) notices: Vec<Notice>,
    /// The new date, when a turn starts on a later date.
    pub(crate) date: Option<DateChanged>,
}

impl State {
    /// Nothing read yet: a `Loop::start` before its opening message, or a
    /// resume over a log holding none. The first turn writes the opening
    /// message and rebuilds the state from it, and never checks this one.
    pub(crate) fn empty(home: &Path) -> Self {
        let home = opening::canonical(home);
        Self {
            files: BTreeMap::new(),
            dirs: BTreeSet::from([home.clone()]),
            top_level: BTreeSet::from([home.clone()]),
            added: Vec::new(),
            date: String::new(),
            time_zone: jiff::tz::TimeZone::UTC,
            home,
            omit_global: false,
            had: BTreeMap::new(),
            sections: Vec::new(),
            queued: Vec::new(),
            stubbed: BTreeSet::new(),
        }
    }

    /// The state the opening message just written describes: each file it
    /// sent with its size and time now, the home and chain directories
    /// checked, and the date given. The baseline the next turn's check
    /// compares against.
    pub(crate) fn initial(
        message: &OpeningMessage,
        workspace: &Path,
        prompt: &PromptInputs,
        pre_stats: &BTreeMap<String, Option<Stat>>,
    ) -> Self {
        let workspace = opening::canonical(workspace);
        let (chain, _) = opening::repo_chain(&workspace);
        let mut state = Self::empty(&prompt.home);
        state.omit_global = !prompt.global_instructions;
        state.dirs.extend(chain.iter().cloned());
        state.top_level.extend(chain);
        // The folders the opening lists: tracked, never walked. Their
        // instruction files send only when a call's paths touch them.
        for root in &message.added_directories {
            state.track_added(Path::new(root));
        }
        // The baseline is the stat taken immediately before the opening
        // build read each file: a change between the stat and the read
        // misses the size-and-time shortcut at the next check and content
        // decides.
        for file in &message.instruction_files {
            state.files.insert(
                file.path.clone(),
                Tracked {
                    stat: pre_stats.get(&file.path).copied().flatten(),
                    noticed: None,
                },
            );
        }
        state.track_sections(&prompt.extension_sections, true, pre_stats);
        state.date = message.environment.date.clone();
        state.time_zone = prompt.time_zone.clone();
        state
    }

    /// The state the log's lines describe: the content fold gives what the
    /// model last had, the parents of every instruction file restore each
    /// directory that held one, the declared paths of every call the
    /// current context started and completed resolve once at the resume
    /// and each subdirectory they reach joins the checked directories,
    /// and the last date wins. A declared path that is no directory at
    /// the resume is dropped. No size or time is remembered, so the first
    /// check reads each file and sends nothing
    /// when its content equals what the model had; a restored subdirectory
    /// queues nothing, and a file created in it later is `created` at the
    /// next check.
    pub(crate) fn resumed(
        lines: &[Envelope],
        workspace: &Path,
        prompt: &PromptInputs,
    ) -> Result<Self, Error> {
        let workspace = opening::canonical(workspace);
        let (chain, _) = opening::repo_chain(&workspace);
        let mut state = Self::empty(&prompt.home);
        state.omit_global = !prompt.global_instructions;
        state.dirs.extend(chain.iter().cloned());
        state.top_level.extend(chain);
        // Today's manifest only: a path the log's opening message sent
        // that the manifest no longer names is not tracked and sends
        // nothing. A resume remembers no sizes or times, so no baseline
        // threads through here.
        state.track_sections(&prompt.extension_sections, false, &BTreeMap::new());
        state.time_zone = prompt.time_zone.clone();
        // Each started call's declared paths, until its completion: only a
        // call that ran and completed touched its directories, as live.
        let mut running: BTreeMap<ActionId, Vec<String>> = BTreeMap::new();
        // The current context's resolved declared paths, of unknown kind
        // until the resume stats each once (`reached` skips any outside
        // the workspace).
        let mut declared = BTreeSet::new();
        for line in lines.iter().filter(|l| l.is_durable()) {
            let Some(event) = Event::from_envelope(line).map_err(Error::Unreadable)? else {
                continue;
            };
            // Every other line changes neither the date nor the checked
            // set: only these five restore the tracked state.
            if let Event::OpeningMessage(message) = &event {
                // A new context: the calls before it touched nothing in it.
                declared.clear();
                state.date = message.environment.date.clone();
                for file in &message.instruction_files {
                    state.files.entry(file.path.clone()).or_default();
                }
                // A new context lists its added folders again: the record
                // the opening carries replaces the tracked ones.
                state.added.clear();
                for root in &message.added_directories {
                    state.track_added(Path::new(root));
                }
            }
            if let Event::DirectoryAdded(added) = &event {
                state.track_added(Path::new(&added.path));
            }
            if let Event::InstructionFile(file) = &event {
                if file.sent == InstructionSent::Stub {
                    // A stub stays a stub across the resume: a later send
                    // of the path re-stubs by size through the same set.
                    state.stubbed.insert(file.path.clone());
                }
                if file.extension.is_some() {
                    // A historical section file: only today's manifest
                    // tracks it, and its directory never becomes checked.
                    if state.extension_of(&file.path).is_some() {
                        state.files.entry(file.path.clone()).or_default();
                    }
                } else {
                    state.files.entry(file.path.clone()).or_default();
                    if let Some(parent) = Path::new(&file.path).parent() {
                        state.dirs.insert(parent.to_path_buf());
                    }
                }
            }
            if let (Event::ToolCallStarted(started), Some(action)) = (&event, &line.action_id)
                && let Some(paths) = &started.declared.paths
            {
                running.insert(action.clone(), paths.clone());
            }
            if let (Event::ToolCallCompleted(_), Some(action)) = (&event, &line.action_id)
                && let Some(paths) = running.remove(action)
            {
                declared.extend(resolve(&workspace, &paths));
            }
            if let Event::DateChanged(changed) = &event {
                state.date = changed.date.clone();
            }
            apply(&mut state.had, &event);
        }
        // Each declared path stat'ed once: a directory at the resume
        // joins the checked directories, anything else is dropped. The
        // walk covers the added folders as well as the workspace.
        let declared: Vec<PathBuf> = declared.into_iter().collect();
        state
            .dirs
            .extend(reached(&workspace, &state.added, &declared));
        Ok(state)
    }

    /// Every section path in `sections` is tracked, present or absent: a
    /// path absent at the build stays tracked with `stat: None`, so its
    /// later appearance is `created` with the full text. With `sized` the
    /// size and time are read now (live); on resume nothing is
    /// remembered. Applied after the instruction files: a path in both
    /// roles is tracked once, and reads as the section's.
    fn track_sections(
        &mut self,
        sections: &[(String, Vec<PathBuf>, Option<u64>)],
        sized: bool,
        pre_stats: &BTreeMap<String, Option<Stat>>,
    ) {
        // A sized build baselines each section file on its pre-read stat,
        // so a change between the stat and the read misses the shortcut
        // at the next check; a resume remembers nothing.
        for (name, paths, budget) in sections {
            let keys: Vec<String> = paths
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            for key in &keys {
                self.files.entry(key.clone()).or_insert_with(|| Tracked {
                    stat: if sized {
                        pre_stats.get(key).copied().flatten()
                    } else {
                        None
                    },
                    noticed: None,
                });
            }
            self.sections.push(Section {
                extension: name.clone(),
                paths: keys,
                budget: *budget,
            });
        }
    }

    /// The section `path` belongs to, when it is a section file.
    fn extension_of(&self, path: &str) -> Option<&str> {
        self.sections
            .iter()
            .find(|section| section.paths.iter().any(|key| key == path))
            .map(|section| section.extension.as_str())
    }

    /// The session's added folders, canonical, in first-event order: the
    /// fold of the `directory_added` lines (`docs/events.md`,
    /// "`directory_added`"). Later calls judge against them with the
    /// workspace.
    pub(crate) fn added(&self) -> &[PathBuf] {
        &self.added
    }

    /// Records an added folder, canonical, in log order: tracked, never
    /// walked. The next call whose declared paths touch it queues its
    /// instruction file through [`State::touch_subdirs`].
    pub(crate) fn track_added(&mut self, root: &Path) {
        let root = opening::canonical(root);
        if !self.added.contains(&root) {
            self.added.push(root);
        }
    }

    /// The turn-start check (`docs/system-prompt.md`, "When something
    /// changes" and "The date"): every tracked file, then every checked
    /// directory's candidate, in path order, with the date change last.
    pub(crate) fn check(&mut self, clock: &dyn Clock) -> Check {
        let mut out = Check {
            files: Vec::new(),
            notices: Vec::new(),
            date: None,
        };
        // Tracked files first, in path order (`BTreeMap` iteration).
        for path in self.files.keys().cloned().collect::<Vec<_>>() {
            self.check_file(&path, &mut out);
        }
        // Then the candidates of checked directories: a path not yet
        // tracked is `created`, with the subdirectory cap where it applies.
        for dir in self.dirs.iter().cloned().collect::<Vec<_>>() {
            self.check_dir(&dir, &mut out);
        }
        out.files.sort_by(|a, b| a.path.cmp(&b.path));
        let today = opening::date_in_zone(clock.wall(), &self.time_zone);
        // A plain string comparison of `YYYY-MM-DD`: only a later date
        // appends a line.
        if today > self.date {
            self.date = today.clone();
            out.date = Some(DateChanged { date: today });
        }
        out
    }

    /// One tracked file against what the model last had: equal size and
    /// time means unchanged; otherwise the content decides. A file read
    /// as absent stays tracked: existing again, it is `created`, never a
    /// diff against the version before deletion.
    fn check_file(&mut self, path: &str, out: &mut Check) {
        let now = stat_of(path);
        let known = self.files.get(path).and_then(|file| file.stat);
        // The size-and-time shortcut: unchanged without reading.
        if let (Some(now), Some(known)) = (now, known)
            && now == known
        {
            return;
        }
        match std::fs::read(path) {
            Ok(bytes) => {
                let content = String::from_utf8_lossy(&bytes).into_owned();
                self.track(path, now);
                let old = self.had.get(path).cloned();
                if old.as_deref() == Some(content.as_str()) {
                    // Touched but identical: sizes move on, nothing sent.
                    return;
                }
                let extension = self.extension_of(path).map(str::to_owned);
                // The raw byte length read now, on stub lines only; the
                // stub renderer reads it back, falling back to the
                // content's length on pre-change lines. Every other line
                // omits it.
                let raw = bytes.len() as u64;
                // A path once sent as a stub stays a stub through growth,
                // shrinkage and delete/recreate; the reason still follows
                // what the model had. Each stub send is followed by its
                // `instructions_large` notice naming the path and size.
                if self.stubbed.contains(path) {
                    out.files.push(InstructionFile {
                        path: path.to_owned(),
                        reason: if old.is_some() {
                            InstructionReason::Changed
                        } else {
                            InstructionReason::Created
                        },
                        extension,
                        content: Some(content),
                        sent: InstructionSent::Stub,
                        size: Some(raw),
                    });
                    out.notices.push(stub_notice(path, raw));
                } else {
                    out.files.push(match old {
                        Some(old) => {
                            let diff = unified_diff(&old, &content, path);
                            // The full text when the diff is longer in bytes
                            // than the new file.
                            let sent = if diff.len() > content.len() {
                                InstructionSent::Full
                            } else {
                                InstructionSent::Diff
                            };
                            InstructionFile {
                                path: path.to_owned(),
                                reason: InstructionReason::Changed,
                                extension: extension.clone(),
                                content: Some(content.clone()),
                                sent,
                                size: None,
                            }
                        }
                        None => InstructionFile {
                            path: path.to_owned(),
                            reason: InstructionReason::Created,
                            extension,
                            content: Some(content),
                            sent: InstructionSent::Full,
                            size: None,
                        },
                    });
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.track(path, None);
                // Gone: one line saying its instructions no longer apply.
                // Still tracked as absent: existing again, it is `created`.
                if self.had.contains_key(path) {
                    out.files.push(InstructionFile {
                        path: path.to_owned(),
                        reason: InstructionReason::Deleted,
                        extension: self.extension_of(path).map(str::to_owned),
                        content: None,
                        sent: InstructionSent::Deleted,
                        size: None,
                    });
                }
            }
            Err(e) => {
                // Unreadable: an unknown baseline with the notice named
                // separately, so the next check reads again even when the
                // size and time match. `None` (no notice yet) differs from
                // `Some(None)` (noticed with unknown sizes), so the first
                // failure is always named.
                let now = stat_of(path);
                let noticed = self.files.get(path).and_then(|file| file.noticed);
                let extension = self.extension_of(path).map(str::to_owned);
                self.track(path, None);
                if noticed != Some(now) {
                    if let Some(file) = self.files.get_mut(path) {
                        file.noticed = Some(now);
                    }
                    // A section file's notice names its section, as at the
                    // build.
                    let failed = Path::new(path);
                    out.notices.push(match extension {
                        Some(name) => opening::section_io_failed(failed, &e, &name),
                        None => opening::io_failed(failed, &e),
                    });
                }
            }
        }
    }

    /// One checked directory's candidate: a path not yet tracked is
    /// `created` with the full text, and one that cannot be read is
    /// named once per change of size and time.
    fn check_dir(&mut self, dir: &Path, out: &mut Check) {
        let (file, notice) = self.adopt(dir, InstructionReason::Created);
        if let Some(file) = file {
            out.files.push(file);
        }
        if let Some(notice) = notice {
            out.notices.push(notice);
        }
    }

    /// Reads `dir`'s candidate into tracking: the global file is
    /// `<home>/AGENTS.md` only, elsewhere [`opening::candidate`]. A
    /// path already tracked, or with no candidate, gives nothing. A
    /// readable candidate gives its `reason` line; a created subdirectory
    /// over the cap is a stub with one notice. A file that is gone gives
    /// nothing, and one that cannot be read is tracked with an unknown
    /// baseline and gives an `io_failed` notice naming it, so a later read
    /// sends it as `created` even when its size and time match the failure's.
    fn adopt(
        &mut self,
        dir: &Path,
        reason: InstructionReason,
    ) -> (Option<InstructionFile>, Option<Notice>) {
        let candidate = if dir == self.home.as_path() {
            // The global file is `<home>/AGENTS.md` only: absent reads
            // as gone, unreadable reads as a notice, through the same
            // arms below.
            (!self.omit_global).then(|| dir.join("AGENTS.md"))
        } else {
            opening::candidate(dir)
        };
        let Some(candidate) = candidate else {
            return (None, None);
        };
        let path = candidate.display().to_string();
        if self.files.contains_key(&path) {
            return (None, None);
        }
        let cap_created = reason == InstructionReason::Created && !self.top_level.contains(dir);
        // A stat taken after the read is stored as the stat of what was
        // read only when nothing moved across the read: on mismatch the
        // torn baseline is kept with no stat, so the next check diffs it
        // instead of re-adopting a second `Created` event.
        let (result, validated) = crate::read_stat::read_validated(&path);
        match result {
            Ok(bytes) => {
                let content = String::from_utf8_lossy(&bytes).into_owned();
                let raw = bytes.len() as u64;
                let stub = cap_created && raw > SUBDIRECTORY_STUB_BYTES;
                self.files.insert(
                    path.clone(),
                    Tracked {
                        stat: validated,
                        noticed: None,
                    },
                );
                let file = InstructionFile {
                    path: path.clone(),
                    reason,
                    extension: None,
                    content: Some(content),
                    sent: if stub {
                        InstructionSent::Stub
                    } else {
                        InstructionSent::Full
                    },
                    size: stub.then_some(raw),
                };
                if stub {
                    self.stubbed.insert(path.clone());
                    (Some(file), Some(stub_notice(&path, raw)))
                } else {
                    (Some(file), None)
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, None),
            Err(e) => {
                let now = stat_of(&path);
                self.files.insert(
                    path,
                    Tracked {
                        stat: None,
                        noticed: Some(now),
                    },
                );
                (None, Some(opening::io_failed(&candidate, &e)))
            }
        }
    }

    /// Records `stat` for a tracked `path`, keeping its notice mark.
    fn track(&mut self, path: &str, stat: Option<Stat>) {
        if let Some(file) = self.files.get_mut(path) {
            file.stat = stat;
        }
    }

    /// A completed call's declared paths (`DeclaredEffects.paths`,
    /// resolved against the workspace and lexically normalised): every
    /// tracked path is re-read, wherever it is, and new subdirectory files
    /// under the workspace are queued for the next step start. Returns the
    /// session's own edits, written at once; the queued lines wait in
    /// [`State::take_queued`]. A call that declares no paths, and paths that
    /// do not resolve, change nothing here.
    pub(crate) fn call_completed(
        &mut self,
        workspace: &Path,
        declared: &DeclaredEffects,
    ) -> Vec<InstructionFile> {
        let Some(paths) = declared.paths.as_ref() else {
            return Vec::new();
        };
        // Resolved once against the workspace and lexically normalised:
        // every tracked path is re-read, wherever it is. Only the
        // subdirectory walk below stays inside the workspace.
        let resolved = resolve(workspace, paths);
        let mut own = Vec::new();
        for resolved in &resolved {
            let key = resolved.display().to_string();
            if !self.files.contains_key(&key) {
                continue;
            }
            // A stat taken after the read is stored as the stat of what was
            // read only when nothing moved across the read: on mismatch
            // the prior tracked stat is kept, so the next check re-reads.
            let (result, validated) = crate::read_stat::read_validated(&key);
            match result {
                Ok(bytes) => {
                    let content = String::from_utf8_lossy(&bytes).into_owned();
                    if let Some(now) = validated {
                        self.track(&key, Some(now));
                    }
                    // Content different from what the model had: the model
                    // saw its own edit, so nothing is sent.
                    if self.had.get(&key).is_none_or(|old| old != &content) {
                        let extension = self.extension_of(&key).map(str::to_owned);
                        own.push(InstructionFile {
                            path: key,
                            reason: InstructionReason::OwnEdit,
                            extension,
                            content: Some(content),
                            sent: InstructionSent::None,
                            size: None,
                        });
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    self.track(&key, None);
                    // The session's own call deleted a tracked file: an
                    // `own_edit` with no content, tracked as absent.
                    if self.had.contains_key(&key) {
                        let extension = self.extension_of(&key).map(str::to_owned);
                        own.push(InstructionFile {
                            path: key,
                            reason: InstructionReason::OwnEdit,
                            extension,
                            content: None,
                            sent: InstructionSent::None,
                            size: None,
                        });
                    }
                }
                // Unreadable: left as it was.
                Err(_) => {}
            }
        }
        self.touch_subdirs(workspace, &resolved);
        own
    }

    /// The prune lines a completed call's result carries
    /// (`docs/system-prompt.md`, "Extension sections"): one per
    /// over-budget section the call's declared paths touch, in
    /// extension-name order, when the call declared a `writes` effect.
    /// Anything else gives nothing. Sizes only are read, never content.
    pub(crate) fn prune_lines(&self, workspace: &Path, declared: &DeclaredEffects) -> Vec<String> {
        if !declared.effects.contains(&Effect::Writes) {
            return Vec::new();
        }
        let Some(paths) = declared.paths.as_ref() else {
            return Vec::new();
        };
        // The same lexical match as the own-edit tracking above.
        let touched: Vec<String> = paths
            .iter()
            .filter_map(|path| clean(&workspace.join(path)))
            .map(|path| path.display().to_string())
            .collect();
        let mut sections: Vec<&Section> = self.sections.iter().collect();
        sections.sort_by(|a, b| a.extension.cmp(&b.extension));
        let mut lines = Vec::new();
        for section in sections {
            let Some(budget) = section.budget else {
                continue;
            };
            if !section.paths.iter().any(|key| touched.contains(key)) {
                continue;
            }
            // Sizes on disk now, absent files skipped: strictly greater
            // means over.
            let size: u64 = section
                .paths
                .iter()
                .filter_map(|key| std::fs::metadata(key).ok())
                .map(|meta| meta.len())
                .sum();
            if size > budget {
                lines.push(opening::budget_line(size, budget));
            }
        }
        lines
    }

    /// Each directory [`reached`] by a call's resolved paths, once per
    /// context: a new directory holding a candidate file queues one
    /// `subdirectory` line with the full text. The walk covers the added
    /// folders as well as the workspace, so touching one queues its
    /// instruction file; the folders themselves are never walked at a
    /// build.
    fn touch_subdirs(&mut self, workspace: &Path, resolved: &[PathBuf]) {
        let fresh: BTreeSet<PathBuf> = reached(workspace, &self.added, resolved)
            .into_iter()
            .filter(|dir| !self.dirs.contains(dir))
            .collect();
        // `BTreeSet` order: the queued lines read in path order.
        for dir in fresh {
            self.dirs.insert(dir.clone());
            let (file, notice) = self.adopt(&dir, InstructionReason::Subdirectory);
            if let Some(file) = file {
                self.queued.push(Event::InstructionFile(file));
            }
            if let Some(notice) = notice {
                self.queued.push(Event::Notice(notice));
            }
        }
    }

    /// The subdirectory lines queued since the last step start, re-read
    /// before they are emitted: a later call in the same batch may have
    /// edited or deleted a queued file, and its own edit already moved
    /// what the model had. A file matching what the model had, or gone,
    /// is dropped; a changed one goes out with its content now; one that
    /// cannot be read is named once per change of size and time.
    pub(crate) fn take_queued(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        for event in std::mem::take(&mut self.queued) {
            let Event::InstructionFile(file) = event else {
                out.push(event);
                continue;
            };
            // A stat taken after the read is stored as the stat of what was
            // read only when nothing moved across the read: on mismatch
            // no stat is stored, so the next check re-reads.
            let (result, validated) = crate::read_stat::read_validated(&file.path);
            match result {
                Ok(bytes) => {
                    let content = String::from_utf8_lossy(&bytes).into_owned();
                    self.track(&file.path, validated);
                    if self.had.get(&file.path) == Some(&content) {
                        // An own edit already moved what the model had.
                        continue;
                    }
                    let raw = bytes.len() as u64;
                    // The stub carries the emit-time raw length for
                    // replay; every other line omits it.
                    if file.reason == InstructionReason::Subdirectory
                        && raw > SUBDIRECTORY_STUB_BYTES
                    {
                        let notice = stub_notice(&file.path, raw);
                        self.stubbed.insert(file.path.clone());
                        out.push(Event::InstructionFile(InstructionFile {
                            content: Some(content),
                            sent: InstructionSent::Stub,
                            size: Some(raw),
                            ..file
                        }));
                        out.push(Event::Notice(notice));
                    } else {
                        // No stub, no size: the queued line already omits
                        // it, so the re-read carries it through unchanged.
                        out.push(Event::InstructionFile(InstructionFile {
                            content: Some(content),
                            ..file
                        }));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    self.track(&file.path, None);
                    // Gone: an own deletion already recorded it, and a
                    // file never sent needs no farewell.
                }
                Err(e) => {
                    let now = stat_of(&file.path);
                    let noticed = self.files.get(&file.path).and_then(|file| file.noticed);
                    self.track(&file.path, None);
                    if noticed != Some(now) {
                        if let Some(tracked) = self.files.get_mut(&file.path) {
                            tracked.noticed = Some(now);
                        }
                        out.push(Event::Notice(opening::io_failed(Path::new(&file.path), &e)));
                    }
                }
            }
        }
        out
    }
}

/// The unified diff from what the model had to what is in force now, with
/// the path as both header lines.
pub(crate) fn unified_diff(old: &str, new: &str, path: &str) -> String {
    similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(path, path)
        .to_string()
}

/// Folds `event` into what the model last had: the opening message sets
/// every file it sent, an instruction file sets or clears its path, and
/// every other line changes nothing. Live rendering and `rebuild` go
/// through this one function, so a diff renders identically on resume.
pub(crate) fn apply(had: &mut BTreeMap<String, String>, event: &Event) {
    // Every other line changes nothing: only these two move what the
    // model last had.
    if let Event::OpeningMessage(message) = event {
        had.clear();
        for file in &message.instruction_files {
            had.insert(file.path.clone(), file.content.clone());
        }
        // Each section file the message sent: a diff renders the same on
        // resume.
        for section in &message.extension_sections {
            for file in &section.files {
                had.insert(file.path.clone(), file.content.clone());
            }
        }
    } else if let Event::InstructionFile(file) = event {
        match &file.content {
            Some(content) => {
                had.insert(file.path.clone(), content.clone());
            }
            None => {
                had.remove(&file.path);
            }
        }
    }
}

/// A call's declared `paths` resolved against the workspace and lexically
/// normalised; a path that does not resolve is dropped.
fn resolve(workspace: &Path, paths: &[String]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter_map(|declared_path| clean(&workspace.join(declared_path)))
        .collect()
}

/// The subdirectories `resolved` paths reach: for each path under the
/// workspace or an added folder, the ancestors strictly below the root it
/// sits under up to its parent, the path itself when it is a directory,
/// and the added root itself when a path sits at or under it. Paths
/// outside every root reach none. The workspace walk reads exactly as
/// before; only the added roots are new.
fn reached(workspace: &Path, added: &[PathBuf], resolved: &[PathBuf]) -> BTreeSet<PathBuf> {
    let mut dirs = BTreeSet::new();
    for resolved in resolved {
        let bases = std::iter::once(workspace).chain(added.iter().map(PathBuf::as_path));
        for base in bases {
            if resolved.strip_prefix(base).is_err() {
                continue;
            }
            // An added root the paths touch joins the checked set, so its
            // own instruction file sends on touch. The workspace is
            // already checked from the chain.
            if base != workspace {
                dirs.insert(base.to_path_buf());
            }
            let mut parent = resolved.parent();
            while let Some(dir) = parent {
                if dir == base || dir.strip_prefix(base).is_err() {
                    break;
                }
                dirs.insert(dir.to_path_buf());
                parent = dir.parent();
            }
            // A shell search declaring `sub/` reaches `sub/AGENTS.md`.
            if resolved.is_dir() {
                dirs.insert(resolved.clone());
            }
        }
    }
    dirs
}

/// `path` with `.` dropped and `..` applied lexically, without touching
/// the file system. `None` when `..` climbs past the root: the path does
/// not resolve.
fn clean(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(name) => out.push(name),
        }
    }
    Some(out)
}

#[cfg(test)]
#[path = "changes_tests.rs"]
mod tests;

//! The session screen's side panel cards: their order and rows, drawn
//! into the panel rect (`docs/tui.md`, "The panel"). Card text starts past
//! the draggable edge Part 1 draws, with one margin column each side.

use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::App;
use crate::app::panel::{Branch, Spot};
use crate::changed_files_view;
use crate::format;
use crate::mouse::{Target, TargetId};
use crate::surface;
use crate::swapped::compact;
use crate::theme::{Role, style};

pub(crate) mod delegates;
pub(crate) mod quota;
mod selection;

/// The visible mode when the session's events do not disable the reviewer.
/// `session_started` establishes this mode; `reviewer_disabled` selects
/// `yolo` (`docs/permissions.md`, "One mode").
pub(super) const PERMISSION_MODE: &str = "auto";

/// The attached or open delegate's effective permission label.
pub(super) fn permission_mode(app: &App) -> &'static str {
    let panel = app.panel_state();
    let reviewer_disabled = match app.delegate_session() {
        Some(session) => panel.delegate_reviewer_disabled_for(&session),
        None => panel.reviewer_disabled(),
    };
    if reviewer_disabled {
        "yolo"
    } else {
        PERMISSION_MODE
    }
}

/// One card the panel draws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Card {
    /// The attached session: its directory, model, context, spend, speed,
    /// turns and MCP servers down (`docs/tui.md`, "The panel").
    Session,
    /// The files with the most lines changed, and totals (`docs/tui.md`,
    /// "The panel").
    ChangedFiles,
    /// How many jobs run, listed while open (`docs/tui.md`, "The panel").
    Jobs,
    /// The running delegates, two rows each (`docs/tui.md`, "The panel").
    Delegates,
    /// Each provider credential label's reported quota limits.
    Quota,
    /// An extension's widget, by its index among the widgets in arrival
    /// order.
    Widget(usize),
}

/// The name a saved entry uses for installed pair `(extension, widget)`:
/// `"<extension>/<widget>"`. One entry names every pair its form equals,
/// so when a `/` sits inside an id one entry can name two pairs.
///
/// debt: structured card entries, drop the formatted-string match once
/// `host.widget` rejects `/` in widget ids.
pub(crate) fn pair_name(extension: &str, widget: &str) -> String {
    format!("{extension}/{widget}")
}

/// The installed pairs saved entry `name` stands for, by index: every
/// pair whose `"<extension>/<widget>"` form `name` equals, in arrival
/// order.
pub(crate) fn named_pairs<E: AsRef<str>, W: AsRef<str>>(
    name: &str,
    widgets: &[(E, W)],
) -> Vec<usize> {
    widgets
        .iter()
        .enumerate()
        .filter(|(_, (extension, widget))| pair_name(extension.as_ref(), widget.as_ref()) == name)
        .map(|(at, _)| at)
        .collect()
}

/// Whether saved entry `name` hides an installed widget: it starts with
/// `-` and the rest names an installed pair's
/// `"<extension>/<widget>"` form.
pub(crate) fn hides_pair<E: AsRef<str>, W: AsRef<str>>(name: &str, widgets: &[(E, W)]) -> bool {
    hide_target(name).is_some_and(|target| !named_pairs(target, widgets).is_empty())
}

/// The saved entry that hides widget `name`: `-<name>`.
pub(crate) fn hide_entry(name: &str) -> String {
    format!("-{name}")
}

/// Whether saved entry `name` is a hide entry: a leading `-`.
pub(crate) fn is_hide_entry(name: &str) -> bool {
    name.starts_with('-')
}

/// The widget name saved hide entry `name` hides: `name` without its
/// leading `-`, or `None` when `name` is not a hide entry.
pub(crate) fn hide_target(name: &str) -> Option<&str> {
    name.strip_prefix('-')
}

/// The cards the panel draws, in order: `list`'s names first, then every
/// present widget the list does not name, in arrival order. A name that
/// places no card places nothing, and a card placed once is not placed
/// again. A widget draws unless a `-` entry names it, so unticking a
/// widget hides it while the entry stays to keep it hidden on reinstall.
/// Pairs, not formatted strings: one entry names every installed pair
/// whose `"<extension>/<widget>"` form equals it.
pub(crate) fn cards(list: &[String], widgets: &[(&str, &str)]) -> Vec<Card> {
    // The installed pairs a `-` entry hides, by index: one entry names
    // every pair its form equals, so a hidden pair stays hidden on
    // reinstall.
    let hidden: Vec<usize> = list
        .iter()
        .filter_map(|name| hide_target(name))
        .flat_map(|target| named_pairs(target, widgets))
        .collect();
    let mut out = Vec::new();
    for name in list {
        if is_hide_entry(name) {
            continue;
        }
        if name == "quota" && !out.contains(&Card::Quota) {
            out.push(Card::Quota);
            continue;
        }
        if name == "session" && !out.contains(&Card::Session) {
            out.push(Card::Session);
            continue;
        }
        if name == "changed_files" && !out.contains(&Card::ChangedFiles) {
            out.push(Card::ChangedFiles);
            continue;
        }
        if name == "jobs" && !out.contains(&Card::Jobs) {
            out.push(Card::Jobs);
            continue;
        }
        if name == "delegates" && !out.contains(&Card::Delegates) {
            out.push(Card::Delegates);
            continue;
        }
        for at in named_pairs(name, widgets) {
            if !out.contains(&Card::Widget(at)) {
                out.push(Card::Widget(at));
            }
        }
    }
    for (at, _) in widgets.iter().enumerate() {
        if !out.contains(&Card::Widget(at)) && !hidden.contains(&at) {
            out.push(Card::Widget(at));
        }
    }
    out
}

/// One drawn row: its line, the target it is, if any, the tint behind a
/// card's text row, and whether it is a card's edge row.
pub(crate) struct Row {
    pub(crate) line: Line<'static>,
    pub(crate) spot: Option<Spot>,
    pub(crate) tint: Option<Role>,
    pub(crate) edge: bool,
}

/// Card rows with the fitted lines whose extension click ranges need painting.
struct CardRows {
    rows: Vec<Row>,
    fitted: Vec<Option<crate::ext::spans::FittedLine>>,
}

impl CardRows {
    fn builtin(rows: Vec<Row>) -> Self {
        let fitted = vec![None; rows.len()];
        Self { rows, fitted }
    }
}

/// Every card's rows, top to bottom, with one blank row between cards;
/// `width` is the panel rect's.
pub(crate) fn rows(app: &App, width: u16) -> Vec<Row> {
    rows_and_delegates(app, width).0
}

/// [`rows`], with the Delegates card's row indices when it draws.
pub(crate) fn rows_and_delegates(app: &App, width: u16) -> (Vec<Row>, Option<Range<usize>>) {
    let (rows, span, _) = collect_rows_with_clicks(app, width, &mut None);
    (rows, span)
}

/// Builds rows and retains fitted replacement lines for click painting.
fn collect_rows_with_clicks(
    app: &App,
    width: u16,
    countdown: &mut Option<(usize, usize)>,
) -> (
    Vec<Row>,
    Option<Range<usize>>,
    Vec<Option<crate::ext::spans::FittedLine>>,
) {
    let widgets = app.panel_state().widgets();
    let names: Vec<(&str, &str)> = widgets
        .iter()
        .map(|widget| (widget.extension.as_str(), widget.widget.as_str()))
        .collect();
    // Without colour each card is a thin box: the sides take one column
    // each, so the text fits two narrower (`docs/tui.md`, "Look").
    let text = card_text_width(width);
    let mut out = Vec::new();
    let mut fitted = Vec::new();
    let mut span = None;
    for card in cards(app.panel_cards(), &names) {
        let mut local_countdown = None;
        let card_rows = card_rows(app, &card, text, &mut local_countdown);
        let card_fitted = card_rows.fitted;
        let drawn = fit_rows(card_rows.rows, text);
        if drawn.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(Row {
                line: Line::raw(""),
                spot: None,
                tint: None,
                edge: false,
            });
            fitted.push(None);
        }
        // Each card sits on its own surface tint with half-block edges
        // (`docs/tui.md`, "Look"); the blank row between cards stays
        // untinted.
        let edge = usize::from(width.saturating_sub(1));
        let card_start = out.len();
        out.push(Row {
            line: surface::edge_row(edge, Role::Surface, true),
            spot: None,
            tint: None,
            edge: true,
        });
        fitted.push(None);
        if card == Card::Delegates {
            span = Some(card_start..card_start + drawn.len() + 2);
        }
        if let Some((row, column)) = local_countdown {
            *countdown = Some((out.len() + row, column));
        }
        for (mut row, fitted_line) in drawn.into_iter().zip(card_fitted) {
            row.tint = Some(Role::Surface);
            out.push(row);
            fitted.push(fitted_line);
        }
        out.push(Row {
            line: surface::edge_row(edge, Role::Surface, false),
            spot: None,
            tint: None,
            edge: true,
        });
        fitted.push(None);
    }
    (out, span, fitted)
}

/// Draws every card's rows into the panel rect: each card on its surface
/// tint from the column's second column, its text at `area.x + 3`,
/// `area.width - 4` columns wide, the first card on `area.y + 1`. The
/// blank row between cards shows the region's `panel` tint. Without
/// colour each card is a thin box instead: no tint is laid, the edge
/// rows already draw ┌─┐ and └─┘, and each text row takes │ sides on the
/// card's columns, so targets keep the narrowed visible text.
pub(crate) fn draw(app: &App, area: Rect, buf: &mut Buffer, targets: &mut Vec<Target>) {
    // The text width rows_and_delegates fits to: two narrower where a
    // box takes the sides.
    let text = card_text_width(area.width);
    let width = u16::try_from(text).unwrap_or(u16::MAX);
    let mut countdown = None;
    let (rows, span, fitted) = collect_rows_with_clicks(app, area.width, &mut countdown);
    // A screen that grew never shows a gap: a scroll past the end clamps
    // when drawn.
    let height = usize::from(area.height.saturating_sub(1));
    let skip = app
        .panel_state()
        .scroll()
        .min(rows.len().saturating_sub(height));
    let card_x = area.x.saturating_add(1);
    let card_w = area.width.saturating_sub(1);
    // Without colour the rows already carry the box: no tint is laid,
    // so every cell keeps the terminal's default colours.
    let boxed = surface::box_fit(area.width);
    // The doc counts two columns of padding from the slab, so the text
    // starts two columns past it (`docs/tui.md`, "The panel").
    let x = area.x.saturating_add(3);
    let mut y = area.y.saturating_add(1);
    let mut drawn: usize = 0;
    for (index, row) in rows.iter().enumerate().skip(skip) {
        if y >= area.bottom() {
            break;
        }
        if row.edge {
            buf.set_line(card_x, y, &row.line, card_w);
        } else {
            if let Some(tint) = row.tint
                && !boxed
            {
                buf.set_style(
                    Rect::new(card_x, y, card_w, 1),
                    Style::new().bg(tint.color()),
                );
            }
            buf.set_line(x, y, &row.line, width);
            if let Some((at, column)) = countdown
                && at == index
                && column < text.saturating_sub(1)
            {
                ask_countdown(app);
            }
            if boxed {
                surface::draw_sides(buf, Rect::new(card_x, y, card_w, 1));
            }
            if let Some(spot) = row.spot {
                let wide = u16::try_from(row.line.width().min(text)).unwrap_or(u16::MAX);
                targets.push(Target {
                    id: TargetId::Panel(spot),
                    rect: Rect::new(x, y, wide, 1),
                });
            }
            if let Some(line) = fitted.get(index).and_then(Option::as_ref) {
                super::marks::paint_fitted_clicks(
                    &app.pages().ext.cache,
                    line,
                    Rect::new(x, y, width, 1),
                    targets,
                );
            }
        }
        y = y.saturating_add(1);
        drawn = drawn.saturating_add(1);
    }
    // A drawn delegates state row's spinner moves on the tick. The
    // card's first two rows are its edge and title: the ask range counts
    // from the first delegate row. An empty range asks nothing, so the
    // range needs no guard.
    // The selection reads the same shown rows the draw kept.
    selection::note(
        app,
        &rows,
        skip,
        x,
        area.y.saturating_add(1),
        area.bottom(),
        text,
    );
    super::marks::paint_selection(app, buf, crate::app::SurfaceId::Panel, area);
    // An empty range asks nothing: `ask` fires only on a contained state row.
    if let Some(span) = span {
        let from = skip.max(span.start);
        let to = skip.saturating_add(drawn).min(span.end);
        let first = span.start.saturating_add(2);
        delegates::ask(
            app,
            from.max(first).saturating_sub(first)..to.saturating_sub(first),
        );
    }
}

/// A card's title row at `text` columns: `name` bold on the left, the
/// figures right-aligned (`docs/tui.md`, "The panel"). The name is cut
/// from the left when the two cannot fit.
fn title_row(name: &str, figures: Vec<Span<'static>>, text: usize) -> Row {
    let right_w: usize = figures
        .iter()
        .map(|span| format::width(&span.content))
        .sum();
    let room = text.saturating_sub(right_w.saturating_add(1));
    let shown = crate::text::cut_left(name, room.max(1));
    let used = format::width(&shown);
    let pad = text.saturating_sub(used + right_w).max(1);
    let mut spans = vec![Span::styled(
        shown,
        style(Role::Text).add_modifier(Modifier::BOLD),
    )];
    spans.push(Span::raw(" ".repeat(pad)));
    spans.extend(figures);
    Row {
        line: Line::from(spans),
        spot: None,
        tint: None,
        edge: false,
    }
}

/// `n` running: "1 running", "0 running".
fn running_figure(n: usize) -> String {
    let count = u64::try_from(n).unwrap_or(u64::MAX);
    if count == 1 {
        "1 running".to_owned()
    } else {
        format!("{count} running")
    }
}

/// `rows` with each row wider than `text` cut to fit, its last cell a
/// `…` in the style of the span it cuts (`docs/tui.md`, "The panel"). A
/// row keeps its target, tint and spans before the cut.
fn fit_rows(rows: Vec<Row>, text: usize) -> Vec<Row> {
    rows.into_iter()
        .map(|mut row| {
            if row.line.width() > text {
                row.line.spans = fit_spans(std::mem::take(&mut row.line.spans), text);
            }
            row
        })
        .collect()
}

/// `spans` cut to `text` columns, ending in `…`.
pub(super) fn fit_spans(spans: Vec<Span<'static>>, text: usize) -> Vec<Span<'static>> {
    let room = text.saturating_sub(1);
    let mut out = Vec::new();
    let mut used = 0;
    for span in spans {
        let width = format::width(&span.content);
        if used + width <= room {
            used += width;
            out.push(span);
            continue;
        }
        let kept = format::cut(&span.content, room - used);
        out.push(Span::styled(format!("{kept}\u{2026}"), span.style));
        return out;
    }
    out
}

/// One card's rows at `text` columns: its title row, then its content
/// rows. A card with no content rows draws nothing: no edge, no title
/// and no blank row (`docs/tui.md`, "The panel"). Title rows carry no
/// target, except the Jobs title, whose `▸` toggles the list.
fn card_rows(
    app: &App,
    card: &Card,
    text: usize,
    countdown: &mut Option<(usize, usize)>,
) -> CardRows {
    let bound = super::notice_rows::frame_bound(app);
    match card {
        Card::Session => {
            let built_in = session_rows(app, text, countdown);
            let files = super::status_rows::ranked_files(app.panel_state().changes());
            let input = super::status_rows::status_input(app, &files, bound.flat).session;
            card_slot_rows(
                &bound,
                "card:session",
                crate::ext::Input::Card(crate::ext::Card::Session(input)),
                text,
                built_in,
            )
        }
        Card::ChangedFiles => {
            let content = changed_files_rows(app, text);
            if content.is_empty() {
                return CardRows::builtin(Vec::new());
            }
            let count = app.panel_state().changes().len();
            let mut built_in = vec![title_row(
                "Changed files",
                vec![Span::styled(count.to_string(), style(Role::Muted))],
                text,
            )];
            built_in.extend(content);
            let files = super::status_rows::ranked_files(app.panel_state().changes());
            let input = super::status_rows::status_input(app, &files, bound.flat).changed_files;
            card_slot_rows(
                &bound,
                "card:changed_files",
                crate::ext::Input::Card(crate::ext::Card::ChangedFiles(input)),
                text,
                built_in,
            )
        }
        Card::Jobs => {
            let running = app.panel_state().running_jobs();
            if running.is_empty() {
                return CardRows::builtin(Vec::new());
            }
            let figure = running_figure(running.len());
            let mut title = title_row(
                "Jobs",
                vec![
                    Span::styled(figure, style(Role::Attention)),
                    Span::styled(" \u{25b8}", style(Role::Muted)),
                ],
                text,
            );
            title.spot = Some(Spot::Jobs);
            let mut built_in = vec![title];
            built_in.extend(jobs_rows(app));
            let jobs: Vec<_> = running
                .iter()
                .map(|(id, description)| crate::ext::Job {
                    job_id: id.0.as_str(),
                    description,
                })
                .collect();
            let input = crate::ext::Input::Card(crate::ext::Card::Jobs(crate::ext::JobsCard {
                jobs: &jobs,
                open: app.panel_state().jobs_open(),
                flat: bound.flat,
            }));
            card_slot_rows(&bound, "card:jobs", input, text, built_in)
        }
        Card::Delegates => {
            let content = delegates::rows_with_done(app, text);
            if content.is_empty() {
                return CardRows::builtin(Vec::new());
            }
            let running = app.panel_state().running_delegates().len();
            let figure = if running > 0 {
                Span::styled(running_figure(running), style(Role::Attention))
            } else {
                Span::styled(running_figure(running), style(Role::Muted))
            };
            let mut built_in = vec![title_row("Delegates", vec![figure], text)];
            built_in.extend(content);
            let input = crate::ext::Input::Card(crate::ext::Card::Delegates(delegates_card_input(
                app, bound.flat,
            )));
            card_slot_rows(&bound, "card:delegates", input, text, built_in)
        }
        Card::Quota => CardRows::builtin(quota::rows(app, text)),
        Card::Widget(at) => {
            let built_in = widget_rows(app, *at);
            let Some(widget) = widget_card_input(app, *at, bound.flat) else {
                return CardRows::builtin(built_in);
            };
            let slot = format!("card:{}/{}", widget.extension, widget.widget);
            card_slot_rows(
                &bound,
                &slot,
                crate::ext::Input::Card(crate::ext::Card::Widget(widget)),
                text,
                built_in,
            )
        }
    }
}

/// Draws a card through its slot, with the terminal's rows as `builtin()`.
fn card_slot_rows(
    bound: &crate::ext::Bound,
    slot: &str,
    input: crate::ext::Input<'_>,
    text: usize,
    built_in: Vec<Row>,
) -> CardRows {
    if built_in.is_empty() {
        return CardRows::builtin(built_in);
    }
    let builtin = &|_: &crate::ext::Input<'_>, _width: u16| {
        built_in
            .iter()
            .map(|row| crate::ext::spans::from_ratatui(&row.line.spans))
            .collect()
    };
    let width = u16::try_from(text).unwrap_or(u16::MAX);
    let Some(lines) = bound.slot_lines(crate::ext::SlotDraw::Paint, slot, &input, width, builtin)
    else {
        return CardRows::builtin(built_in);
    };
    let shared_spot = built_in.first().and_then(|first| {
        first
            .spot
            .filter(|spot| built_in.iter().all(|row| row.spot == Some(*spot)))
    });
    CardRows {
        rows: lines
            .iter()
            .map(|line| Row {
                line: line.line.clone(),
                spot: shared_spot,
                tint: None,
                edge: false,
            })
            .collect(),
        fitted: lines.iter().cloned().map(Some).collect(),
    }
}

/// The `card:<extension>/<widget>` input shared with narrow widget rows.
pub(super) fn widget_card_input(
    app: &App,
    at: usize,
    flat: bool,
) -> Option<crate::ext::WidgetCard<'_>> {
    let widget = app.panel_state().widgets().get(at)?;
    Some(crate::ext::WidgetCard {
        extension: &widget.extension,
        widget: &widget.widget,
        lines: &widget.lines,
        open: app.widget_open(),
        flat,
    })
}

/// The `card:delegates` input shared with narrow running-delegate rows.
pub(super) fn delegates_card_input(app: &App, flat: bool) -> crate::ext::DelegatesCard<'_> {
    let mut delegates: Vec<_> = app
        .panel_state()
        .running_delegates()
        .into_iter()
        .map(|(started, description)| delegate_input(app, started, description, None))
        .collect();
    delegates.extend(app.panel_state().finished_delegates().into_iter().map(
        |(started, description, outcome)| delegate_input(app, started, description, Some(outcome)),
    ));
    crate::ext::DelegatesCard { delegates, flat }
}

/// One delegate's source values for the `card:delegates` renderer.
fn delegate_input<'a>(
    app: &'a App,
    started: &'a contract::events::DelegateStarted,
    description: &'a str,
    outcome: Option<contract::events::Outcome>,
) -> crate::ext::Delegate<'a> {
    let panel = app.panel_state();
    let status = app
        .delegate_row(&started.delegate_session_id)
        .and_then(|row| row.status.as_ref());
    let finished = panel.finished_figures(&started.job_id);
    let calls = status
        .map(|status| status.calls)
        .or_else(|| finished.and_then(|(calls, _)| calls))
        .unwrap_or_default();
    let ended = outcome.and_then(|_| {
        let status_started = status?.started;
        finished.map(|(_, elapsed)| status_started.saturating_add(elapsed))
    });
    crate::ext::Delegate {
        job_id: started.job_id.0.as_str(),
        description,
        model: &started.model,
        calls,
        step: status.and_then(|status| status.step.as_deref()),
        started: status.map(|status| status.started),
        outcome,
        ended,
        cost: status
            .map(|status| (status.spend.cost, status.spend.subscription_cost))
            .or_else(|| panel.finished_cost(&started.job_id)),
    }
}
/// The Session card's rows at `text` columns in `docs/tui.md` order:
/// the working-directory title, the branch slot, the model slot, the
/// context bar with its compaction and explainer rows, then every figure
/// row. Each slot draws from the first frame; the branch text outside
/// a repository and the trailing tools line stay conditional. Labels
/// read dim with their figures right-aligned in the text colour; the
/// bar is 17 cells of `▆` toward the compaction point.
fn session_rows(app: &App, text: usize, countdown: &mut Option<(usize, usize)>) -> Vec<Row> {
    let panel = app.panel_state();
    let mut out = Vec::new();
    // While a Fiber delegate's view is open every figure below reads
    // the delegate's fold, defaulting to its unknown form; else the
    // parent's (`docs/tui.md`, "Swapped views").
    let followed = app.delegate_session();
    let item = followed.as_ref().and(app.item_view());
    // The title names the card, with the permission mode right-aligned;
    // the working directory is the first row under it, blank until the
    // first status names it, so no row moves when it lands
    // (`docs/tui.md`, "The panel"). A delegate's view titles the card
    // with its description, keeping the parent chrome.
    let name = match item.as_ref() {
        Some(view) => format!("◆ {}", view.description),
        None => "Session status".to_owned(),
    };
    // A finished delegate's view appends its outcome beside the mode.
    let finished = item
        .as_ref()
        .and_then(|view| (!view.running).then(|| view.word.clone()));
    let mut figures = vec![Span::styled(permission_mode(app), style(Role::Attention))];
    if let Some(outcome) = finished.as_deref() {
        figures.push(Span::styled(format!(" · {outcome}"), style(Role::Muted)));
    }
    out.push(title_row(&name, figures, text));
    let workspace = match followed.as_ref() {
        Some(session) => panel
            .delegate_status_for(session)
            .map(|status| status.workspace.as_str())
            .unwrap_or(""),
        None => panel
            .status()
            .map(|status| status.workspace.as_str())
            .unwrap_or(""),
    };
    out.push(Row {
        line: Line::from(workspace.to_owned()),
        spot: None,
        tint: None,
        edge: false,
    });
    out.push(match followed.as_ref() {
        Some(session) => delegate_branch_row(app, session),
        None => branch_row(app),
    });
    let model = match followed.as_ref() {
        Some(session) => panel.delegate_model_for(session),
        None => panel.session_model(),
    };
    // The model slot stays fixed from the first frame: blank until a
    // `session_status` or a preamble names the model, with no
    // placeholder text.
    let (thinking, thinking_now) = match followed.as_ref() {
        Some(session) => (
            panel.delegate_thinking_for(session),
            panel.delegate_thinking_now_for(session),
        ),
        None => (panel.thinking(), panel.thinking_now()),
    };
    match model {
        Some(model) => {
            // The model in accent, the thinking level right-aligned in
            // attention, with a dim `∴` after it while the model thinks
            // (`docs/tui.md`, "The panel").
            let line = match thinking {
                Some(thinking) => {
                    let mut right = vec![Span::styled(thinking.to_owned(), style(Role::Attention))];
                    if thinking_now {
                        right.push(Span::styled(" ∴", style(Role::Muted)));
                    }
                    sides_spans(
                        vec![Span::styled(model.to_owned(), style(Role::Accent))],
                        right,
                        text,
                    )
                }
                None => Line::from(vec![Span::styled(model.to_owned(), style(Role::Accent))]),
            };
            out.push(Row {
                line,
                spot: Some(Spot::Model),
                tint: None,
                edge: false,
            });
        }
        None => out.push(Row {
            line: Line::from(""),
            spot: Some(Spot::Model),
            tint: None,
            edge: false,
        }),
    }
    let status = match followed.as_ref() {
        Some(session) => panel.delegate_status_for(session),
        None => panel.status(),
    };
    let usage = followed
        .as_ref()
        .and_then(|session| panel.delegate_usage_for(session));
    let spend = match (status, usage) {
        (Some(_), Some(usage)) if usage.usage_is_latest => Some(usage.usage),
        (Some(status), _) => Some(&status.spend),
        (None, Some(usage)) => Some(usage.usage),
        (None, None) => None,
    };
    let status_context = status
        .and_then(|status| status.context.as_ref())
        .map(|context| context.tokens);
    let context_tokens = match usage {
        Some(usage) if usage.context_is_latest => usage.context_tokens,
        Some(usage) => status_context.or(usage.context_tokens),
        None => status_context,
    };
    let context = match followed.as_ref() {
        Some(session) => panel
            .delegate_window_for(session)
            .filter(|window| *window > 0)
            .zip(context_tokens),
        None => app.session().and_then(|session| {
            let window = panel.window_for(session).filter(|window| *window > 0)?;
            Some((window, context_tokens?))
        }),
    };
    // The context bar and the two lines under it draw from the first
    // frame. Figures not known yet show dim dashes, so no row moves
    // when preamble, status or usage folds land (`docs/tui.md`, "The panel").
    // The compaction line follows the preamble alone; the bar fill, the
    // size and the share follow the latest status or session-model usage.
    let trigger = match followed.as_ref() {
        Some(session) => panel.delegate_trigger_for(session),
        None => panel.trigger_at(),
    };
    let compaction = match trigger {
        Some(trigger) => format!("compacts at {}", compact(trigger)),
        None => "compacts at —".to_owned(),
    };
    let (fill, size, share) = match context {
        Some((window, tokens)) => {
            let pct = tokens.saturating_mul(100) / window;
            (
                bar_spans(tokens, window, trigger, 17),
                Span::raw(compact(tokens)),
                format!("{pct}% of window"),
            )
        }
        // The empty bar: 17 cells of track and a dim dash for the size.
        None => (
            bar_spans(0, 1, trigger, 17),
            Span::styled("—", style(Role::Muted)),
            "—".to_owned(),
        ),
    };
    // The bar: 17 cells toward the compaction point, the marker, and
    // the context size right-aligned (`docs/tui.md`, "The panel").
    out.push(Row {
        line: sides(fill, size, text),
        spot: Some(Spot::Context),
        tint: None,
        edge: false,
    });
    out.push(Row {
        line: sides(
            vec![Span::styled(compaction, style(Role::Muted))],
            Span::styled(share, style(Role::Muted)),
            text,
        ),
        spot: Some(Spot::Context),
        tint: None,
        edge: false,
    });
    // Every figure row draws from the first frame: a figure not known
    // yet shows a dim dash, so no row moves when its data arrives
    // (`docs/tui.md`, "The panel").
    let budget = match followed.as_ref() {
        Some(session) => panel.delegate_budget_for(session),
        None => panel.budget(),
    };
    // A model with no prompt cache has no countdown to reserve a row for
    // (`docs/model-routing.md`, "The scripted provider"). The model is
    // known from the first preamble, before any `session_status` folds.
    let cached = model.is_none_or(contract::model::has_prompt_cache);
    match spend {
        Some(spend) => {
            let tokens = &spend.tokens;
            let written = tokens
                .cache_write
                .values()
                .fold(0u64, |sum, n| sum.saturating_add(*n));
            let inside = tokens
                .input
                .saturating_add(tokens.cache_read)
                .saturating_add(written);
            out.push(figure_row(
                "tokens in / out",
                format!(
                    "{} / {}",
                    format::tokens_figure(inside),
                    format::tokens_figure(tokens.output)
                ),
                Some(Spot::Usage),
                text,
            ));
            // A cache-hit rate needs input read in: with none read, the
            // row holds its placeholder rather than a division.
            if inside > 0 {
                let hits = tokens
                    .cache_read
                    .saturating_mul(100)
                    .checked_div(inside)
                    .unwrap_or(0);
                out.push(figure_row(
                    "cache hits",
                    format!("{hits}%"),
                    Some(Spot::Usage),
                    text,
                ));
            } else {
                out.push(reserved_row("cache hits", Some(Spot::Usage), text));
            }
            // "cache resets in": the pinned expiry counted down on the
            // frame's wall time — a dim dash before the first request,
            // whole minutes, seconds under the last minute, "expired"
            // in attention once the lifetime has passed
            // (`docs/tui.md`, "The panel").
            match status.and_then(|status| status.cache_expires) {
                None if !cached => {}
                None => out.push(reserved_row("cache resets in", Some(Spot::Usage), text)),
                Some(expiry) => {
                    let value = countdown_span(
                        expiry,
                        app.motion().wall_ms().unwrap_or(0),
                        style(Role::Text),
                    );
                    let line = sides(
                        vec![Span::styled("cache resets in", style(Role::Muted))],
                        value.clone(),
                        text,
                    );
                    *countdown = Some((out.len(), line.width().saturating_sub(value.width())));
                    out.push(Row {
                        line,
                        spot: Some(Spot::Usage),
                        tint: None,
                        edge: false,
                    });
                }
            }
            // With a budget the cost row always shows spend against it; a
            // cost still null counts as zero until it settles
            // (`docs/loop.md`, "Spending budget"). A known billed cost
            // draws whenever known, `$0.00` included.
            let cost = format::spend_against_budget(spend.cost, budget).unwrap_or_else(|| {
                match spend.cost {
                    Some(cost) => format::money(cost),
                    None => "unknown".to_owned(),
                }
            });
            out.push(figure_row("cost", cost, Some(Spot::Usage), text));
            // The subscription sum draws on every frame once usage is known,
            // `$0.00` included.
            out.push(figure_row(
                "cost on subscription",
                format::money(spend.subscription_cost),
                Some(Spot::Usage),
                text,
            ));
        }
        None => {
            for label in [
                "tokens in / out",
                "cache hits",
                "cache resets in",
                "cost",
                "cost on subscription",
            ]
            .into_iter()
            .filter(|label| cached || *label != "cache resets in")
            {
                out.push(reserved_row(label, Some(Spot::Usage), text));
            }
        }
    }
    let speed = match followed.as_ref() {
        Some(session) => panel.delegate_speed_for(session),
        None => panel.speed(),
    };
    match speed {
        Some(speed) => {
            out.push(figure_row(
                "speed, last reply",
                format!("{speed} tokens/s"),
                None,
                text,
            ));
        }
        // Before the first timed reply the speed is unknown.
        None => out.push(reserved_row("speed, last reply", None, text)),
    }
    // Zero turns are known, not unknown: the row draws `0` before the
    // first turn completes.
    let turns = match followed.as_ref() {
        Some(session) => panel.delegate_turns_for(session),
        None => panel.turns(),
    };
    out.push(figure_row("turns", turns.to_string(), None, text));
    let down: Vec<String> = match followed.as_ref() {
        Some(session) => panel
            .delegate_down_for(session)
            .map(|set| {
                set.iter()
                    .map(|server| format!("\u{2717} {server} down"))
                    .collect()
            })
            .unwrap_or_default(),
        None => panel
            .down()
            .iter()
            .map(|server| format!("\u{2717} {server} down"))
            .collect(),
    };
    if !down.is_empty() {
        // One `✗ <server> down` per down server, joined by a space and
        // cut from the left when too long for the card.
        let value = crate::text::cut_left(&down.join(" "), text.saturating_sub("tools".len() + 1));
        out.push(Row {
            line: sides(
                vec![Span::styled("tools", style(Role::Muted))],
                Span::styled(value, style(Role::Error)),
                text,
            ),
            spot: Some(Spot::Tools),
            tint: None,
            edge: false,
        });
    }
    // With the rail hidden and sessions waiting, the card ends with the
    // line that shows it (`docs/tui.md`, "The panel").
    if let Some(waiting) = app.rail_waiting().filter(|waiting| *waiting > 0) {
        out.push(Row {
            line: Line::from(vec![
                Span::styled("!", style(Role::Attention).add_modifier(Modifier::BOLD)),
                Span::styled(
                    format!(" {waiting} waiting · hidden · show"),
                    style(Role::Attention),
                ),
            ]),
            spot: Some(Spot::Waiting),
            tint: None,
            edge: false,
        });
    }
    // A finished delegate view without a stored status shows its calls
    // and elapsed time with the outcome; model and context read unknown
    // (`docs/tui.md`, "Swapped views").
    if let Some(view) = item.as_ref()
        && !view.running
        && followed
            .as_ref()
            .is_some_and(|session| panel.delegate_status_for(session).is_none())
    {
        let calls = view
            .calls
            .map(|calls| crate::format::count(calls, "call", "calls"))
            .unwrap_or_else(|| "—".to_owned());
        let elapsed = view
            .completed_ts
            .map(|completed| crate::format::duration(completed.saturating_sub(view.started_ts)))
            .unwrap_or_else(|| "—".to_owned());
        out.push(Row {
            line: Line::from(vec![Span::styled(
                format!("  {calls} · {elapsed}"),
                style(Role::Muted),
            )]),
            spot: None,
            tint: None,
            edge: false,
        });
    }
    // A finished delegate's card reads as past.
    if finished.is_some() {
        out = dim_rows(out);
    }
    out
}

/// Every row dimmed: a finished delegate's card reads as past
/// (`docs/tui.md`, "Swapped views").
fn dim_rows(mut out: Vec<Row>) -> Vec<Row> {
    for row in &mut out {
        for span in &mut row.line.spans {
            span.style = span.style.add_modifier(Modifier::DIM);
        }
    }
    out
}

/// The Session card's branch slot from `branch`: "git" dim and the
/// branch in secondary. It stays blank and has no target until a branch
/// is known; outside a repository the line stays blank
/// (`docs/tui.md`, "Git").
fn branch_row_for(branch: Option<String>) -> Row {
    let Some(branch) = branch else {
        return Row {
            line: Line::from(""),
            spot: None,
            tint: None,
            edge: false,
        };
    };
    Row {
        line: Line::from(vec![
            Span::styled("git", style(Role::Muted)),
            Span::raw("  "),
            Span::styled(branch, style(Role::Secondary)),
        ]),
        spot: Some(Spot::Branch),
        tint: None,
        edge: false,
    }
}

/// The delegate's Session card branch slot: its status's git, never the
/// attached branch query's answer.
fn delegate_branch_row(app: &App, session: &contract::SessionId) -> Row {
    branch_row_for(
        app.panel_state()
            .delegate_status_for(session)
            .and_then(|status| status.git.as_ref())
            .map(|git| git.branch.as_deref().unwrap_or("detached").to_owned()),
    )
}

/// A figure row: its plain label dim, the figure right-aligned in the
/// text colour, opening `spot` when clicked (`docs/tui.md`, "The
/// panel"). No target when `spot` is none.
fn figure_row(label: &str, value: String, spot: Option<Spot>, text: usize) -> Row {
    Row {
        line: sides(
            vec![Span::styled(label.to_owned(), style(Role::Muted))],
            Span::styled(value, style(Role::Text)),
            text,
        ),
        spot,
        tint: None,
        edge: false,
    }
}

/// A reserved figure row: its plain label dim, a dim dash right-aligned
/// where the figure goes, holding the row's place until its data
/// arrives (`docs/tui.md`, "The panel"). Same target as the figure row.
fn reserved_row(label: &str, spot: Option<Spot>, text: usize) -> Row {
    Row {
        line: sides(
            vec![Span::styled(label.to_owned(), style(Role::Muted))],
            Span::styled("—", style(Role::Muted)),
            text,
        ),
        spot,
        tint: None,
        edge: false,
    }
}

/// How many of the bar's `cells` fill toward the compaction point:
/// `tokens` against the trigger, or the window with none. A zero goal
/// never divides: empty, not a panic. At or past the goal every cell
/// fills.
pub(super) fn bar_fill(tokens: u64, window: u64, trigger: Option<u64>, cells: usize) -> usize {
    let goal = trigger.unwrap_or(window);
    if goal == 0 {
        return 0;
    }
    if tokens >= goal {
        return cells;
    }
    usize::try_from(tokens.saturating_mul(u64::try_from(cells).unwrap_or(u64::MAX)) / goal)
        .unwrap_or(cells)
        .min(cells)
}

/// The context bar's cells: `cells` `▆`, filled toward the compaction
/// point in `info` over the rest in `rule`, then the compaction marker
/// when one exists (`docs/tui.md`, "The panel").
pub(super) fn bar_spans(
    tokens: u64,
    window: u64,
    trigger: Option<u64>,
    cells: usize,
) -> Vec<Span<'static>> {
    let fill = bar_fill(tokens, window, trigger, cells);
    let mut spans = Vec::with_capacity(cells.saturating_add(1));
    for _ in 0..fill {
        spans.push(Span::styled("\u{2586}", style(Role::Info)));
    }
    for _ in fill..cells {
        spans.push(Span::styled("\u{2586}", style(Role::Rule)));
    }
    if trigger.is_some() {
        spans.push(Span::styled("\u{2502}", style(Role::Attention)));
    }
    spans
}

/// A row from `left` spans with `right` right-aligned at `text`
/// columns: at least one space of pad between them, the left cut with
/// `…` when the two cannot fit (`docs/tui.md`, "The panel").
fn sides(left: Vec<Span<'static>>, right: Span<'static>, text: usize) -> Line<'static> {
    sides_spans(left, vec![right], text)
}

/// A row from `left` spans with several `right` spans right-aligned at
/// `text` columns: at least one space of pad between them, the left cut
/// with `…` when the two cannot fit (`docs/tui.md`, "The panel").
fn sides_spans(left: Vec<Span<'static>>, right: Vec<Span<'static>>, text: usize) -> Line<'static> {
    let right_w: usize = right.iter().map(|span| format::width(&span.content)).sum();
    let room = text.saturating_sub(right_w + 1);
    // `fit_spans` keeps a cell for the `…`, so only rows too long for
    // the room go through it; a row that fits keeps every cell.
    let left_w: usize = left.iter().map(|span| format::width(&span.content)).sum();
    let mut out = if left_w <= room {
        left
    } else {
        fit_spans(left, room.max(1))
    };
    let used: usize = out.iter().map(|span| format::width(&span.content)).sum();
    let pad = text.saturating_sub(used + right_w).max(1);
    out.push(Span::raw(" ".repeat(pad)));
    out.extend(right);
    Line::from(out)
}

/// The Session card's branch slot: "git" dim and the branch in
/// secondary. It stays blank and has no target until a branch is known;
/// outside a repository the line stays blank (`docs/tui.md`, "Git").
fn branch_row(app: &App) -> Row {
    branch_row_for(branch_text(app))
}

/// The branch the Session card and the narrow status line show: the
/// last query's answer, else the status's git.
pub(super) fn branch_text(app: &App) -> Option<String> {
    let panel = app.panel_state();
    match panel.branch() {
        Some(Branch::Named(name)) => Some(name.clone()),
        Some(Branch::Detached) => Some("detached".to_owned()),
        Some(Branch::Absent) => None,
        None => {
            let git = panel.status().and_then(|status| status.git.as_ref())?;
            Some(git.branch.as_deref().unwrap_or("detached").to_owned())
        }
    }
}

/// Time left on the prompt cache, in milliseconds: whole minutes, in
/// seconds under the last minute (`docs/tui.md`, "The panel"). Unlike
/// `duration`, minutes never carry their seconds.
pub(super) fn cache_countdown(remaining_ms: u64) -> String {
    let (unit, suffix) = countdown_unit(remaining_ms);
    format!("{}{suffix}", remaining_ms / unit)
}

/// Text and wakes use the same seconds-to-minutes crossover.
fn countdown_unit(remaining_ms: u64) -> (u64, &'static str) {
    if remaining_ms < 60_000 {
        (1_000, "s")
    } else {
        (60_000, "m")
    }
}

/// The shared panel and narrow-line countdown, styled in attention
/// after expiry. Constructing it never requests a wake.
pub(super) fn countdown_span(expiry: u64, now: u64, normal: Style) -> Span<'static> {
    if now >= expiry {
        Span::styled("expired", style(Role::Attention))
    } else {
        Span::styled(cache_countdown(expiry.saturating_sub(now)), normal)
    }
}

/// A painted countdown requests its next text boundary, never a wake
/// while rows are only being measured or constructed.
pub(super) fn ask_countdown(app: &App) {
    // The open delegate's countdown, when its view is open: the painted
    // row counts its expiry down, so the wake follows it too
    // (`docs/tui.md`, "Swapped views").
    let expiry = match app.delegate_session() {
        Some(session) => app
            .panel_state()
            .delegate_status_for(&session)
            .and_then(|status| status.cache_expires),
        None => app
            .panel_state()
            .status()
            .and_then(|status| status.cache_expires),
    };
    if let Some(expiry) = expiry
        && let Some(due) = countdown_due_wall(expiry, app.motion().wall_ms().unwrap_or(0))
    {
        app.motion().ask_wall(due);
    }
}

/// The next wall time the countdown text changes after `now`: the
/// minute rollover while minutes show, every second under the last
/// minute with the 60-second crossover first, the expiry itself last;
/// none once expired (`docs/tui.md`, "The panel"; WAKE-RULED). The
/// one-millisecond step lands past the boundary the floor keeps, so
/// the woken frame always reads a new text.
fn countdown_due_wall(expiry_ms: u64, now_ms: u64) -> Option<u64> {
    let remaining = expiry_ms.checked_sub(now_ms)?;
    if remaining == 0 {
        return None;
    }
    let (unit, _) = countdown_unit(remaining);
    Some(
        now_ms
            .saturating_add(remaining - remaining / unit * unit)
            .saturating_add(1),
    )
}

/// A widget card's rows : a dim title row, then each
/// of the widget's lines.
fn widget_rows(app: &App, at: usize) -> Vec<Row> {
    let Some(widget) = app.panel_state().widgets().get(at) else {
        return Vec::new();
    };
    let mut out = vec![Row {
        line: Line::styled(
            format!("{} · {}", widget.extension, widget.widget),
            style(Role::Muted),
        ),
        spot: None,
        tint: None,
        edge: false,
    }];
    out.extend(widget.lines.iter().map(|line| Row {
        line: Line::raw(line.clone()),
        spot: None,
        tint: None,
        edge: false,
    }));
    out
}

/// The Changed files card's rows at `text` columns: the five paths with
/// the most lines changed, ties by path ascending, with the counts at the
/// row's right edge, then one last row: dim "… N more" on the left when
/// files exceed five, with the totals over every path right-aligned, or
/// the totals alone with five files or fewer. Per-file counts come from
/// `tool_call_completed`'s `changes` (`docs/tui.md`, "The panel").
fn changed_files_rows(app: &App, text: usize) -> Vec<Row> {
    let changes = app.panel_state().changes();
    if changes.is_empty() {
        return Vec::new();
    }
    let paths = changed_files_view::ranked(changes);
    let mut out = Vec::new();
    for (rank, (path, added, removed)) in paths.iter().take(5).enumerate() {
        let counts = format!("+{added} \u{2212}{removed}");
        let room = text.saturating_sub(format::width(&counts).saturating_add(1));
        let shown = crate::text::cut_path(path, room);
        let pad = " ".repeat(text.saturating_sub(format::width(&shown) + format::width(&counts)));
        out.push(Row {
            line: Line::from(vec![
                Span::raw(format!("{shown}{pad}")),
                Span::styled(format!("+{added}"), style(Role::Added)),
                Span::raw(" ".to_owned()),
                Span::styled(format!("\u{2212}{removed}"), style(Role::Removed)),
            ]),
            spot: Some(Spot::File(rank)),
            tint: None,
            edge: false,
        });
    }
    let (files, added, removed) = changes.iter().fold(
        (0u64, 0u64, 0u64),
        |(files, added, removed), (_, (a, r))| {
            (
                files.saturating_add(1),
                added.saturating_add(*a),
                removed.saturating_add(*r),
            )
        },
    );
    let mut spans = Vec::new();
    // The last row the mock shows: dim "… N more" on the left when
    // files exceed five, with the totals right-aligned, or the totals
    // alone. The count is the title's figure.
    if files > 5 {
        spans.push(Span::styled(
            format!("\u{2026} {} more", files.saturating_sub(5)),
            style(Role::Muted),
        ));
    }
    let left_w: usize = spans.iter().map(|span| format::width(&span.content)).sum();
    let counts = format!("+{added} \u{2212}{removed}");
    let pad = " ".repeat(text.saturating_sub(left_w + format::width(&counts)).max(1));
    spans.push(Span::raw(pad));
    spans.push(Span::styled(format!("+{added}"), style(Role::Added)));
    spans.push(Span::raw(" ".to_owned()));
    spans.push(Span::styled(
        format!("\u{2212}{removed}"),
        style(Role::Removed),
    ));
    out.push(Row {
        line: Line::from(spans),
        spot: Some(Spot::ChangedFiles),
        tint: None,
        edge: false,
    });
    out
}

/// The Jobs card's open list rows: one row per running job. The title
/// row carries the count, so a closed card draws the title alone.
fn jobs_rows(app: &App) -> Vec<Row> {
    let running = app.panel_state().running_jobs();
    if running.is_empty() {
        return Vec::new();
    }
    if !app.panel_state().jobs_open() {
        return Vec::new();
    }
    running
        .into_iter()
        .map(|(id, description)| {
            let spot = app.serial_of_job(id).map(Spot::Job);
            Row {
                line: Line::raw(format!("  {description}")),
                spot,
                tint: None,
                edge: false,
            }
        })
        .collect()
}

/// The card text's width: the rect less the slab offset and one margin
/// column each side, two narrower where a box takes the sides
/// (`docs/tui.md`, "Look").
fn card_text_width(width: u16) -> usize {
    if surface::box_fit(width) {
        text_width(width).saturating_sub(2)
    } else {
        text_width(width)
    }
}

/// The card text's width: the panel less its slab offset and the two
/// columns of padding on the left and one on the right (`docs/tui.md`,
/// "The panel").
fn text_width(width: u16) -> usize {
    crate::swapped::body_width(usize::from(width))
}

#[cfg(test)]
#[path = "panel_tests.rs"]
mod tests;

//! Drawing the session rail: its cards grouped under project headers,
//! each card's four rows, drawn into the rail rect (`docs/tui.md`, "The
//! rail", "State glyphs"). The rect's last column is the draggable edge
//! the chrome draws; a card spans the columns before it, its stripe in
//! the first and its text from the third, with one margin column each
//! side.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::App;
use crate::app::rail::Spot;
use crate::format;
use crate::home::{Left, Row, Section, State, title};
use crate::mouse::{Target, TargetId};
use crate::text::to_u16;
use crate::theme::{Role, style};

/// The rail's width from which a card draws its context bar.
const BAR_FROM: u16 = 30;

/// A card's rows: its two edges and four text rows.
pub(crate) const CARD_ROWS: usize = 6;

/// A project's cards under its header.
pub(crate) struct Group<'a> {
    /// The project's name, disambiguated from other group basenames.
    pub(crate) name: String,
    /// Whether identical full paths require dim styling.
    pub(crate) dim_name: bool,
    /// The summed spend of its live cards, in US dollars.
    pub(crate) spend: f64,
    /// Its cards, in feed order.
    pub(crate) cards: Vec<&'a Row>,
    /// The count of the project's exited sessions.
    pub(crate) exited: usize,
    // debt: count-only is not a simplification while the ticket acceptance
    // (open home on the project's first exited row) needs the key; remove
    // only if the Done stop stops focusing a row.
    /// The key of the project's first exited row, newest first.
    pub(crate) first_exited: Option<u64>,
}

/// The cards grouped by project: the launch project's group first, then
/// each other project in the order of `sections`. The exited
/// count and first-exited key of each project come from `sections`,
/// matched by project.
pub(crate) fn groups<'a>(
    cards: &[&'a Row],
    launch_project: Option<&str>,
    sections: &[Section<'_>],
) -> Vec<Group<'a>> {
    let mut projects: Vec<&str> = Vec::new();
    for card in cards {
        if !projects.contains(&card.project.as_str()) {
            projects.push(card.project.as_str());
        }
    }
    // Home's order, which holds when a project's first card leaves.
    projects.sort_by_key(|project| {
        sections
            .iter()
            .position(|section| section.project == *project)
            .unwrap_or(sections.len())
    });
    if let Some(at) = projects
        .iter()
        .position(|project| Some(*project) == launch_project)
    {
        let launch = projects.remove(at);
        projects.insert(0, launch);
    }
    let labels: Vec<&str> = projects
        .iter()
        .map(|project| {
            sections
                .iter()
                .find(|section| section.project == *project)
                .map(|section| section.path)
                .unwrap_or_else(|| {
                    crate::home::project_path(
                        cards
                            .iter()
                            .copied()
                            .filter(|card| card.project == **project),
                    )
                })
        })
        .collect();
    let labels = crate::home::project_labels(&labels);
    projects
        .into_iter()
        .zip(labels)
        .map(|(project, label)| {
            let cards: Vec<&Row> = cards
                .iter()
                .copied()
                .filter(|card| card.project == project)
                .collect();
            let name = label.text;
            // A crashed card is not live, so its spend is left out.
            let spend = cards
                .iter()
                .filter(|card| card.left.is_none())
                .fold(0.0, |sum, card| sum + card.spend);
            // A crashed card is not exited either: the count and the
            // first-exited key come from the exited rows alone, with the
            // count drawn from the hub's total when one is held.
            let (exited, first_exited) = sections
                .iter()
                .find(|section| section.project == project)
                .map(|section| {
                    (
                        section.total.unwrap_or(section.exited.len()),
                        section.exited.first().map(|row| row.key),
                    )
                })
                .unwrap_or((0, None));
            Group {
                name,
                dim_name: label.dim,
                spend,
                cards,
                exited,
                first_exited,
            }
        })
        .collect()
}

/// How long since `since_ms`, at `now_ms`, in one unit: seconds under a
/// minute, minutes under an hour, hours under a day, else days. A
/// `since` after now reads `0s`.
pub(crate) fn elapsed(since_ms: u64, now_ms: u64) -> String {
    let seconds = now_ms.saturating_sub(since_ms) / 1000;
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h", seconds / 3_600)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

/// A card's state word (`docs/tui.md`, "State glyphs"): an exited
/// session keeps its card on screen, reading EXITED whatever its last
/// state, even while its last status still says closing. A row whose
/// latest status accepted `close` is CLOSING while it stays live, and a
/// crashed card is CRASHED whatever its last state.
pub(crate) fn word(row: &Row) -> &'static str {
    if row.left == Some(Left::Exited) {
        return "EXITED";
    }
    if row.status.as_ref().is_some_and(|status| status.closing) {
        return "CLOSING";
    }
    match (&row.left, &row.state) {
        (Some(Left::Crashed), _) => "CRASHED",
        (_, State::Working | State::Jobs) => "WORKING",
        (_, State::Retrying) => "RETRYING",
        (_, State::Waiting) => "NEEDS INPUT",
        (_, State::Idle) => "READY",
        (_, State::Unreadable) => "CANNOT ATTACH",
    }
}

/// A card's state colour (`docs/tui.md`, "State glyphs"): the exited
/// card on screen is dim, whatever its last state, like a closing row,
/// and a crashed card is the error colour whatever its last state.
pub(crate) fn tone(row: &Row) -> Role {
    if row.left == Some(Left::Exited) {
        return Role::Muted;
    }
    if row.status.as_ref().is_some_and(|status| status.closing) {
        return Role::Muted;
    }
    match (&row.left, &row.state) {
        (Some(Left::Crashed), _) => Role::Error,
        (_, State::Working | State::Jobs) => Role::Accent,
        (_, State::Retrying) => Role::Warning,
        (_, State::Waiting) => Role::Attention,
        (_, State::Idle | State::Unreadable) => Role::Muted,
    }
}

/// One drawn row of the rail: its line from the card's first column, its
/// background, the targets starting on it, and whether it starts a card.
pub(crate) struct RailRow {
    /// The row's spans from the card's first column.
    pub(crate) line: Line<'static>,
    /// The card's tint behind a text row; none for a header or an edge.
    pub(crate) tint: Option<Role>,
    /// The targets whose top row this is: column offset from the card's
    /// first column, width, height in rows, and what a click does.
    pub(crate) spots: Vec<(u16, u16, u16, Spot)>,
    /// The key of the card this row starts: the wheel's stops.
    pub(crate) start: Option<u64>,
    /// Whether the row is a card edge: stripes, half-block edges and
    /// borders never copy (`docs/tui.md`, "Selection and copy").
    pub(crate) edge: bool,
}

/// Every group's rows, top to bottom; `width` is the rail rect's.
pub(crate) fn rows(app: &App, width: u16) -> Vec<RailRow> {
    let Some((cards, launch_project)) = app.rail_cards() else {
        return Vec::new();
    };
    let card_w = width.saturating_sub(1);
    let text = usize::from(card_w).saturating_sub(3);
    let mut out = Vec::new();
    let sections = app.rail_sections();
    for group in groups(&cards, launch_project, &sections) {
        // The header's left keeps the "+" that starts a session in
        // the project: the name is cut to the room left of the
        // right-aligned spend with its "N ✓" less the chip
        // (`docs/tui.md`, "The rail"). The count stays whole with
        // the spend, so the name cuts first at narrow widths.
        let spend = format::money(group.spend);
        let done = format!("{} ✓", group.exited);
        let right = format!("{spend} · {done}");
        let room = text.saturating_sub(format::width(&right) + 1);
        let name = crate::text::cut_prose(&group.name, room.saturating_sub(2));
        // The chip follows the two margin columns, the name and a
        // space.
        let plus = 2u16
            .saturating_add(u16::try_from(format::width(&name)).unwrap_or(u16::MAX))
            .saturating_add(1);
        let mut header = vec![Span::raw("  ")];
        header.extend(sides(
            vec![
                Span::styled(
                    name,
                    if group.dim_name {
                        Style::new().add_modifier(Modifier::DIM)
                    } else {
                        style(Role::Accent).add_modifier(Modifier::BOLD)
                    },
                ),
                Span::raw(" +"),
            ],
            vec![Span::styled(right, style(Role::Muted))],
            text,
        ));
        // The count ends the right side, so it ends the drawn line:
        // when the right side overflows the text, `sides` starts it at
        // the margin instead of right-aligned. Read the count's start
        // from that same placement and clip it to the visible columns.
        let done_w = format::width(&done);
        let line_w: usize = header.iter().map(Span::width).sum();
        let done_start = line_w.saturating_sub(done_w);
        let card_end = usize::from(card_w);
        let shown_end = line_w.min(card_end);
        let col = done_start.max(2).min(card_end);
        let vis = shown_end.saturating_sub(col);
        let mut spots: Vec<(u16, u16, u16, Spot)> = group
            .cards
            .first()
            .map(|card| (plus, 1, 1, Spot::Start(card.key)))
            .into_iter()
            .collect();
        if vis > 0
            && let Some(card) = group.cards.first()
        {
            let done_col = u16::try_from(col).unwrap_or(u16::MAX);
            let done_vis = u16::try_from(vis).unwrap_or(u16::MAX);
            spots.push((done_col, done_vis, 1, Spot::Done(card.key)));
        }
        out.push(RailRow {
            line: Line::from(header),
            tint: None,
            spots,
            start: None,
            edge: false,
        });
        for row in &group.cards {
            card(app, row, width, &mut out);
        }
    }
    out
}

/// A card's six rows: its top edge, its four text rows on its tint with
/// the stripe in its state's colour, and its bottom edge. Without
/// colour the card is a thin box: its text room is two columns narrower,
/// each body row sits between │ sides, and the edges are ┌─┐ and └─┘
/// (`docs/tui.md`, "Look").
fn card(app: &App, row: &Row, width: u16, out: &mut Vec<RailRow>) {
    let card_w = usize::from(width.saturating_sub(1));
    let room = card_w.saturating_sub(3);
    let text = if crate::surface::box_fit(width) {
        room.saturating_sub(2)
    } else {
        room
    };
    // A card sits on its state's tint. A crash lives in `left` while
    // `state` can stay working, so the crash wins; jobs read as
    // working and an unreadable row keeps the working tint. The
    // exited card on screen keeps its ready tint instead of the
    // attached card's lift, so it reads as a kept card, not the live
    // session.
    let tint = if row.left == Some(Left::Exited) {
        Role::CardReady
    } else if app.session() == Some(&row.id) {
        Role::SurfaceRaised
    } else if row.left == Some(Left::Crashed) {
        Role::CardCrashed
    } else {
        match row.state {
            State::Retrying => Role::CardRetrying,
            State::Waiting => Role::CardNeedsInput,
            State::Idle => Role::CardReady,
            State::Working | State::Jobs | State::Unreadable => Role::Surface,
        }
    };
    // The stripe is main's surface cell (on or off with the stripes), and a
    // waiting card pulses its colour for its first ten seconds, then holds
    // still, so a screen with nothing working draws no frames
    // (`docs/tui.md`, "The rail").
    let mut stripe = crate::surface::stripe_cell(tone(row), tint, false);
    stripe.style = stripe.style.patch(stripe_style(app, row));
    let texts = [
        first_row(app, row, text),
        vec![Span::raw(crate::text::cut_prose(&title(row), text))],
        third_row(row, text),
        usage(row, text, width >= BAR_FROM),
    ];
    out.push(RailRow {
        line: crate::surface::edge_row(card_w, tint, true),
        tint: None,
        spots: Vec::new(),
        start: Some(row.key),
        edge: true,
    });
    let mut spots = Vec::new();
    // The ✕ target follows the card's, so a click on it dismisses. It
    // moves with the narrowed body: one column past the text room.
    if has_x(row) {
        let last = u16::try_from(text.saturating_add(1)).unwrap_or(u16::MAX);
        spots.push((last, 1, 1, Spot::Dismiss(row.key)));
    }
    // Without colour the stripe's column is the box's left side: each
    // body row opens with │, keeps its gap column, and pads to the
    // interior the right side closes (`docs/tui.md`, "Look").
    let box_body = crate::surface::box_fit(width);
    for spans in texts {
        let mut line = if box_body {
            vec![
                Span::styled("│", Style::new().add_modifier(Modifier::DIM)),
                Span::raw(" "),
            ]
        } else {
            vec![stripe.clone(), Span::raw(" ")]
        };
        line.extend(spans);
        if box_body {
            // Pad the content, sides excluded, to the interior the
            // right side closes.
            let room = card_w.saturating_sub(1);
            let used: usize = line.iter().map(Span::width).sum();
            line.push(Span::raw(" ".repeat(room.saturating_sub(used))));
            line.push(Span::styled("│", Style::new().add_modifier(Modifier::DIM)));
        }
        out.push(RailRow {
            line: Line::from(line),
            tint: Some(tint),
            spots: std::mem::take(&mut spots),
            start: None,
            edge: false,
        });
    }
    out.push(RailRow {
        line: crate::surface::edge_row(card_w, tint, false),
        tint: None,
        spots: Vec::new(),
        start: None,
        edge: true,
    });
}

/// A card's stripe and glyph style: the pulse bright or dim while it
/// runs, else its state's colour (`docs/tui.md`, "The rail").
fn stripe_style(app: &App, row: &Row) -> ratatui::style::Style {
    match pulse(app, row) {
        Some(true) => style(Role::Attention),
        Some(false) => style(Role::Attention).add_modifier(Modifier::DIM),
        None => style(tone(row)),
    }
}

/// Whether the card pulses, and bright: waiting live with a status, ten
/// seconds from its start.
fn pulse(app: &App, row: &Row) -> Option<bool> {
    if row.left.is_none() && row.state == State::Waiting {
        row.status
            .as_ref()
            .and_then(|status| app.motion().pulse(status.since))
    } else {
        None
    }
}

/// Whether a card draws a ✕: a crashed card, or a CANNOT ATTACH one.
/// The exited card on screen draws none: Delete on it does nothing
/// (`docs/tui.md`, "The rail").
pub(crate) fn has_x(row: &Row) -> bool {
    row.left != Some(Left::Exited)
        && (row.left == Some(Left::Crashed) || row.state == State::Unreadable)
}

/// Whether a card hides through its ✕ instead of dismissing: its status
/// cannot be read and it has not crashed. The exited card on screen
/// neither hides nor dismisses (`docs/tui.md`, "The rail").
pub(crate) fn cannot_attach(row: &Row) -> bool {
    row.state == State::Unreadable
        && row.left != Some(Left::Crashed)
        && row.left != Some(Left::Exited)
}

/// A card's first row: its number dim, the glyph and word in its state's
/// colour, and at the right how long it has been in that state, dim; a
/// crashed or CANNOT ATTACH card's ✕ takes the time's place.
fn first_row(app: &App, row: &Row, text: usize) -> Vec<Span<'static>> {
    let number = app
        .rail_state()
        .number(&row.id)
        .map(|number| number.to_string())
        .unwrap_or_default();
    let right = if has_x(row) {
        "✕".to_owned()
    } else {
        row.status
            .as_ref()
            .map(|status| elapsed(status.since, app.rail_state().wall()))
            .unwrap_or_default()
    };
    sides(
        vec![
            Span::styled(number, style(Role::Muted)),
            Span::styled(
                format!(" {} {}", app.motion().glyph(row), word(row)),
                stripe_style(app, row),
            ),
        ],
        vec![Span::styled(right, style(Role::Muted))],
        text,
    )
}

/// A card's third row: what it waits on, in the attention colour, while
/// it waits; otherwise a dim ⎇ and its git branch, `detached` without
/// one, and nothing outside git.
fn third_row(row: &Row, text: usize) -> Vec<Span<'static>> {
    if let Some(waiting) = &row.waiting {
        return vec![Span::styled(
            crate::text::cut_prose(waiting, text),
            style(Role::Attention),
        )];
    }
    let branch = row
        .status
        .as_ref()
        .and_then(|status| status.git.as_ref())
        .map(|git| git.branch.as_deref().unwrap_or("detached"))
        .unwrap_or_default();
    if branch.is_empty() {
        return vec![Span::raw(String::new())];
    }
    vec![
        Span::styled("⎇ ", style(Role::Muted)),
        Span::raw(format::cut(
            branch,
            text.saturating_sub(format::width("⎇ ")),
        )),
    ]
}

/// A card's fourth row: its spend, and with a context window its
/// percentage at the right, with the bar between them when `bar` and
/// there is room. The bar's filled cells turn the warning colour from 60%
/// and the error colour from 85%.
fn usage(row: &Row, text: usize, bar: bool) -> Vec<Span<'static>> {
    let spend = format::money(row.spend);
    let context = row
        .status
        .as_ref()
        .and_then(|status| status.context.as_ref())
        .filter(|context| context.window > 0);
    let Some(context) = context else {
        return vec![Span::raw(format::cut(&spend, text))];
    };
    let pct = context.tokens.saturating_mul(100) / context.window;
    let shown = format!("{pct}%");
    let cells = text.saturating_sub(format::width(&spend) + format::width(&shown) + 2);
    if !bar || cells == 0 {
        return sides(vec![Span::raw(spend)], vec![Span::raw(shown)], text);
    }
    let wide = u64::try_from(cells).unwrap_or(u64::MAX);
    let filled = context
        .tokens
        .saturating_mul(wide)
        .saturating_div(context.window)
        .min(wide);
    let filled = usize::try_from(filled).unwrap_or(cells);
    let fill = if pct >= 85 {
        Role::Error
    } else if pct >= 60 {
        Role::Warning
    } else {
        Role::Accent
    };
    vec![
        Span::raw(format!("{spend} ")),
        Span::styled("▆".repeat(filled), style(fill)),
        Span::styled("░".repeat(cells.saturating_sub(filled)), style(Role::Rule)),
        Span::raw(format!(" {shown}")),
    ]
}

/// `left` and `right` on one row of `text` columns: `right` whole at the
/// right, `left` cut to the columns left less one.
fn sides(left: Vec<Span<'static>>, right: Vec<Span<'static>>, text: usize) -> Vec<Span<'static>> {
    let right_w: usize = right.iter().map(Span::width).sum();
    let mut out = crate::text::cut_prose_spans(&left, text.saturating_sub(right_w + 1));
    let left_w: usize = out.iter().map(Span::width).sum();
    out.push(Span::raw(" ".repeat(text.saturating_sub(left_w + right_w))));
    out.extend(right);
    out
}

/// Draws the rail's rows into `area` past its scroll, each row's tint
/// across the card's columns, with each target cut at the rail's foot.
/// A card's target is its text rows met with the drawn rows, so a card
/// cut at the top keeps a target over the rows left. Styles set the
/// foreground only, so the tint stays. With `pointer` on a card, the
/// rail's last row shows its full name, workspace and model, dim.
pub(crate) fn draw(
    app: &App,
    area: Rect,
    buf: &mut Buffer,
    pointer: Option<(u16, u16)>,
    targets: &mut Vec<Target>,
) {
    let card_w = area.width.saturating_sub(1);
    let rows = rows(app, area.width);
    // Without colour the rows already carry the box: no tint is laid,
    // so every cell keeps the terminal's default colours.
    // A screen that grew never shows a gap: a scroll past the end clamps
    // when drawn.
    let height = usize::from(area.height);
    let skip = app
        .rail_state()
        .scroll()
        .min(rows.len().saturating_sub(height));
    let end = skip.saturating_add(height);
    // Each card's text rows met with the drawn rows: the top row left
    // and the rows left, by card key.
    let mut visible: Vec<(usize, u16, u16, u64)> = Vec::new();
    for (at, row) in rows.iter().enumerate() {
        let Some(key) = row.start else {
            continue;
        };
        let first = at.saturating_add(1);
        let past = at.saturating_add(CARD_ROWS).saturating_sub(1);
        let top = first.max(skip);
        let bottom = past.min(end);
        if top < bottom {
            let y = area
                .y
                .saturating_add(u16::try_from(top.saturating_sub(skip)).unwrap_or(u16::MAX));
            let high = u16::try_from(bottom.saturating_sub(top)).unwrap_or(u16::MAX);
            visible.push((top, y, high, key));
            // The tick runs only while a drawn card moves: a spin while
            // its glyph row shows, a pulse for every card in view.
            if let Some((cards, _)) = app.rail_cards()
                && let Some(card) = cards.iter().find(|card| card.key == key)
            {
                if (skip..end).contains(&first) {
                    app.motion().ask_spin(card);
                }
                app.motion().ask_pulse(card);
            }
        }
    }
    let mut hovered = None;
    for ((at, row), y) in rows
        .iter()
        .enumerate()
        .skip(skip)
        .zip(area.y..area.bottom())
    {
        if let Some(tint) = row.tint
            && !crate::surface::box_fit(area.width)
        {
            buf.set_style(
                Rect::new(area.x, y, card_w, 1),
                Style::new().bg(tint.color()),
            );
        }
        buf.set_line(area.x, y, &row.line, card_w);
        if let Some((_, card_y, card_h, key)) =
            visible.iter().find(|(top, _, _, _)| *top == at).copied()
        {
            debug_assert_eq!(card_y, y);
            let rect = Rect::new(area.x, card_y, card_w, card_h);
            targets.push(Target {
                id: TargetId::Rail(Spot::Card(key)),
                rect,
            });
            if pointer.is_some_and(|(x, y)| rect.contains((x, y).into())) {
                hovered = Some(key);
            }
        }
        for (col, wide, high, spot) in &row.spots {
            let rect = Rect::new(
                area.x.saturating_add(*col),
                y,
                *wide,
                (*high).min(area.bottom().saturating_sub(y)),
            );
            targets.push(Target {
                id: TargetId::Rail(*spot),
                rect,
            });
        }
    }
    // The selection reads the drawn rows: edge rows never note, body
    // rows without their stripe or box side and its gap column, headers
    // as drawn (`docs/tui.md`, "Selection and copy"). Spots stay
    // clickable: a drag from one still selects.
    let boxed = crate::surface::box_fit(area.width);
    let mut noted = Vec::new();
    for ((_, row), y) in rows
        .iter()
        .enumerate()
        .skip(skip)
        .zip(area.y..area.bottom())
    {
        if row.edge {
            continue;
        }
        let mut spans = row.line.spans.as_slice();
        let mut x = area.x;
        if row.tint.is_some() {
            // The stripe's column, or the box's left side, with the gap
            // column after it.
            for _ in 0..2 {
                let Some(first) = spans.first() else {
                    break;
                };
                x = x.saturating_add(to_u16(crate::format::width(&first.content)));
                let Some(rest) = spans.get(1..) else {
                    break;
                };
                spans = rest;
            }
        }
        let mut text: String = spans.iter().map(|span| span.content.as_ref()).collect();
        if boxed && text.ends_with('│') {
            text.pop();
        }
        let cut = crate::format::cut(
            &text,
            usize::from(card_w).saturating_sub(usize::from(x.saturating_sub(area.x))),
        );
        noted.push(crate::app::SpanRow {
            y,
            x,
            end: area.x.saturating_add(card_w),
            text: cut,
            join: crate::rows::Join::Break,
        });
    }
    app.note_surface(crate::app::NotedSurface {
        surface: crate::app::SurfaceId::Rail,
        rows: noted,
    });
    super::marks::paint_selection(app, buf, crate::app::SurfaceId::Rail, area);
    // The focused stop reads lifted (`docs/tui.md`, "The rail"): a
    // focused card reads as one lifted card, with colour its text rows
    // taking the hover tint, leaving its blank edges untinted; without
    // colour its drawn rows go bold and its box loses its dim, the text
    // between the sides keeping whatever dim its role paints. A focused
    // "+" or "×" lifts its own cell, bold without colour. Only a
    // drawn stop lifts: a focus whose rail shed, or whose card scrolled
    // out of view, draws no rows, so `sync_rail`'s clear is never the
    // only guard.
    if let Some(focus) = app.rail_state().focused() {
        match focus {
            Spot::Card(key) => {
                if let Some(at) = rows.iter().position(|row| row.start == Some(key)) {
                    if crate::surface::box_fit(area.width) {
                        for i in at..at.saturating_add(CARD_ROWS) {
                            let Some(y) = (skip..end).contains(&i).then(|| {
                                area.y
                                    .saturating_add(u16::try_from(i - skip).unwrap_or(u16::MAX))
                            }) else {
                                continue;
                            };
                            let edge =
                                i == at || i == at.saturating_add(CARD_ROWS).saturating_sub(1);
                            let right = area.x.saturating_add(card_w).saturating_sub(1);
                            for x in area.x..area.x.saturating_add(card_w) {
                                let cell = &mut buf[(x, y)];
                                cell.modifier.insert(Modifier::BOLD);
                                if edge || x == area.x || x == right {
                                    cell.modifier.remove(Modifier::DIM);
                                }
                            }
                        }
                    } else if let Some((_, card_y, card_h, _)) =
                        visible.iter().find(|(_, _, _, card)| *card == key)
                    {
                        crate::view::lift_hover(buf, Rect::new(area.x, *card_y, card_w, *card_h));
                    }
                }
            }
            Spot::Start(_) | Spot::Dismiss(_) | Spot::Done(_) => {
                for target in targets
                    .iter()
                    .filter(|target| target.id == TargetId::Rail(focus))
                {
                    if crate::surface::box_fit(area.width) {
                        for y in target.rect.top()..target.rect.bottom() {
                            for x in target.rect.left()..target.rect.right() {
                                buf[(x, y)].modifier.insert(Modifier::BOLD);
                            }
                        }
                    } else {
                        crate::view::lift_hover(buf, target.rect);
                    }
                }
            }
        }
    }
    if let Some(row) = hovered.and_then(|key| {
        app.rail_cards()
            .and_then(|(cards, _)| cards.into_iter().find(|card| card.key == key))
    }) {
        foot(row, area, buf);
    }
}

/// The hover line on the rail's last row: the card's full name, its
/// workspace and its model when its status names one, dim, over
/// whatever is there.
fn foot(row: &Row, area: Rect, buf: &mut Buffer) {
    let text = usize::from(area.width.saturating_sub(1)).saturating_sub(3);
    let mut parts = vec![title(row), row.workspace.clone()];
    parts.extend(row.status.as_ref().map(|status| status.model.clone()));
    let line = format::cut(&parts.join(" · "), text);
    let pad = " ".repeat(text.saturating_sub(format::width(&line)));
    buf.set_stringn(
        area.x.saturating_add(2),
        area.bottom().saturating_sub(1),
        format!("{line}{pad}"),
        text,
        style(Role::Muted),
    );
}

#[cfg(test)]
#[path = "rail_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "rail_motion_tests.rs"]
mod motion_tests;

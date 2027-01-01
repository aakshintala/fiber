//! Tests for `/mcp`: one row per server with its state and count, the
//! rows sorted, Enter per row kind, the last note, and the wait's answer
//! matching (`docs/tui.md`, "Swapped views"; `docs/mcp.md`, "Servers,
//! their state and the per-server commands").

use std::path::Path;

use super::{Act, Mcp, fit_name};
use crate::configure_fake::Fake;
use crate::format::width;
use crate::keys::Key;
use crate::rows::Join;
use crate::settings_view::Ctx;
use crate::swapped::{Ink, Spot, rows_height};
use crate::theme::Role;
use contract::events::{McpServerLayer, McpServerRow, McpServerState};

const ID: &str = "c_1";

/// The columns and rows the view is drawn at in these tests.
const WIDTH: usize = 80;
const HEIGHT: usize = 22;

fn row(
    name: &str,
    layer: McpServerLayer,
    state: McpServerState,
    reason: &str,
    tools: Option<u64>,
    approved: bool,
    auth_url: Option<&str>,
) -> McpServerRow {
    McpServerRow {
        name: name.to_owned(),
        layer,
        state,
        reason: reason.to_owned(),
        tools,
        approved,
        auth_url: auth_url.map(str::to_owned),
    }
}

fn ready(name: &str) -> McpServerRow {
    row(
        name,
        McpServerLayer::Global,
        McpServerState::Ready,
        "",
        Some(3),
        true,
        None,
    )
}

fn failed(name: &str) -> McpServerRow {
    row(
        name,
        McpServerLayer::Project,
        McpServerState::Failed,
        &format!("The MCP server '{name}' failed to start: refused."),
        Some(2),
        true,
        None,
    )
}

fn needs_login(name: &str) -> McpServerRow {
    row(
        name,
        McpServerLayer::Global,
        McpServerState::NeedsLogin,
        &format!("The MCP server '{name}' failed to start: HTTP 401."),
        Some(0),
        true,
        None,
    )
}

fn not_started(name: &str) -> McpServerRow {
    row(
        name,
        McpServerLayer::Repository,
        McpServerState::NotStarted,
        "",
        None,
        true,
        None,
    )
}

fn starting(name: &str) -> McpServerRow {
    row(
        name,
        McpServerLayer::Project,
        McpServerState::Starting,
        "",
        None,
        true,
        None,
    )
}

/// A context over `fake`: the view reads no seam, so any fake fills the
/// shape.
fn context(fake: &Fake) -> Ctx<'_> {
    Ctx {
        seam: fake,
        workspace: Path::new("/w"),
        canonical_workspace: None,
        home: None,
        widgets: Vec::new(),
        height: HEIGHT,
        width: WIDTH,
        usage: None,
    }
}

/// The view over `rows` answered to its opening command, with its fake.
fn opened(rows: &[McpServerRow]) -> (Fake, Mcp) {
    let fake = Fake::new(Vec::new());
    let context = context(&fake);
    let mut mcp = Mcp::open(ID.to_owned());
    mcp.answered(ID, rows, &context);
    (fake, mcp)
}

/// Every row's text joined.
fn texts(mcp: &Mcp) -> Vec<String> {
    mcp.frame(WIDTH, HEIGHT)
        .rows
        .into_iter()
        .map(|cells| {
            cells
                .into_iter()
                .map(|(text, _, _)| text)
                .collect::<Vec<_>>()
                .join("")
        })
        .collect()
}

/// Every row's ink.
fn inks(mcp: &Mcp) -> Vec<Ink> {
    mcp.frame(WIDTH, HEIGHT)
        .rows
        .into_iter()
        .map(|cells| cells[0].2)
        .collect()
}

#[test]
fn a_name_exactly_the_column_wide_is_not_cut() {
    // The boundary a mutant flipping the comparison would cut with `…`.
    let name = "r".repeat(super::NAME);
    assert_eq!(fit_name(&name), name);
}

#[test]
fn rows_show_name_layer_state_and_count() {
    let (_fake, mcp) = opened(&[ready("linear"), failed("down"), needs_login("remote")]);
    assert_eq!(
        texts(&mcp)[..4],
        [
            format!(
                "  {} · project · failed · The MCP server 'down' failed to",
                fit_name("down")
            ),
            "start: refused.".to_owned(),
            format!("  {} · global · ready · 3 tools", fit_name("linear")),
            format!("  {} · global · needs-login", fit_name("remote")),
        ]
    );
}

#[test]
fn rows_sort_by_name_with_the_note_last() {
    let (_fake, mcp) = opened(&[ready("zeta"), ready("alpha"), not_started("mid")]);
    let texts = texts(&mcp);
    assert_eq!(texts.len(), 4);
    assert!(texts[0].contains("alpha"));
    assert!(texts[1].contains("mid"));
    assert!(texts[2].contains("zeta"));
    assert_eq!(texts[3], "  Per-tool on/off switches stay in `/tools`.");
}

#[test]
fn states_keep_their_colours_and_the_note_is_dim() {
    let (_fake, mcp) = opened(&[
        not_started("new"),
        ready("up"),
        failed("down"),
        needs_login("remote"),
    ]);
    // Sorted: down (two lines), new, remote, up, then the note.
    assert_eq!(
        inks(&mcp),
        [
            Ink::Role(Role::Error),
            Ink::Role(Role::Error),
            Ink::Muted,
            Ink::Role(Role::Attention),
            Ink::Plain,
            Ink::Muted,
        ]
    );
}

#[test]
fn not_started_has_no_count_and_one_tool_sings_singular() {
    let (_fake, mcp) = opened(&[
        not_started("new"),
        row(
            "solo",
            McpServerLayer::Global,
            McpServerState::Ready,
            "",
            Some(1),
            true,
            None,
        ),
    ]);
    let texts = texts(&mcp);
    assert!(texts[0].contains("not started") && !texts[0].contains("tool"));
    assert!(texts[1].contains("ready · 1 tool"));
}

#[test]
fn footer_names_every_mcp_key_and_clips_the_esc_target_to_drawn_text() {
    let (_fake, mcp) = opened(&[failed("down")]);
    let frame = mcp.frame(WIDTH, HEIGHT);
    let footer = "Enter/Space reconnect or log in · ↑↓/PageUp/PageDown move · Esc close";
    assert_eq!(frame.footer, footer);

    for (width, x, drawn_esc_width) in [
        (59, 0, 9),
        (60, 0, 9),
        (61, 0, 9),
        (68, 0, 9),
        (69, 60, 9),
        (70, 60, 9),
    ] {
        let area = ratatui::layout::Rect::new(0, 0, width, 24);
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        let mut targets = Vec::new();
        crate::swapped::render(&frame, area, &mut buffer, &mut targets);
        let esc = targets
            .iter()
            .find(|target| target.id == crate::mouse::TargetId::View(Spot::Esc));
        assert_eq!(
            esc.map(|target| target.rect),
            Some(ratatui::layout::Rect::new(x, 23, drawn_esc_width, 1,)),
            "the Esc target covers only the drawn text at width {width}"
        );
        let drawn: String = (x..x + drawn_esc_width)
            .map(|column| buffer[(column, 23)].symbol())
            .collect();
        assert_eq!(drawn, "Esc close", "drawn Esc label at width {width}");
    }
}

#[test]
fn page_down_moves_by_the_shown_height_not_one_row() {
    // `shown` is the frame's rows in the 22-row context; a mutant
    // returning one row would move a single row per page.
    let servers: Vec<McpServerRow> = (0..25).map(|n| failed(&format!("s{n:02}"))).collect();
    let (fake, mut mcp) = opened(&servers);
    let context = context(&fake);
    assert!(matches!(mcp.key(&Key::PageDown, &context), Act::Stay));
    let Act::McpReconnect(name) = mcp.key(&Key::Enter, &context) else {
        panic!("a page down and Enter reconnects");
    };
    assert_ne!(name, "s01", "a page moves more than one row");
}

#[test]
fn enter_reconnects_a_failed_server() {
    let (fake, mut mcp) = opened(&[ready("up"), failed("down")]);
    // Sorted first: down.
    let context = context(&fake);
    assert!(
        matches!(mcp.key(&Key::Enter, &context), Act::McpReconnect(name) if name == "down"),
        "enter reconnects the failed server"
    );
}

#[test]
fn enter_logs_in_a_server_that_needs_it() {
    let (fake, mut mcp) = opened(&[needs_login("remote")]);
    let context = context(&fake);
    assert!(
        matches!(mcp.key(&Key::Enter, &context), Act::McpLogin(name) if name == "remote"),
        "enter logs in the server that needs it"
    );
}

#[test]
fn starting_is_dim_and_enter_does_nothing() {
    let (fake, mut mcp) = opened(&[starting("pending")]);
    let context = context(&fake);
    assert_eq!(
        texts(&mcp)[..1],
        [format!("  {} · project · starting", fit_name("pending"))]
    );
    assert_eq!(inks(&mcp)[0], Ink::Muted);
    assert!(matches!(mcp.key(&Key::Enter, &context), Act::Stay));
    assert!(mcp.frame(WIDTH, HEIGHT).below.is_empty());
}

#[test]
fn enter_is_silent_on_ready_not_started_and_the_note() {
    let (fake, mut mcp) = opened(&[not_started("new"), ready("up")]);
    let context = context(&fake);
    assert!(matches!(mcp.key(&Key::Enter, &context), Act::Stay));
    assert!(mcp.frame(WIDTH, HEIGHT).below.is_empty());
    assert!(matches!(mcp.key(&Key::Down, &context), Act::Stay));
    assert!(matches!(mcp.key(&Key::Enter, &context), Act::Stay));
    assert!(mcp.frame(WIDTH, HEIGHT).below.is_empty());
    assert!(matches!(mcp.key(&Key::Down, &context), Act::Stay));
    assert!(matches!(mcp.key(&Key::Enter, &context), Act::Stay));
    assert!(mcp.frame(WIDTH, HEIGHT).below.is_empty());
}

#[test]
fn enter_on_unapproved_gives_the_approve_advice_and_sends_nothing() {
    let (fake, mut mcp) = opened(&[row(
        "repo",
        McpServerLayer::Repository,
        McpServerState::Failed,
        "The MCP server 'repo' is not approved.",
        Some(0),
        false,
        None,
    )]);
    let context = context(&fake);
    assert!(matches!(mcp.key(&Key::Enter, &context), Act::Stay));
    assert_eq!(
        mcp.frame(WIDTH, HEIGHT).below,
        [
            "`repo` is declared by the repository but not approved; run `fiber approve` in the repository."
        ]
    );
}

#[test]
fn unapproved_rows_show_as_such() {
    let (_fake, mcp) = opened(&[row(
        "repo",
        McpServerLayer::Repository,
        McpServerState::NotStarted,
        "",
        None,
        false,
        None,
    )]);
    // The skipped server never started, but its row names the reason:
    // not its not-started state.
    assert_eq!(
        texts(&mcp)[..1],
        [format!(
            "  {} · repository · not approved",
            fit_name("repo")
        )]
    );
    assert_eq!(inks(&mcp)[0], Ink::Role(Role::Attention));
}

#[test]
fn the_wait_shows_with_the_url_cut_to_fit() {
    let url = format!("https://login.example/{}", "a".repeat(200));
    let (fake, mut mcp) = opened(&[row(
        "remote",
        McpServerLayer::Global,
        McpServerState::NeedsLogin,
        "The MCP server 'remote' failed to start: HTTP 401.",
        Some(0),
        true,
        Some(&url),
    )]);
    mcp.sent("remote", "c_9".to_owned(), true);
    let rows = texts(&mcp);
    let row = &rows[0];
    assert!(
        row.starts_with(&format!(
            "  {} · global · needs-login · waiting for login · https://lo",
            fit_name("remote")
        )),
        "the wait shows with the login URL: {row}"
    );
    assert_eq!(row.chars().count(), 76);
    assert_eq!(inks(&mcp)[0], Ink::Role(Role::Attention));
    assert_whole_url_under_row(&mcp, &url);
    let _ = &fake;
}

/// The URL the wait's row cuts is wrapped beneath it, whole, between the
/// row and the note; its lines join with nothing, so a copy gives the URL
/// unbroken.
fn assert_whole_url_under_row(mcp: &Mcp, url: &str) {
    let rows = texts(mcp);
    assert_eq!(rows.last(), Some(&format!("  {}", super::NOTE)));
    assert_eq!(rows[1..rows.len() - 1].concat(), url);
    let joins = mcp.frame(WIDTH, HEIGHT).joins;
    assert_eq!(joins[1], Join::Break);
    assert!(
        joins[2..joins.len() - 1]
            .iter()
            .all(|join| *join == Join::Wrap)
    );
}

#[test]
fn a_login_sent_without_a_url_yet_still_shows_the_wait() {
    // The hub answers before the login presents its URL: the row still
    // waits, with no URL to cut. A mutant dropping the sent wait, or
    // requiring the URL beside it, reads plain needs-login.
    let (fake, mut mcp) = opened(&[needs_login("remote")]);
    mcp.sent("remote", "c_9".to_owned(), true);
    let rows = texts(&mcp);
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0],
        format!(
            "  {} · global · needs-login · waiting for login",
            fit_name("remote")
        )
    );
    assert_eq!(inks(&mcp)[0], Ink::Role(Role::Attention));
    let _ = &fake;
}

#[test]
fn another_clients_login_url_shows_as_a_wait_cut_to_fit() {
    // No command sent here: the snapshot carries another client's
    // login URL, and the row waits on it, cut to the 76 body columns of
    // the 80 the answer arrived for.
    let url = format!("https://login.example/{}", "a".repeat(200));
    let (_fake, mcp) = opened(&[row(
        "remote",
        McpServerLayer::Global,
        McpServerState::NeedsLogin,
        "The MCP server 'remote' failed to start: HTTP 401.",
        Some(0),
        true,
        Some(&url),
    )]);
    let rows = texts(&mcp);
    let row = &rows[0];
    assert!(
        row.starts_with(&format!(
            "  {} · global · needs-login · waiting for login · https://lo",
            fit_name("remote")
        )),
        "the wait shows with the login URL: {row}"
    );
    assert_eq!(row.chars().count(), 76);
    assert_eq!(inks(&mcp)[0], Ink::Role(Role::Attention));
    assert_whole_url_under_row(&mcp, &url);
}

#[test]
fn only_the_own_answer_fills_and_only_its_rejection_says() {
    let fake = Fake::new(Vec::new());
    let context = context(&fake);
    let mut mcp = Mcp::open(ID.to_owned());
    mcp.answered("c_old", &[ready("up")], &context);
    // An older answer changes nothing: the view still waits.
    assert!(mcp.frame(WIDTH, HEIGHT).below[0].contains("Reading the servers"));
    mcp.rejected("c_old", "gone");
    assert!(mcp.frame(WIDTH, HEIGHT).below[0].contains("Reading the servers"));
    mcp.rejected(ID, "denied");
    assert_eq!(mcp.frame(WIDTH, HEIGHT).below, ["denied"]);
}

#[test]
fn a_followup_answer_clears_its_wait_and_nothing_else() {
    let (_fake, mut mcp) = opened(&[needs_login("remote"), failed("down")]);
    mcp.sent("remote", "c_9".to_owned(), true);
    mcp.sent("down", "c_10".to_owned(), false);
    assert!(mcp.followup("c_9"));
    assert!(!mcp.followup("c_9"));
    assert!(!mcp.followup("c_other"));
    assert!(mcp.followup("c_10"));
}

#[test]
fn a_fresh_snapshot_keeps_only_the_waits_its_rows_show() {
    // A wait for a server the snapshot still names survives; one for
    // a server it no longer names is over. A mutant flipping the
    // retain's comparison would keep the gone wait and drop the live
    // one.
    let (fake, mut mcp) = opened(&[needs_login("remote"), failed("down")]);
    mcp.sent("remote", "c_9".to_owned(), true);
    mcp.sent("down", "c_10".to_owned(), false);
    let context = context(&fake);
    mcp.expect("c_2".to_owned());
    mcp.answered("c_2", &[needs_login("remote")], &context);
    assert!(mcp.followup("c_9"), "the live wait survives");
    assert!(!mcp.followup("c_10"), "the gone wait is over");
}

#[test]
fn esc_closes_and_moving_clears_what_was_said() {
    let (fake, mut mcp) = opened(&[
        failed("down"),
        row(
            "repo",
            McpServerLayer::Repository,
            McpServerState::Failed,
            "The MCP server 'repo' is not approved.",
            Some(0),
            false,
            None,
        ),
    ]);
    let context = context(&fake);
    // Sorted: down, repo, then the note.
    assert!(matches!(mcp.key(&Key::Down, &context), Act::Stay));
    assert!(matches!(mcp.key(&Key::Enter, &context), Act::Stay));
    assert!(!mcp.frame(WIDTH, HEIGHT).below.is_empty());
    assert!(matches!(mcp.key(&Key::Down, &context), Act::Stay));
    assert!(mcp.frame(WIDTH, HEIGHT).below.is_empty());
    assert!(matches!(mcp.key(&Key::Esc, &context), Act::Close));
}

#[test]
fn clicking_selects_and_acts_on_the_row() {
    let (fake, mut mcp) = opened(&[failed("down"), needs_login("remote")]);
    let context = context(&fake);
    // Line 1 is the wrapped end of `down`'s reason.
    assert!(matches!(
        mcp.click(Spot::Row(1), &context),
        Act::McpReconnect(name) if name == "down"
    ));
    assert!(matches!(
        mcp.click(Spot::Row(2), &context),
        Act::McpLogin(name) if name == "remote"
    ));
}

#[test]
fn space_dispatches_enter_on_actionable_rows_and_stays_inert_elsewhere() {
    let (fake, mut failed_row) = opened(&[failed("down")]);
    let ctx = context(&fake);
    assert!(matches!(
        failed_row.key(&Key::Char(' '), &ctx),
        Act::McpReconnect(name) if name == "down"
    ));

    let (fake, mut login_row) = opened(&[needs_login("remote")]);
    let ctx = context(&fake);
    assert!(matches!(
        login_row.key(&Key::Char(' '), &ctx),
        Act::McpLogin(name) if name == "remote"
    ));

    let (fake, mut ready_row) = opened(&[not_started("new"), ready("up")]);
    let ctx = context(&fake);
    assert!(matches!(ready_row.key(&Key::Char(' '), &ctx), Act::Stay));
    assert!(matches!(ready_row.key(&Key::Down, &ctx), Act::Stay));
    assert!(matches!(ready_row.key(&Key::Char(' '), &ctx), Act::Stay));
    assert!(matches!(ready_row.key(&Key::Down, &ctx), Act::Stay));
    assert!(matches!(ready_row.key(&Key::Char(' '), &ctx), Act::Stay));
}

/// The wheel shifts the visible rows three a step, keeping a visible
/// selection where it was (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_shifts_three_rows_and_keeps_a_visible_selection() {
    let rows: Vec<McpServerRow> = (0..30).map(|n| ready(&format!("s{n:02}"))).collect();
    let (fake, mut mcp) = opened(&rows);
    let context = context(&fake);
    for _ in 0..10 {
        assert!(matches!(mcp.key(&Key::Down, &context), Act::Stay));
    }
    let (top, selected) = (mcp.list.top(), mcp.list.selected());
    assert!(matches!(mcp.wheel(false, &context), Act::Stay));
    assert_eq!(mcp.list.top(), top + 3);
    assert_eq!(mcp.list.selected(), selected, "a visible selection stays");
}

/// A wheel that moves clears what was said, while a wheel clamped at the
/// top preserves it (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_move_clears_and_clamp_preserves_what_was_said() {
    let rows: Vec<McpServerRow> = (0..30).map(|n| ready(&format!("s{n:02}"))).collect();
    let (fake, mut mcp) = opened(&rows);
    let context = context(&fake);
    mcp.said = vec!["noted".to_owned()];
    let (top, selected) = (mcp.list.top(), mcp.list.selected());
    assert!(matches!(mcp.wheel(false, &context), Act::Stay));
    assert_eq!(mcp.list.top(), top + 3, "the wheel moves three rows");
    assert!(mcp.said.is_empty(), "a moving wheel clears the message");
    mcp.said = vec!["noted".to_owned()];
    assert!(matches!(mcp.wheel(true, &context), Act::Stay));
    assert!(matches!(mcp.wheel(true, &context), Act::Stay));
    let (clamped_top, clamped_selected) = (mcp.list.top(), mcp.list.selected());
    mcp.said = vec!["held".to_owned()];
    assert!(matches!(mcp.wheel(true, &context), Act::Stay));
    assert_eq!(
        (mcp.list.top(), mcp.list.selected()),
        (clamped_top, clamped_selected),
        "a clamped wheel moves nothing"
    );
    assert_eq!(mcp.said, ["held"], "a clamped wheel preserves the message");
    let _ = selected;
}

/// A login row for `remote` whose URL is `url`.
fn login_row(url: &str) -> McpServerRow {
    row(
        "remote",
        McpServerLayer::Global,
        McpServerState::NeedsLogin,
        "The MCP server 'remote' failed to start: HTTP 401.",
        Some(0),
        true,
        Some(url),
    )
}

/// Every display line's text at `columns` by `HEIGHT`.
fn lines_at(mcp: &Mcp, columns: usize) -> Vec<String> {
    mcp.frame(columns, HEIGHT)
        .rows
        .into_iter()
        .map(|cells| cells.into_iter().map(|(text, _, _)| text).collect())
        .collect()
}

/// The whole URL on the lines beneath the row: the wrapped copy, joined
/// with nothing, which is what a copy gives. The row's own cut is a
/// prefix of it.
fn url_on_screen(lines: &[String], url: &str) -> String {
    let shown = lines[0].rsplit(" · ").next().unwrap_or_default();
    assert!(url.starts_with(shown), "the row's cut is a prefix: {shown}");
    lines[1..lines.len() - 1].concat()
}

#[test]
fn a_row_filling_the_body_at_100_columns_still_wraps_its_whole_url() {
    // At 100 columns the frame's body is 96 wide. The row's prefix is 66
    // columns, so a 33-column URL leaves 30 for its cut and must wrap; the
    // old wrap judged against the full 100 and drew the row 99 wide,
    // clipping its last columns with nothing beneath.
    let url = format!("https://login.example/{}", "a".repeat(11));
    let fake = Fake::new(Vec::new());
    let ctx = Ctx {
        width: 100,
        ..context(&fake)
    };
    let mut mcp = Mcp::open(ID.to_owned());
    mcp.answered(ID, &[login_row(&url)], &ctx);
    let lines = lines_at(&mcp, 100);
    assert!(
        lines.iter().all(|line| width(line) <= 96),
        "every line fits the 96-column body: {lines:?}"
    );
    assert_eq!(url_on_screen(&lines, &url), url);
}

#[test]
fn narrowing_while_a_login_waits_rewraps_its_url_at_the_new_width() {
    // Answered at 100 columns, drawn at 80: the wrap is recomputed from
    // the width the frame is drawn at, so no line runs past the 76-column
    // body and the whole URL still shows.
    let url = format!("https://login.example/{}", "a".repeat(200));
    let fake = Fake::new(Vec::new());
    let ctx = Ctx {
        width: 100,
        ..context(&fake)
    };
    let mut mcp = Mcp::open(ID.to_owned());
    mcp.answered(ID, &[login_row(&url)], &ctx);
    let lines = lines_at(&mcp, 80);
    assert!(
        lines.iter().all(|line| width(line) <= 76),
        "every line fits the 76-column body: {lines:?}"
    );
    assert_eq!(url_on_screen(&lines, &url), url);
}

#[test]
fn selecting_a_row_below_a_tall_login_url_scrolls_it_into_view() {
    // A URL taller than the window: moving down to the row below must
    // show that row whole, not leave it under the URL's lines.
    let url = format!("https://login.example/{}", "a".repeat(3000));
    let (fake, mut mcp) = opened(&[login_row(&url), ready("zz")]);
    let ctx = context(&fake);
    assert!(matches!(mcp.key(&Key::Down, &ctx), Act::Stay));
    let frame = mcp.frame(WIDTH, HEIGHT);
    let shown = rows_height(&frame, HEIGHT);
    let selected = frame.list.selected();
    let top = frame.list.top();
    assert!(
        top <= selected && selected < top + shown,
        "the selected row shows: top {top}, selected {selected}, shown {shown}"
    );
    assert!(
        frame.rows[selected][0]
            .0
            .starts_with(&format!("  {}", fit_name("zz"))),
        "the selected line is row zz: {:?}",
        frame.rows[selected][0].0
    );
}

#[test]
fn the_wheel_scrolls_through_a_long_login_url_keeping_the_row_selected() {
    // The wheel moves the window a step of display lines through the URL
    // while the login row stays selected, down to the note at the end.
    let url = format!("https://login.example/{}", "a".repeat(3000));
    let (fake, mut mcp) = opened(&[login_row(&url)]);
    let ctx = context(&fake);
    for step in 1..=3 {
        assert!(matches!(mcp.wheel(false, &ctx), Act::Stay));
        assert_eq!(mcp.list.top(), 3 * step, "a wheel step is three lines");
        assert_eq!(mcp.frame(WIDTH, HEIGHT).list.top(), 3 * step);
        assert_eq!(mcp.list.selected(), 0, "the URL's row stays selected");
    }
    for _ in 0..100 {
        mcp.wheel(false, &ctx);
    }
    let frame = mcp.frame(WIDTH, HEIGHT);
    let shown = rows_height(&frame, HEIGHT);
    assert_eq!(
        frame.list.top() + shown,
        frame.rows.len(),
        "the wheel reaches the note after the URL's last line"
    );
}

#[test]
fn a_failed_row_taller_than_the_view_scrolls_line_by_line_and_by_page() {
    let name = "n".repeat(4000);
    let mut down = failed(&name);
    down.reason = format!(
        "The MCP server '{name}' failed to start: Fiber could not reach the server. Check its `url`."
    );
    let (fake, mut mcp) = opened(&[down, ready("zeta")]);
    let context = context(&fake);
    let all = texts(&mcp);
    // The failed row's lines come before `zeta` and the note.
    let row = all.len() - 2;
    let shown = rows_height(&mcp.frame(WIDTH, HEIGHT), HEIGHT);
    assert!(row > shown * 2, "the row is taller than two windows");
    let window = |mcp: &Mcp| {
        let frame = mcp.frame(WIDTH, HEIGHT);
        (frame.list.top(), frame.list.selected())
    };
    let last = row - shown;
    // The text an 80-column screen shows, its lines joined by spaces.
    let screen = |mcp: &Mcp| {
        let area = ratatui::layout::Rect::new(0, 0, 80, 22);
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        crate::swapped::render(
            &mcp.frame(WIDTH, HEIGHT),
            area,
            &mut buffer,
            &mut Vec::new(),
        );
        let text: String = (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .map(|at| buffer[at].symbol())
            .collect();
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let ending = "Check its `url`.";
    assert!(!screen(&mcp).contains(ending));

    for top in 1..=last {
        mcp.key(&Key::Down, &context);
        assert_eq!(window(&mcp), (top, 0));
    }
    assert!(screen(&mcp).contains(ending), "{}", screen(&mcp));
    // At the row's end ↓ moves on, and ↑ comes back to that end.
    mcp.key(&Key::Down, &context);
    assert_eq!(window(&mcp).1, row);
    mcp.key(&Key::Up, &context);
    assert_eq!(window(&mcp), (last, 0));
    for top in (0..last).rev() {
        mcp.key(&Key::Up, &context);
        assert_eq!(window(&mcp), (top, 0));
    }

    let page = shown - 1;
    let mut top = 0;
    while top < last {
        top = (top + page).min(last);
        mcp.key(&Key::PageDown, &context);
        assert_eq!(window(&mcp), (top, 0));
    }
    while top > 0 {
        top = top.saturating_sub(page);
        mcp.key(&Key::PageUp, &context);
        assert_eq!(window(&mcp), (top, 0));
    }
}

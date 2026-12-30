//! Journeys for flows hand testing found broken: the thinking level a
//! forked and then rewound session runs at, and the issue link `/feedback`
//! hands the person (`docs/tui.md`, "Slash commands").

use std::fs;

use fakes::ProviderServer;
use serde_json::{Value, json};

use super::support::Setup;
use super::support::journey::{decode_base64, provider_full, reply};
use super::support::pty::{Grid, Mark, Run};
use super::{dismiss_first_run_offer, journey_bin, quit_journey, run_journey, shows};

const LEFT: &[u8] = b"\x1b[D";
const CTRL_S: &[u8] = b"\x13";
const ENV: [(&str, &str); 1] = [("FIBER_TEST_FAKE_KEY", "sk-journey")];

/// Whether the status row names the model at `level`.
fn runs_at(screen: &Grid, level: &str) -> bool {
    screen
        // settled: every caller is a wait_screen predicate.
        .rows
        .iter()
        .any(|row| row.contains(&format!("fake/m {level}")))
}

/// Sends `prompt` and waits for `answer` and the finished turn.
fn turn(run: &mut Run, prompt: &str, answer: &str) {
    let sent = run.write(format!("{prompt}\r").as_bytes());
    run.wait_screen(sent, answer, |screen| shows(screen, answer));
    run.turn_finished(sent);
}

/// Opens the Rewind view and presses Rewind on its default point, the
/// start of the latest turn, whose prompt is `prompt` (`docs/tui.md`,
/// "Rewind").
fn rewind_latest_turn(run: &mut Run, prompt: &str) -> Mark {
    let point = format!("before: {prompt}");
    let open = run.write(b"/rewind\r");
    // The oldest prompt arrives with the last `history` page, and each page
    // moves the button down.
    run.wait_screen(open, "every rewind point", |screen| {
        shows(screen, "before: first prompt") && shows(screen, &point)
    });
    run.click_where("the Rewind button", |grid| {
        let (y, row) = grid
            // settled: click_where locks the frame used to locate the button.
            .rows
            .iter()
            .enumerate()
            .rfind(|(_, row)| row.trim_start().starts_with("Rewind"))?;
        let x = row.chars().take_while(|c| *c == ' ').count();
        Some((u16::try_from(x).ok()?, u16::try_from(y).ok()?))
    })
}

/// A thinking level chosen for one session, which no config file holds,
/// stays with that session's fork and with a rewind of the fork: on the
/// status row and in the request each sends the model.
#[test]
fn thinking_level_chosen_for_a_session_survives_fork_and_rewind() {
    run_journey(
        "thinking_level_chosen_for_a_session_survives_fork_and_rewind",
        std::panic::AssertUnwindSafe(|| {
            let setup = Setup::new();
            let server = ProviderServer::start([
                reply("First answer."),
                reply("Second answer."),
                reply("Forked answer."),
                reply("Rewound answer."),
            ])
            .unwrap();
            provider_full(
                &setup,
                &json!({"thinking_levels": ["low", "medium", "high"], "thinking_default": "high"}),
                &server,
                &json!({}),
            );
            setup.seed_claude_dir();
            let mut run = Run::spawn_journey(&setup, 120, 32, &journey_bin(), &[], &ENV);
            dismiss_first_run_offer(&mut run);
            turn(&mut run, "first prompt", "First answer.");

            let picker = run.write(b"/thinking\r");
            run.wait_screen(picker, "the level chips", |screen| {
                shows(screen, "[high]") && shows(screen, "Ctrl+S session")
            });
            run.write(LEFT);
            run.write(LEFT);
            let chosen = run.write(CTRL_S);
            run.wait_screen(chosen, "the session at low", |screen| {
                runs_at(screen, "low")
            });
            turn(&mut run, "second prompt", "Second answer.");

            let forked = run.write(b"/fork\r");
            run.wait_screen(forked, "the fork at low", |screen| {
                shows(screen, "⟲") && runs_at(screen, "low")
            });
            turn(&mut run, "forked prompt", "Forked answer.");

            let rewound = rewind_latest_turn(&mut run, "forked prompt");
            run.wait_screen(rewound, "the rewound session at low", |screen| {
                shows(screen, "nothing restored")
                    && !shows(screen, "Forked answer.")
                    && runs_at(screen, "low")
            });
            // The rewind can leave the point's prompt in the box.
            run.write(b"\x15");
            turn(&mut run, "rewound prompt", "Rewound answer.");
            quit_journey(run);
            let efforts: Vec<Value> = server
                .requests()
                .iter()
                .map(|request| {
                    let body: Value = serde_json::from_slice(&request.body).unwrap();
                    body["reasoning"]["effort"].clone()
                })
                .collect();
            assert_eq!(efforts, ["high", "low", "low", "low"]);
            let config = fs::read_to_string(setup.home().join("config.json")).unwrap();
            assert!(!config.contains("\"thinking\""), "nothing saved: {config}");
        }),
    );
}

/// `/feedback` shows where to file the issue, `y` copies that link whole,
/// and the link carries the person's words to Fiber's issue tracker.
#[test]
fn feedback_overlay_copies_an_issue_link_carrying_the_description() {
    run_journey(
        "feedback_overlay_copies_an_issue_link_carrying_the_description",
        std::panic::AssertUnwindSafe(|| {
            let setup = Setup::new();
            let server = ProviderServer::start([]).unwrap();
            provider_full(&setup, &json!({}), &server, &json!({}));
            setup.seed_claude_dir();
            let mut run = Run::spawn_journey(&setup, 200, 60, &journey_bin(), &[], &ENV);
            dismiss_first_run_offer(&mut run);

            let sent = run.write(b"/feedback the screen froze\r");
            run.wait_screen(sent, "the report and its link", |screen| {
                shows(screen, "Wrote")
                    && shows(screen, "Open this link to file the issue:")
                    && shows(
                        screen,
                        "https://github.com/aakshintala/fiber/issues/new?title=",
                    )
            });
            let copy = run.write(b"y");
            let start = run.wait_bytes(copy, b"\x1b]52;c;", "the OSC 52 copy");
            let end = run.wait_bytes(start, b"\x07", "the BEL terminator").byte() - 1;
            let link = decode_base64(&run.output()[start.byte()..end]);
            assert!(
                link.starts_with(
                    "https://github.com/aakshintala/fiber/issues/new?title=\
                     Feedback%3A%20the%20screen%20froze&body="
                ),
                "{link}"
            );
            let (_, body) = link.split_once("&body=").unwrap();
            assert!(body.contains("the%20screen%20froze"), "{link}");

            let closed = run.write(b"\x1b[27u");
            run.wait_screen(closed, "the closed overlay", |screen| {
                !shows(screen, "Open this link")
            });
            quit_journey(run);
        }),
    );
}

/// A prompt typed over the first-run import offer is sent as typed: its
/// digit does not import.
#[test]
fn a_prompt_typed_over_the_import_offer_is_sent_and_imports_nothing() {
    run_journey(
        "a_prompt_typed_over_the_import_offer_is_sent_and_imports_nothing",
        std::panic::AssertUnwindSafe(|| {
            let setup = Setup::new();
            let server = ProviderServer::start([reply("Stepped.")]).unwrap();
            provider_full(&setup, &json!({}), &server, &json!({}));
            setup.seed_claude_dir();
            let mut run = Run::spawn_journey(&setup, 120, 32, &journey_bin(), &[], &ENV);
            run.wait_screen_any("the import offer", |screen| {
                shows(screen, "Import settings")
            });
            let typed = run.write(b"step 1");
            run.wait_screen(typed, "the typed prompt", |screen| shows(screen, "step 1"));
            turn(&mut run, "", "Stepped.");
            assert!(!setup.home().join("import-claude-code.json").exists());
            quit_journey(run);
        }),
    );
}

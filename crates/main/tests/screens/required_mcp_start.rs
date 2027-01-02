//! A required MCP server's missed startup deadline, on a moved clock.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use fakes::{ProviderServer, Response};
use serde_json::{Value, json};
use support::journey::{provider_full, shows, tui_off};
use support::moved_clock::MovedClock;
use support::pty::Run;
use support::{Setup, write_json};

use super::journeys::{HeldMcp, mcp_server_report, session_mcp_tail};

/// A required MCP server that never answers its startup handshake; the TUI
/// should show the streamed startup error instead of only the session ending.
#[test]
fn required_mcp_start_failure() {
    const FAILURE: &str = "The required MCP server `required-stdio` did not answer before its startup deadline of 5000 ms. Raise `startup_timeout_ms` under `mcp.servers.required-stdio` if it needs longer.";
    const ROW_PREFIX: &str = "The required MCP server";

    let setup = Setup::new_with_mcp_fixture();
    let model = ProviderServer::start(Vec::<Response>::new()).unwrap();
    provider_full(&setup, &json!({}), &model, &json!({}));
    let required = HeldMcp::new(&setup, "required");
    let fixture = fakes::mcp_fixture();
    write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "fake/m",
            "model_lists": {"models_dev": false},
            "hub": {"idle_exit_ms": 1000},
            "tui": tui_off(),
            "mcp": {"servers": {
                "required-stdio": {
                    "command": required.command.clone(),
                    "args": [required.directory.clone(), fixture],
                    "required": true,
                    "startup_timeout_ms": 5000,
                },
            }},
        }),
    );

    let clock = MovedClock::new(setup.root.path());
    let mut run = Run::spawn_debug_build(
        &setup,
        120,
        32,
        &[],
        &[("FIBER_TEST_FAKE_KEY", "sk-test"), clock.env()],
    );
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    run.ready();
    let starting = clock.mark("mcp.startup");
    let prompt = run.write(b"Reply ok.\r");
    required.wait_held(setup.deadline, "required-stdio");
    run.wait_screen(prompt, "the new session's view", |screen| {
        !shows(screen, "Enter starts a session")
    });
    // The session waits for the handshake: move the clock past its deadline.
    let parked = clock.wait_parked(starting, setup.deadline);
    clock.advance(&[&parked], Duration::from_secs(5));
    // The hub records the pre-session exit when it receives the final startup
    // failure; the screen wait below confirms that the TUI drew its effect.
    let hub_log = setup.home().join("logs/hub.log");
    support::HubLogWatch::register(&hub_log)
        .unwrap()
        .wait_until(
            setup.deadline,
            "the required MCP startup failure signal",
            |text| {
                text.lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .any(|line| line["code"] == "mcp_required_server_failed")
            },
        )
        .unwrap();
    let required_dir = required.directory.clone();
    let settled = run.wait_screen_reporting(
        prompt,
        "the required MCP startup result",
        |screen| {
            let visible = screen.rows.join(" ");
            visible.contains("mcp_required_server_failed") && visible.contains(ROW_PREFIX)
        },
        || {
            format!(
                "{}\n{}",
                mcp_server_report("required-stdio", &required_dir),
                session_mcp_tail(&setup)
            )
        },
    );
    // settled: the required MCP startup result wait.
    let visible = settled.rows.join(" ");
    assert!(
        visible.contains("mcp_required_server_failed") && visible.contains(ROW_PREFIX),
        "the settled TUI row must show the required-server error code and message prefix; got:\n{visible}"
    );

    // ready: hub.log recorded the required startup failure before this wait.
    let notice = run.click_where("the required MCP startup notice", |screen| {
        // settled: the required MCP startup result wait.
        let row = screen.rows.iter().position(|row| {
            row.contains("mcp_required_server_failed") && row.contains(ROW_PREFIX)
        })?;
        Some((
            2,
            u16::try_from(row).expect("the startup notice row fits in u16"),
        ))
    });
    run.wait_screen(
        notice,
        "the complete required MCP startup notice",
        |screen| {
            let visible = screen.contents.replace('│', " ");
            let visible = visible.split_whitespace().collect::<Vec<_>>().join(" ");
            visible.contains(FAILURE)
        },
    );

    let closed = run.write(b"\x1b[27u");
    run.wait_screen(
        closed,
        "the primary screen after closing the required MCP notice",
        |screen| {
            shows(screen, "›")
                && shows(screen, "mcp_required_server_failed")
                && !shows(screen, "startup_timeout_ms")
        },
    );

    let clear = run.write(b"\x03");
    run.wait_screen(clear, "the cleared startup-failure draft", |screen| {
        shows(screen, "›") && !shows(screen, "Reply ok.")
    });

    let quit = run.write(b"\x03\x03");
    run.wait_screen(quit, "the primary screen after startup failure", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    assert_eq!(run.wait().status.code(), Some(0));
}

/// `/mcp` Enter on a server that needs a login: the waiting row shows the
/// login URL (`docs/tui.md`, "Swapped views").
#[test]
fn pending_mcp_login_shows_its_url() {
    let remote = ProviderServer::start_responding(|req: &fakes::Request| {
        let base = format!("http://{}", req.header("host").unwrap_or_default());
        match (req.method.as_str(), req.path.as_str()) {
            ("GET" | "POST", "/mcp") => Response::status(401, "{}").header(
                "www-authenticate",
                &format!("Bearer resource_metadata=\"{base}/prm\""),
            ),
            ("GET", "/prm") => {
                Response::status(200, json!({"authorization_servers": [base]}).to_string())
            }
            ("GET", "/.well-known/oauth-authorization-server") => Response::status(
                200,
                json!({
                    "issuer": base,
                    "authorization_endpoint": format!("{base}/authorize"),
                    "token_endpoint": format!("{base}/token"),
                    "registration_endpoint": format!("{base}/register"),
                    "code_challenge_methods_supported": ["S256"],
                })
                .to_string(),
            ),
            ("POST", "/register") => Response::status(200, json!({"client_id": "c1"}).to_string()),
            _ => Response::status(404, "{}"),
        }
    })
    .unwrap();
    let setup = Setup::new();
    let model = ProviderServer::start_with_fallback([], support::hello()).unwrap();
    provider_full(&setup, &json!({}), &model, &json!({}));
    write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "fake/m",
            "model_lists": {"models_dev": false},
            "hub": {"idle_exit_ms": 1000},
            "tui": tui_off(),
            "mcp": {"servers": {"remote": {"url": format!("{}/mcp", remote.url())}}},
        }),
    );
    // A browser that does nothing, as on a machine with none.
    let bin = setup.root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink("/usr/bin/true", bin.join("xdg-open")).unwrap();
    std::os::unix::fs::symlink("/usr/bin/true", bin.join("open")).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin.display());

    let mut run = Run::spawn_debug_build(
        &setup,
        170,
        32,
        &[],
        &[("FIBER_TEST_FAKE_KEY", "sk-test"), ("PATH", &path)],
    );
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    run.ready();
    let prompt = run.write(b"Reply ok.\r");
    run.wait_screen(prompt, "the first turn", |screen| {
        shows(screen, "▣ completed")
    });
    let typed = run.write(b"/mcp");
    run.wait_screen(typed, "the typed command", |screen| shows(screen, "/mcp"));
    let opened = run.write(b"\r");
    run.wait_screen(opened, "the server's needs-login row", |screen| {
        shows(screen, "global · needs-login")
    });
    let login = run.write(b"\r");
    run.wait_screen(login, "the pending login's row", |screen| {
        shows(screen, "waiting for login")
    });
    run.wait_screen(login, "the login URL in the waiting row", |screen| {
        shows(screen, "waiting for login · http://")
    });
}

/// `/mcp` Enter on a server that needs a login, at 100 columns: the screen
/// gives the whole login URL, the one the browser was asked to open.
#[test]
fn pending_mcp_login_gives_the_whole_url_at_100_columns() {
    let remote = ProviderServer::start_responding(|req: &fakes::Request| {
        let base = format!("http://{}", req.header("host").unwrap_or_default());
        match (req.method.as_str(), req.path.as_str()) {
            ("GET" | "POST", "/mcp") => Response::status(401, "{}").header(
                "www-authenticate",
                &format!("Bearer resource_metadata=\"{base}/prm\""),
            ),
            ("GET", "/prm") => {
                Response::status(200, json!({"authorization_servers": [base]}).to_string())
            }
            ("GET", "/.well-known/oauth-authorization-server") => Response::status(
                200,
                json!({
                    "issuer": base,
                    "authorization_endpoint": format!("{base}/authorize"),
                    "token_endpoint": format!("{base}/token"),
                    "registration_endpoint": format!("{base}/register"),
                    "code_challenge_methods_supported": ["S256"],
                })
                .to_string(),
            ),
            ("POST", "/register") => Response::status(200, json!({"client_id": "c1"}).to_string()),
            _ => Response::status(404, "{}"),
        }
    })
    .unwrap();
    let setup = Setup::new();
    let model = ProviderServer::start_with_fallback([], support::hello()).unwrap();
    provider_full(&setup, &json!({}), &model, &json!({}));
    write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "fake/m",
            "model_lists": {"models_dev": false},
            "hub": {"idle_exit_ms": 1000},
            "tui": tui_off(),
            "mcp": {"servers": {"remote": {"url": format!("{}/mcp", remote.url())}}},
        }),
    );
    // A browser that does nothing, as on a machine with none.
    let bin = setup.root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // It records the URL it was asked to open.
    let opened_url = setup.root.path().join("opened-url");
    let script = format!(
        "#!/bin/sh\nprintf %s \"$1\" > '{0}.tmp' && /bin/mv '{0}.tmp' '{0}'\n",
        opened_url.display()
    );
    for name in ["xdg-open", "open"] {
        std::fs::write(bin.join(name), &script).unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:/usr/bin:/bin", bin.display());

    let mut run = Run::spawn_debug_build(
        &setup,
        100,
        32,
        &[],
        &[("FIBER_TEST_FAKE_KEY", "sk-test"), ("PATH", &path)],
    );
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    run.ready();
    let prompt = run.write(b"Reply ok.\r");
    run.wait_screen(prompt, "the first turn", |screen| {
        shows(screen, "▣ completed")
    });
    let typed = run.write(b"/mcp");
    run.wait_screen(typed, "the typed command", |screen| shows(screen, "/mcp"));
    let opened = run.write(b"\r");
    run.wait_screen(opened, "the server's needs-login row", |screen| {
        shows(screen, "global · needs-login")
    });
    let login = run.write(b"\r");
    run.wait_screen(login, "the whole login URL", |screen| {
        let Ok(url) = std::fs::read_to_string(&opened_url) else {
            return false;
        };
        let joined: String = screen.rows.iter().map(|row| row.trim()).collect();
        url.len() > 100 && joined.contains(&url)
    });
}

/// `/mcp` at 80 columns gives a failed server's whole sentence, to its
/// closing advice (`docs/tui.md`, "Swapped views").
#[test]
fn failed_mcp_row_gives_the_whole_sentence_at_80_columns() {
    let setup = Setup::new();
    let model = ProviderServer::start_with_fallback([], support::hello()).unwrap();
    provider_full(&setup, &json!({}), &model, &json!({}));
    // Nothing listens on port 1, so the connection is refused.
    write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "fake/m",
            "model_lists": {"models_dev": false},
            "hub": {"idle_exit_ms": 1000},
            "tui": tui_off(),
            "mcp": {"servers": {"gone": {"url": "http://127.0.0.1:1/mcp"}}},
        }),
    );
    let mut run =
        Run::spawn_debug_build(&setup, 80, 24, &[], &[("FIBER_TEST_FAKE_KEY", "sk-test")]);
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    run.ready();
    let prompt = run.write(b"Reply ok.\r");
    run.wait_screen(prompt, "the first turn", |screen| {
        shows(screen, "▣ completed")
    });
    let typed = run.write(b"/mcp");
    run.wait_screen(typed, "the typed command", |screen| shows(screen, "/mcp"));
    let opened = run.write(b"\r");
    run.wait_screen(
        opened,
        "the end of the failed server's sentence",
        |screen| {
            let joined: Vec<&str> = screen
                .rows
                .iter()
                .flat_map(|row| row.split_whitespace())
                .collect();
            joined
                .join(" ")
                .contains("Fiber could not reach the server. Check its `url`.")
        },
    );
}

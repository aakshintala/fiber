# Search and reading record

## Method

This continues the draft already present in `research/user-journeys/README.md`.
The list is fixed to the received ticket, not a newly invented decomposition.
For each line, candidate discovery used the integration-test directory layout,
function-name searches and feature terms in `crates/main/tests`, including
`main_journeys.rs` and both `screens/terminal.rs` and `screens/journeys.rs`.
The table below records the candidate areas and search vocabulary. The linked
maps cite **read bodies**, with a description of their inputs, actions and
assertions. A matching function name alone never earns a coverage cell.

A table row can have several operations and several surfaces. One tested
operation is not a reason to mark the other operations covered. Conversely,
separate real-binary read, shell and fetch tests need not be combined into one
expensive test to earn evidence for those individual tool paths. The web-fetch
path does not prove web search. Tests of formatted looks, helper functions,
parsed configuration or in-process rendering do not prove a user journey.

The report is a conservative evidence map, not an assertion that it enumerates
every test mentioning each feature. `none` and `not covered` are findings about
the mapped proof; they are not a census of absent test functions. In particular,
large suites contain additional focused tests beyond the cited journey. Do not
use the gaps to justify deleting those tests or replacing them wholesale with
end-to-end tests. Odd cases can be proved at any level.

## Candidate discovery by ticket line

Paths in this table are below `crates/main/tests/`. The maps supply full
`file:line` locations for the bodies credited after reading.

| # | Terms / operation distinctions | Candidate areas searched |
|---|---|---|
| 1 | approval, allow, deny, refuse, standing ask, no person | main_journeys, screens, tool_calls, delegation/ask, extension_host |
| 2 | reviewer, yolo, disabled, mode, resume | reviewer_disabled, screens/journeys, delegation/ask, session_turns/rewind |
| 3 | sandbox, confined, deny, unconfined, unavailable | tool_calls/sandbox, screens, main_journeys |
| 4 | repository offer, approved, required, hooks, servers | screens/terminal, extension_host/repository_offer, repository_hooks, repository_servers, tool_calls/approve |
| 5 | login, logout, credential, label, rejected key | main_journeys, providers/login, providers/model_switch, screens/terminal, hub_daemon/hub_login |
| 6 | quit, crash, resume, torn, power | screens/terminal, hub_daemon/hub_remote_terminal, session_turns/resume, delegation/delegates |
| 7 | rewind, fork, clear, compact, instructions | screens/journeys, screens/terminal, commands/clear, session_turns/rewind, main_journeys |
| 8 | delete, archive, prune, cascade, dirty, held | commands/delete, commands/archive, commands/prune, hub_daemon/hub_prune |
| 9 | worktree, cleanup, dirty, branch | delegation/ask_worktree, commands/prune, hub_daemon/hub_start_worktree, screens |
| 10 | update, release install, nightly, old version | main_journeys, commands/update, commands/release_install, hub_daemon/stop_cross_version |
| 11 | pair, revoke, token, hub add | hub_daemon/hub_pairing, hub_remote_terminal |
| 12 | output, state, cost, quota, tokens, model, saved | main_journeys, screens/journeys, screens/terminal, tool_calls/tools, commands/config, hub_daemon/hub_remote_terminal |
| 13 | credential path, key, redacted, token, marker | tool_calls/tools, providers/login, session_turns/retry, hub_daemon/hub_pairing, state_permissions |
| 14 | interrupt, steer, stop, cancelled, process group | screens/journeys, main_journeys/delegate_steering, session_turns/stop, loop_job_cancel |
| 15 | background, pending, monitor, detach, timeout | tool_calls/tools, hub_daemon/keeper, loop_job_cancel |
| 16 | ask, status, exit, prompt, approval | main_journeys, delegation/ask, session_turns/retry, providers/scripted |
| 17 | delegate spawn, finish, result, steering, budget | delegation/delegates, delegation/ask, main_journeys/delegate_steering, screens/delegate_status |
| 18 | extension tool, MCP tool, checks, repository | extension_host/extension_tools, extension_codemode, hooks, screens/terminal, tool_calls/mcp, mcp_remote, mcp_login |
| 19 | write, edit, match, file, linked path | tool_calls/tools, extension_host/skill, screens, main_journeys |
| 20 | budget, spending, delegate cost | tool_calls/tools, delegation/ask, delegation/delegates, screens/delegate_status |
| 21 | retry, connection, provider failure, exhausted | session_turns/retry, screens/journeys, providers/scripted, main_journeys |
| 22 | install, setup, first run, start | main_journeys, commands/install_script, commands/release_install, commands/setup, screens/terminal |
| 23 | prompt, answer, first turn | main_journeys, screens/terminal, hub_daemon/hub_remote_terminal |
| 24 | read, shell, fetch, web search | tool_calls/tools, providers/web_search, reviewer_disabled, screens, main_journeys |
| 25 | resume, sessions, search, archive, prefix | screens/terminal, commands/archive, session_turns/sessions, sessions_search, hub_daemon/hub_remote_terminal |
| 26 | model picker, choose, thinking, switch | screens/journeys, screens/terminal, main_journeys, providers/model_switch |
| 27 | config set/get, settings, remote config | commands/config, screens, hub_daemon/hub_remote_config, hub_remote_terminal |
| 28 | extension install/update/remove, skill, MCP login | delegation/ask, extension_host/skill, extension_update_all, tool_calls/mcp_login, screens |
| 29 | extension test, case, package, author | extension_host/extension_test, extension_case, extension_case_reviewer, main_journeys, screens |
| 30 | AGENTS.md, CLAUDE.md, instruction, preamble | main_journeys, screens, extension_host/opening, session_turns/resume, session_command, delegation/ask; repository-wide instruction-file search also finds loop-level tests |
| 31 | permission reason, blocked, denied, standing rule | screens/terminal, tool_calls/tools, delegation/ask, extension_host/extension_codemode |
| 32 | export, transcript, artifacts, existing target | extension_host/extension_export, session_turns/sessions, commands, screens |
| 33 | hub install, service, restart, systemd, launchd | hub_service, hub_daemon, main_journeys, screens |
| 34 | image paste, attachment, clipboard, image input | screens/journeys, screens/terminal, screens/inline_images, tool_calls/tools, main_journeys |
| 35 | import, Claude, Codex, receipt, standing files | commands/import, main_journeys, extension_host/import_offer, screens |
| 36 | remote terminal, forwarded, --hub, paired | hub_daemon/hub_remote_terminal, hub_pairing, screens/terminal, main_journeys |
| 37 | doctor, feedback, report, diagnostics | commands/doctor, doctor_command, feedback, screens/overlay_scroll, main_journeys |

## Important reading corrections

* `crates/main/tests/main_journeys.rs:1153` is a quota-notice presentation
  journey. It is **not** evidence of retry after a provider failure. Retry
  evidence instead comes from `crates/main/tests/screens/journeys.rs:1854`
  and `crates/main/tests/session_turns/retry.rs:423`, `:444`, `:459`.
* `crates/main/tests/commands/archive.rs:266` uses headless commands, not
  the interactive Fiber terminal. Its name did not establish its surface.
* `crates/main/tests/main_journeys.rs:802` checks replacement marker bytes.
  It does not execute an updated binary or reopen an old session with it.
* `crates/main/tests/screens/journeys.rs:1502` checks the actual image part
  in the outgoing provider request and a resumed conversation, not just a
  pasted-image label. The clipboard program is a fixture.
* `crates/main/tests/extension_host/extension_export.rs:148` calls the
  command through a session driver. It proves transcript generation in a
  real process, not a typed terminal slash command or a paired connection.
* `crates/main/tests/hub_service.rs:329` and `:336` are explicitly ignored
  unless selected. Their shared body really installs/restarts/uninstalls
  the platform service; default-suite inclusion must not be inferred.
* `crates/main/tests/hub_daemon/hub_pairing.rs:284` uses real WebSocket
  frames and a real hub. The unpaired local driver used by transcript
  export is not equivalent evidence for this authentication boundary.

## Validation boundary

No product code, tests or owning policy documents change. No product build,
benchmark or test rerun is needed to measure this source audit. No new test is
introduced for documentation-only behaviour. The before state was one
preliminary README with 37 mixed-surface entries and a sample odd-case list;
the after state separates 37 journey rows, 21 risk rows and 37 applicability
rows, with read evidence and explicit missing paths. Structural checks count
those rows, verify cited paths/line bounds and local links, and check that all
changes stay under this directory. They cannot establish test pass status,
coverage percentages or execution durations.

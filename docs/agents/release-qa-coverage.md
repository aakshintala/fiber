# Release QA coverage

The coverage checklist for hands-on testing: one row for each feature a user
can see. How a pass works is in `docs/agents/release-qa.md`, "Passes and
coverage"; when a release needs one is in `docs/releasing.md`, "Cutting a
release".

- **Build** and **Date** say what a feature was last tried on. `3e5c10f` is `1.0.0-nightly.20261213`. `3f22a8f` was tried on 2026-12-25, `7b64b3b` is `1.2.0-nightly.20261230`, `713bd9676e31` is `1.2.0-nightly.20261231`, `5cfc3f3` is candidate 1.2.0, and `632550cd6afe` is `1.3.0-nightly.20270101`, `17b73de` is candidate 1.3.0, and `1e75ac7d5bff` is candidate 1.3.1. "never" means nobody has tried it by hand in a recorded pass.
- **Result** is `tested`, `partly tested` (the note names the gap) or `untested` for these first rows. Later passes write PASS, FAIL, PARTIAL or SKIPPED. A PARTIAL note names what was tried, and "On <build>" gives the earlier result for the whole row.
- **platform** in the notes means the behaviour differs between macOS and Linux. The first two passes ran on Linux only.
- The Fiber role updates the rows from the testers' reports when a pass ends, and adds a row when a feature ships.

The first 242 rows come from the [13 December checklist](https://github.com/aakshintala/fiber/issues/6122#issuecomment-7681746606): 89 tested, 58 partly tested, 95 untested. That comment also groups the untested features by priority. Later hands-on testing of 1.1 is not in these rows. In rows dated 2026-12-30, a number followed by passed, partly passed, failed or skipped is a pull request checked in that pass (t-3073, Linux); the row takes the worst of them, or PARTIAL when they differ without a failure. A pull request that fixed several things has one result, so a FAIL does not say which part failed. An issue number elsewhere in a row is the bug as found then; it may be fixed since.

### Install, update, version

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| Install script, stable channel | `docs/user/install.md` | 5cfc3f3 | 2026-12-31 | PASS | Installer directory prompt: `y` took the offered default, `foo` was refused, a full path worked. macOS not run. On 713bd9676e31: PARTIAL; round 2 (t-3271): Installed 1.1.1 into a separate directory and home. A missing version exits 1; bad flags exit 2. macOS and nightly not run. On 3e5c10f: partly tested; platform; nightly install tried; stable URL 404s until a release exists (#6113 doc gap); macOS not run. |
| Nightly install via versioned script + `FIBER_CHANNEL=nightly` | `docs/user/install.md` | 3e5c10f | 2026-12-13 | tested | platform |
| `fiber update` / `upgrade`, `--channel` | `docs/user/commands.md` | 1e75ac7d5bff | 2027-01-02 | PARTIAL | 1.3.1 pass (t-3646): on the candidate, updating an extension by name worked; `fiber update` and `fiber extension update` with no name exited 1, 6 of 6 runs (t-3649). Gap: retry both with no name once t-3649 is fixed; `--channel`, Hub restart and macOS are not recorded as tried. On 632550cd6afe: PARTIAL; Updated 1.2.0 to the nightly: exit 0, all 15 extensions moved, and the session log prefix is unchanged. `--channel stable`, Hub restart and macOS not tried. On 713bd9676e31: PARTIAL; 1.1.1 to 1.2.0-nightly.20261231, and the 20261230 nightly to it: both exited 0 and moved all 15 extensions; a repeat changed nothing, and a session log was unchanged in the second. Hub restart, macOS and the stable channel not tried. On 3e5c10f: partly tested; platform; stable path fails with no stable release (#6107); a real nightly-to-newer swap of the binary not seen; macOS swap untested. |
| `fiber version`, `-v`, `fiber help [<command>]`, `-h` | `docs/user/commands.md` | 3e5c10f | 2026-12-13 | tested |  |
| `fiber completion <shell>` and `setup --completions` | `docs/user/commands.md` | 3e5c10f | 2026-12-13 | tested | platform: shell rc paths; Linux only |
| Update also updates installed extensions together | `docs/user/commands.md`, "fiber update" | 632550cd6afe | 2027-01-01 | PASS | Updated 1.2.0 to the nightly: exit 0, all 15 extensions moved, and the session log prefix is unchanged. On 713bd9676e31: PARTIAL; 1.1.1 to 1.2.0-nightly.20261231, and the 20261230 nightly to it: both exited 0 and moved all 15 extensions; a repeat changed nothing, and a session log was unchanged in the second. Hub restart, macOS and the stable channel not tried. |
| `fiber extension update` with no name on a candidate build | `docs/user/extensions.md` | 1e75ac7d5bff | 2027-01-02 | FAIL | 1.3.1 pass (t-3646): the no-name extension update failed. |
| `FIBER_HOME` override | `docs/state.md`, "Override" | 3e5c10f | 2026-12-13 | tested |  |
| File permissions of Fiber home | `docs/state.md`, "File permissions" | 7b64b3b | 2026-12-30 | PASS | #6644 passed (group-writable lock files and folders). On 3f22a8f: FAIL; platform; lock files 0664 and two kinds of folder 0775 under umask 0002 (#6602); the state directory itself is 0700 |
| State upgrade and versioning across a binary update | `docs/state.md`, "Upgrades and versioning" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): step 0 passed. On 5cfc3f3: PASS; Two installs; logs and config intact after the candidate install (step 0). On 713bd9676e31: PASS. |
| Install the candidate (release step 0) | `docs/extensions.md`, "Versions"; `docs/releasing.md`, "Release candidates" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): candidate install and step 0 passed. On 17b73de: PASS; Exit 0 in 8 s. Version 1.3.0 at the right commit, and all 15 extension rows match, `hooks` included. The 30,292-byte log kept its SHA-256. |
| Documentation fixes in 1.3.1 | `docs/user/` | 1e75ac7d5bff | 2027-01-02 | PARTIAL | 1.3.1 pass (t-3646), docs fixes (#7341): with no provider, the model picker opened with no models and no sign-in; `hub.port` set by hand opened no port; `hub pair` needed no `hub.port`. The sentence that an extension update works with or without a name (`docs/extensions.md`) was wrong for no name on a fresh candidate (t-3649). Gap, not tried: `hub install --port` (it registers a login service), `hub add`, the model and thinking chips, shell line counts, the installer with a running hub, and setup's providers step with and without a terminal. |

### First run, setup, import

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| First run: sign-in then model picker | `docs/tui.md`, "First run" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): standing check 10 passed. On 17b73de: PASS; Standing check 10: sign-in opened, and Esc led to Home with the blocker line. `fiber setup` with every answer blank exited 0. The fake `qa-fake` login was saved, then logged out. On 5cfc3f3: PASS. Empty home opens the model picker; a home with extensions opens the login list; `fiber setup` exits 0. Import offer and browser login not tried. On 713bd9676e31: PARTIAL; round 2 (t-3271): Sign-in, reviewer pick, then the model picker with nothing chosen. Esc shows the blocker, and Enter keeps the draft. Import offer and browser login not tried. On 7b64b3b: FAIL; #6645 failed (import offer takes a typed digit). On 3f22a8f: PARTIAL; only the import offer tried: it can take a typed digit (#6604). Before that, on 3e5c10f: tested. |
| Logo on home (plain terminal draws none, #6115) | `docs/tui.md`, "The logo" | 3e5c10f | 2026-12-13 | tested |  |
| Logo as an image on kitty / iTerm2 / Sixel terminals | `docs/tui.md`, "The logo" | 713bd9676e31 | 2026-12-31 | PARTIAL | platform: terminal; With faked terminal replies, Fiber sent the right image format for each, and none for Sixel with `TMUX` set. Nobody saw it drawn. |
| `fiber setup` (providers, model, reviewer, thinking flags) | `docs/user/commands.md`, "fiber setup" | 3e5c10f | 2026-12-13 | tested |  |
| `fiber setup --hub` / `--no-hub` | `docs/user/commands.md` | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; flags not named in the summary |
| `fiber import claude-code\|codex` and `setup --import` | `docs/configuration.md`, "Importing" | 713bd9676e31 | 2026-12-31 | PASS | On 7b64b3b: PARTIAL; #7006 partly passed (nothing to import). On 3e5c10f: tested |
| `/import` in the terminal | `docs/tui.md`, "Slash commands" | 3e5c10f | 2026-12-13 | tested |  |
| `fiber doctor` warning for models missing from models.dev | `docs/user/doctor.md` | 7b64b3b | 2026-12-30 | PASS | #6860 passed (no warning for models missing from models.dev). |
| `fiber doctor` (broken config, logged-out default, stale socket, unreadable files) | `docs/user/doctor.md` | 3e5c10f | 2026-12-13 | tested |  |
| `fiber doctor` exit code table | `docs/user/doctor.md`, "Exit code" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): standing check 10 passed. On 17b73de: PASS; Standing check 10: `fiber doctor` exited 1 and said why. On 5cfc3f3: PASS. `fiber doctor` exits 1 and says no model was chosen. On 713bd9676e31: PASS; On 3e5c10f: partly tested; exit codes of each state not listed as checked. |
| `/doctor` | `docs/tui.md`, "Slash commands" | 3e5c10f | 2026-12-13 | tested |  |

### Sign-in and credentials

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| `fiber login` for anthropic, openai, gemini, opencode-go/zen, openrouter, muse, databricks (key, piped and tty) | `docs/user/login.md` | 3e5c10f | 2026-12-13 | tested |  |
| `fiber login codex` browser flow | `docs/user/login.md`, "codex" | 3e5c10f | 2026-12-13 | partly tested | platform: opens a browser; logged in, browser launch not a person-like run in a container |
| `fiber login codex --device` | `docs/user/login.md` | 3e5c10f | 2026-12-13 | partly tested | ran (#6113 cosmetic), full device-code success not completed |
| Login for bedrock and vertex (#6109 shows they accept a key nothing reads) | `docs/user/login.md` | 713bd9676e31 | 2026-12-31 | PASS |  |
| `--as <label>`, labels, label collisions | `docs/user/login.md`, "Labels" | 3e5c10f | 2026-12-13 | tested |  |
| Next login under a new label after `fiber logout` | `docs/user/commands.md` | 7b64b3b | 2026-12-30 | PASS | #6669 passed (next login under a new label). |
| `fiber logout <provider>`, `--as`, `--all` | `docs/user/commands.md` | 713bd9676e31 | 2026-12-31 | PASS | On 3f22a8f: PARTIAL; `--as` only: the logged-out label stays selected, so the next login is not used (#6601). On 3e5c10f: tested. |
| `/login`, `/logout` in the terminal | `docs/tui.md`, "Logging in", "Logging out" | 5cfc3f3 | 2026-12-31 | PASS | No saved mark on a reviewer with nothing saved; after saving one, only that row says `(saved)`. Browser login not tried. On 713bd9676e31: PARTIAL; round 2 (t-3271): Key, label, confirm and removal work. Browser login not tried. On 3f22a8f: PARTIAL; rejected key in `/login` tried, passes (#6514). On 3e5c10f: tested. |
| Reviewer step in login | `docs/user/login.md`, "After the key is stored" | 3e5c10f | 2026-12-13 | tested |  |
| Per-account host question (databricks) | `docs/model-routing.md`, "A per-account host" | 3e5c10f | 2026-12-13 | partly tested | databricks only; unreachable host #6127 |
| Credential storage backend | `docs/model-routing.md`, "Keys, tokens and OAuth" | 713bd9676e31 | 2026-12-31 | PARTIAL | platform: files on Linux, check macOS Keychain / file mode; Fake key stored as 0600 in 0700 directories; duplicate label refused. macOS not tested |
| `/credential [<label>]` picker and Ctrl+S session-only | `docs/tui.md`, "Slash commands" | 713bd9676e31 | 2026-12-31 | PASS | On 7b64b3b: PARTIAL; #7076 partly passed (prompt or `/clear` right after `/credential`). On 3e5c10f: partly tested; run once; switching a live session between labels with calls not confirmed |
| `--credential` on resume | `docs/user/resuming.md` (stuck-to-session noted #6113) | 3e5c10f | 2026-12-13 | tested |  |
| OAuth token refresh over time | `docs/model-routing.md`, "Keys, tokens and OAuth" | 713bd9676e31 | 2026-12-31 | PARTIAL | Stand-in with 60 s tokens refreshed in the background each turn. No codex refresh seen |
| Missing or failing credential mid-turn | `docs/model-routing.md`, "When a credential is missing or fails" | 713bd9676e31 | 2026-12-31 | PARTIAL | round 2 (t-3271): Missing, empty and unknown labels at start, and 401 and 402 in a live session, are clear. `credential_failed` not forced. before 713bd9676e31, from the 13 December checklist (never tried then): 401 and 402 seen at login and ask only (#6131, #6113). |

### Models, providers, thinking

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| `fiber models [<search>] [--json]` | `docs/user/commands.md` | 3e5c10f | 2026-12-13 | tested |  |
| Model picker (`/model`, Ctrl+L), Tab show-all, Ctrl+S session-only, Ctrl+R refresh | `docs/tui.md`, "Bindings" | 5cfc3f3 | 2026-12-31 | PASS | A slash in the filter finds the model: `codex/gpt-6.1` finds `gpt-6.1-sol`. On 713bd9676e31: PASS; On 7b64b3b: PARTIAL; #7046 partly passed (cut rows, stale text, a model that breaks). On 3e5c10f: tested. |
| `/scoped-models` checklist | `docs/tui.md`, "Slash commands" | 3e5c10f | 2026-12-13 | tested |  |
| Switching providers mid-session (tools, images, resume, after compaction) | `docs/model-routing.md`, "Choosing the model" | 3e5c10f | 2026-12-13 | tested |  |
| `/thinking`, `/effort` and thinking levels per model | `docs/model-routing.md`, "Thinking" | 17b73de | 2027-01-02 | PASS | #7294 passed: adaptive models send `{"type":"disabled"}` and no `output_config`; `claude-haiku-4-5` sends no `thinking` key. On 632550cd6afe: PASS. #7292 passed (levels in the model table); #7294 passed (thinking off). On 3e5c10f: tested. |
| OpenAI and Codex thinking summaries | `docs/model-routing.md`, "Thinking" | 1e75ac7d5bff | 2027-01-02 | PARTIAL | 1.3.1 pass (t-3646): tried live; when the provider sent no summary text, the `+ Thought` line drew below the reply, 2 of 2 (t-3653). Gap: a summary with text from an OpenAI model and from a Codex model is not recorded as seen. |
| the corrected model table (#7292) | `docs/model-routing.md`, "Thinking" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): the model table passed. On 17b73de: PARTIAL; The picker offers the levels in the package's data, and two levels a model does not take were refused by name. The doc has no per-model table to compare with. Used a loopback copy of the package, not the live provider. |
| Thinking continuity across fork and rewind | `docs/model-routing.md` | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; bug #6118 found; fix not re-verified |
| Retry with backoff on a dead network | `docs/errors.md`, "A failed model call" | 3e5c10f | 2026-12-13 | tested |  |
| Rate-limit (429) and overloaded retries | `docs/model-routing.md`, "When a model call fails" | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; only dead-network and 402 paths seen |
| Context overflow with compaction off (#6128) | `docs/errors.md`, "Recognising a context overflow" | 3e5c10f | 2026-12-13 | tested |  |
| Quota / billing error recognition per provider | `docs/errors.md`, "Recognising a quota or billing error" | 17b73de | 2027-01-02 | PASS | 5 of 5 errors inside a started stream gave `quota_exceeded` with no retry: Anthropic 402 and 429, an OpenRouter-shaped 402, Gemini 402 and 429. A plain overload was retried. On 713bd9676e31: PARTIAL. round 2 (t-3271): 6 shapes gave `quota_exceeded` with no retry; bare `RESOURCE_EXHAUSTED` stayed `rate_limited`. In-stream shapes not tried. On 3e5c10f: partly tested; opencode-zen 402 only |
| Images: non-vision model drop, 56 MP refusal | `docs/model-routing.md`, "Image limits" | 3e5c10f | 2026-12-13 | tested |  |
| Image in the prompt on each provider family (anthropic, openai, gemini, codex) | `docs/model-routing.md` | 713bd9676e31 | 2026-12-31 | PARTIAL | codex read a two-colour PNG correctly through the `read` tool. No other accounts; no pasted image |
| Model list discovery and caching (`model_lists.refresh_after`, `models_dev`) | `docs/model-routing.md`, "Model discovery" | 17b73de | 2027-01-02 | PASS | With `models_dev: true` there was one fetch and the catalog's values showed. With `false` there was no fetch and the shipped values stayed. On 713bd9676e31: PARTIAL. round 2 (t-3271): Cached list reused, then refreshed after 2 s. Bad duration refused. `models_dev: false` was set, but its effect was not checked. On 7b64b3b: PARTIAL; #6664 partly passed (live Codex list); #6937 passed (omitted models of a logged-out provider); #6594 passed (no omitted-model notices when logged out). On 3f22a8f: PARTIAL; lists shown (#6425); the live Codex list always fails (#6595); refresh settings not set. Before that, on 3e5c10f: partly tested (#6110, #6133-#6136). |
| Hosted web search | `docs/model-routing.md`, "Hosted web search" (bug #6129: never offered) | 17b73de | 2027-01-02 | PASS | #7324 passed: 18 result URLs, one per line, on `gpt-6.1-sol` and on `gpt-6-luna` (the latter with `fiber ask`). The terminal shows "Searched the web once". Resuming and prompting again worked. On 632550cd6afe: FAIL. Hosted web search on codex failed. On 713bd9676e31: FAIL. |
| Codex context windows | `docs/model-routing.md` | 7b64b3b | 2026-12-30 | PASS | #6597 passed (Codex context windows). |
| Provider families on the wire (anthropic, openai-completions, gemini, opencode, codex, muse, databricks, openrouter) | `docs/model-routing.md` | 713bd9676e31 | 2026-12-31 | PARTIAL | round 2 (t-3271): Completions, messages, Gemini and responses requests checked on the fake; Codex live. Other vendors need accounts. On 3e5c10f: partly tested; exercised |
| Bedrock (Invoke, Converse) calls | `docs/model-routing.md`, "Bedrock Invoke wire facts" and "Bedrock Converse wire facts" (needs AWS credentials) | 713bd9676e31 | 2026-12-31 | PARTIAL | Missing region explained; fake keys reach AWS on both and get a clear 403 |
| Vertex calls | `docs/model-routing.md`, "Google Vertex wire facts" (needs GCP credentials) | 713bd9676e31 | 2026-12-31 | PARTIAL | Missing project explained; no account |
| Request signing (SigV4 etc.) | `docs/model-routing.md`, "Signing a request" | 713bd9676e31 | 2026-12-31 | PARTIAL | Custom `sign()` verified by a local test server, 3 of 3; bundled Bedrock tests 25 of 25. No accepted AWS call |
| Extra request body fields / `providers.<p>.*` config | `docs/model-routing.md`, "Extra request body fields" | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; databricks `request_tags` not set |
| Scripted provider (`scripted/<file>.json`) | `docs/model-routing.md`, "The scripted provider" | 713bd9676e31 | 2026-12-31 | PASS |  |
| `model_unconfigured` notice and remedies | `docs/errors.md`, "`model_unconfigured` remedies" (#6086) | 3e5c10f | 2026-12-13 | tested |  |
| Notice when a model runs on guessed limits (`model_guessed`) | `docs/errors.md`, `docs/model-routing.md` | 5cfc3f3 | 2026-12-31 | PASS | Names the model and only the guessed values, tried with two fake models. On 7b64b3b: SKIPPED; #6950 skipped. |

### Cost, usage, quota, budgets

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| `/usage`, `/cost` | `docs/tui.md`, "Swapped views"; `docs/user/cost-and-quota.md` | 5cfc3f3 | 2026-12-31 | PASS | Delegate spend agrees between /usage and the turn closing line ($0.0098 each, $0.0035 of it for one delegate run). No `0 waiting`; headings read in/out; the dropped column is documented. On 3e5c10f: tested. |
| `/quota` and the quota panel card | `docs/user/cost-and-quota.md` | 17b73de | 2027-01-02 | PASS | #7322 passed: `openrouter · qa-fake` appeared with a 401 reason and went after logout. The codex row stayed (#7286). On 632550cd6afe: PASS. #7286 passed (`/quota` after logout). On 5cfc3f3: FAIL; Never-used providers are gone, but a logged-out provider's label stays and is listed as unreachable. On 713bd9676e31: PASS; On 3e5c10f: partly tested; run once; per-provider quota windows depend on provider support. |
| `quota.notice_at` notice | `docs/tools.md`, "The notice" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Model-callable provider quota tool | `docs/tools.md`, "Provider quota" | 713bd9676e31 | 2026-12-31 | PASS |  |
| `budget.usd` stops the turn, resume with higher budget | `docs/loop.md`, "Spending budget" | 3e5c10f | 2026-12-13 | tested |  |
| Sub-cent costs display (#6138, #6113) | `docs/user/cost-and-quota.md` | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested |
| Reviewer cost | `docs/permissions.md`, "The reviewer" | 3e5c10f | 2026-12-13 | tested |  |
| `/context` breakdown | `docs/tui.md`, "Swapped views" | 3e5c10f | 2026-12-13 | tested |  |

### Terminal: home, rail, panel, layout

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| Home: entry bar, workspace chip, model and thinking chips, worktree switch | `docs/tui.md`, "Home" | 17b73de | 2027-01-02 | PASS | The thinking chip opens the picker by mouse and by keyboard, and the chosen level shows on the chip. On 713bd9676e31: PARTIAL. round 2 (t-3271): Worktree switch, reviewer and model chips work, with no doubled lines. The thinking chip was not opened. On 7b64b3b: FAIL; #6943 failed (doubled lines, thinking chip, changed files). On 3e5c10f: tested |
| Home session list (live, exited, archived rows; project sections) | `docs/tui.md`, "The session list" | 17b73de | 2027-01-02 | PASS | #7327 passed: the exited count went 5 → 4, and "… 2 more" → "… 1 more". Resuming a row behind "… N more" and Esc were fine. After `kill -9` the count rose to 4; resuming took it back to 3. On 632550cd6afe: FAIL. #7282 failed (Home's exited count after resuming from Home). On 5cfc3f3: PASS; A crashed session is not counted as live: `1 crashed · no live sessions`, `0 live`, `exited · 3` with three rows (2 of 2). On 713bd9676e31: FAIL; On 7b64b3b: PARTIAL; #6890 partly passed (wrong rows after deletes and crashes); #6642 passed (Delete keeps the draft); #6540 passed (worktree session names); #6519 passed (archived projects stay). On 3e5c10f: tested. |
| "… N more" and "archived" rows expand from keyboard | `docs/tui.md`, "The session list" | 7b64b3b | 2026-12-30 | PASS | #6539 passed (keyboard opening and wrapping). On 3e5c10f: partly tested; not possible by keyboard (#6117) |
| Rail with 4-12 sessions, ⌥1-⌥9 | `docs/tui.md`, "The rail" | 3e5c10f | 2026-12-13 | tested |  |
| Panel cards (session, changed files, delegates, jobs, quota) and `tui.panel.cards` | `docs/tui.md`, "The panel" | 5cfc3f3 | 2026-12-31 | PASS | A scripted session shows no cache countdown on the panel. On 713bd9676e31: PASS; On 3e5c10f: partly tested; toggled with /panel; `tui.panel.cards` setting and card contents partly seen. |
| Resize of a running turn | `docs/tui.md`, "Layout" | 3e5c10f | 2026-12-13 | tested |  |
| Narrow layout and shedding at 60 columns | `docs/tui.md`, "The narrow layout", "Shedding" | 5cfc3f3 | 2026-12-31 | PASS | Correct at 60×40 and 60×12, also with two live delegates; 34×9 shows the size message. On 713bd9676e31: FAIL; On 7b64b3b: PARTIAL; #6637 partly passed (session view at 60 columns). On 3e5c10f: partly tested; cut-off text found (#6117); other widths not swept. |
| Swapped views (tools, hooks, mcp, status, context, usage, quota, release notes, call view, search results, doctor) | `docs/tui.md`, "Swapped views" | 17b73de | 2027-01-02 | PASS | The call view opens with the whole output and the documented footer. `/status` showed a separate fault. On 713bd9676e31: PARTIAL. round 2 (t-3271): All but the call view opened. Usage and search jumps work. On 3e5c10f: partly tested; each opened once via slash commands, interior actions not all driven |
| A dropped connection to the hub (banner, reconnect) | `docs/tui.md`, "A dropped connection" | 5cfc3f3 | 2026-12-31 | PASS | Reconnect attempts count up to 5, the draft is kept, and the banner clears on recovery. On 713bd9676e31: FAIL; On 7b64b3b: PARTIAL; #6682 partly passed (connection lost mid-fork or mid-clear). |
| A silent remote connection | `docs/tui.md`, "A dropped connection" | 5cfc3f3 | 2026-12-31 | PASS | Banner appears 5–10 s after a prompt; the prompt arrives once after recovery; steering during a stall is kept. On 713bd9676e31: FAIL; On 7b64b3b: SKIPPED; #6666 skipped (silent remote connection). |
| Working line animation and `tui.reduced_motion` | `docs/tui.md`, "Reduced motion" | 5cfc3f3 | 2026-12-31 | PASS | Session card, working line, view, overlay, reply and status line all advance when outside the conversation. On 713bd9676e31: PASS. |
| Screen-reader mode | `docs/tui.md`, "Screen readers" | 5cfc3f3 | 2026-12-31 | SKIPPED | Skipped: docs/tui.md says "Not built yet". On 713bd9676e31: SKIPPED. |
| Themes (`/theme`, `tui.theme`, auto/dark/light) | `docs/tui.md`, "Themes" | 3e5c10f | 2026-12-13 | tested |  |
| Theme `auto` follows the terminal's colours | `docs/tui.md`, "Themes" | 713bd9676e31 | 2026-12-31 | PASS | platform: terminal query |
| Mouse: click targets, hover (`tui.hover`), drag the rail edge | `docs/tui.md`, "Mouse and hover" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Inline images (`tui.inline_images`) on kitty / iTerm2 / Sixel | `docs/tui.md`, "Images" | 713bd9676e31 | 2026-12-31 | PARTIAL | platform: terminal; Simulated kitty reply produced image data, placeholders and caption. No graphics terminal |
| Terminal title | `docs/tui.md`, "Getting the person's attention" | 3e5c10f | 2026-12-13 | tested | platform: title escape; macOS terminals differ |
| Desktop notification and bell (`tui.attention.notification`, `.bell`) | `docs/tui.md`, "Getting the person's attention" | 713bd9676e31 | 2026-12-31 | PARTIAL | platform; Correct OSC 9 text, bell elsewhere, silent when off. No real desktop |
| `/status`, `/pwd`, `/cwd` | `docs/tui.md`, "Slash commands" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): the permission mode shown by `/status` passed. On 3e5c10f: tested. |
| Overlay frame and key-map | `docs/tui.md`, "Overlays" | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; F1 and `/?` opened; per-area tab search not driven |
| `tui.logo_glyph`, `tui.rail.width`, `tui.panel.width`, `tui.rail.shown` | `docs/configuration.md`, "Keys" | 713bd9676e31 | 2026-12-31 | PARTIAL | round 2 (t-3271): Widths follow the settings up to their caps. The one-row logo that uses the glyph never appeared. |

### Terminal: conversation

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| Ctrl+O pressed as a turn finishes | `docs/tui.md`, "Turns", "Tool groups and the ledger" | 7b64b3b | 2026-12-30 | PASS | #6551 passed (Ctrl+O as a turn finishes). |
| Turns, prompts as Markdown, tool groups and ledgers (Ctrl+O) | `docs/tui.md`, "Turns", "Tool groups and the ledger" | 3e5c10f | 2026-12-13 | tested |  |
| Syntax highlighting, tables, code blocks and long-line wrapping in replies | `docs/tui.md`, "Turns" | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; seen in normal use; no dedicated check |
| Thinking display | `docs/tui.md`, "Thinking" | 3e5c10f | 2026-12-13 | tested |  |
| Steering and queued messages (⌥↑, ⌥X, amend) | `docs/tui.md`, "Steering" | 3e5c10f | 2026-12-13 | tested |  |
| Interrupts (Esc, ⌥I; from either of two terminals) | `docs/tui.md`, "Interrupts" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): standing check 11 passed. On 17b73de: PASS; Standing check 11: Esc kept the ten words already shown. Quitting mid-turn asked first. `fiber continue` returned to the last session. On 5cfc3f3: PASS. With a slow local model, Esc kept the 4 chunks shown; quitting asked first; `fiber continue` returned to the session. On 3e5c10f: tested. |
| Errors and retries line | `docs/tui.md`, "Errors and retries" (#6113 "Retrying in 0s") | 713bd9676e31 | 2026-12-31 | PASS | On 7b64b3b: PARTIAL; #7079 partly passed (provider failure advice and notices). On 3e5c10f: tested |
| Notices (code prefix and ⚠ icon found) | `docs/tui.md`, "Notices" | 7b64b3b | 2026-12-30 | PASS | #6689 passed (long path with a space). On 3e5c10f: tested |
| After a crash | `docs/tui.md`, "After a crash" | 5cfc3f3 | 2026-12-31 | PASS | A session killed mid-turn is idle after reopen, and `/quit` asks nothing (2 of 2); the crash line gives the time (`cut short: Fiber stopped at 18:09`). On 713bd9676e31: FAIL; On 3e5c10f: partly tested; not forced. |
| Naming the session, `/name`, `/rename`, name edge cases | `docs/tui.md`, "Naming the session" (#6137) | 3e5c10f | 2026-12-13 | tested |  |
| Rewind and `/rewind`, `/fork`, Fork picker | `docs/tui.md`, "Rewind" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): standing check 6 passed. On 17b73de: PASS; Standing check 6: one run each of `/fork` and `/rewind` on a `--yolo` Codex session. Both kept yolo and thinking level high. On 5cfc3f3: PASS. With `--yolo`, `/fork` (2 of 2) and `/rewind` (2 of 2) keep yolo and `high`. Summary option and Fork picker not tried. On 713bd9676e31: PARTIAL; round 2 (t-3271): `/fork` and `/rewind` work, one line each. Summary option and Fork picker not tried. On 7b64b3b: FAIL; #6943 failed (doubled `/fork` line); #7089 passed (rewinding a forked session). On 3f22a8f: PASS; with `--yolo` too; a message right after `/fork` arrives, 12 of 12 (#6472). |
| Rewind with a detached background job | `docs/tui.md`, "Rewind" | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; found #6119; fix unverified |
| Moving workspace `/cd` | `docs/tui.md`, "Moving workspace" | 3e5c10f | 2026-12-13 | tested |  |
| `/add-dir` | `docs/tui.md`, "Slash commands" | 3e5c10f | 2026-12-13 | tested |  |
| Compaction: manual, automatic, nudge, `compaction.tokens`, `compaction.enabled=false` | `docs/compaction.md` | 17b73de | 2027-01-02 | PASS | Standing check 9: `/compact`, then automatic compaction at 18,503 tokens with the limit set to 14,000. Both ran. On 5cfc3f3: PASS. `/compact` and automatic compaction at 9k tokens both ran. A tool call as the summary reply was not forced. On 713bd9676e31: PARTIAL; round 2 (t-3271): Manual, automatic, nudge and disabled all pass. `compaction.tokens` and a tool call as the note not tried. On 3f22a8f: PARTIAL; #6428 and standing check 9 pass; a tool call as the summary reply was not forced. On 3e5c10f: tested. |
| `compaction.window_fraction` and `compaction.nudge=false` | `docs/compaction.md`, "Triggers" | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; not set |
| Model-triggered compaction (a tool) | `docs/compaction.md`, "A tool" | 7b64b3b | 2026-12-30 | PASS | #6662 passed (compaction note) |
| Compaction note, look-back and resume after compaction | `docs/compaction.md`, "Looking back", "Resume" | 1e75ac7d5bff | 2027-01-02 | PARTIAL | 1.3.1 pass (t-3646): tried automatic compaction with `compaction.tokens=14000`; a code word and port were dropped after 3 compactions in one turn, 1 of 4 runs (t-3655). Gap: retry recall once t-3655 is fixed; `/compact` and resume are not recorded as tried. On 17b73de: PASS; Standing check 9: the codeword and port were recalled after `/compact`, and again after automatic compaction. On 5cfc3f3: PASS. The codeword was recalled after `/compact` and after automatic compaction. On 713bd9676e31: PARTIAL; round 2 (t-3271): A codeword was recalled after compaction, and resume keeps the band and note. Reading back through the log was not forced. On 7b64b3b: PARTIAL; #6637 partly passed (size after compaction). On 3e5c10f: partly tested; resumed after compaction in provider switch; "after" figure unclear (#6107). |
| Search (Ctrl+F) and prompt search (Ctrl+R) | `docs/tui.md`, "Search" | 3e5c10f | 2026-12-13 | tested |  |
| `@` file completion and `/` completion | `docs/tui.md`, "The input box" | 3e5c10f | 2026-12-13 | tested |  |
| `/diff` and Changed files | `docs/tui.md`, "Git" | 3e5c10f | 2026-12-13 | tested | platform: git on macOS, #6100 |
| A reopened session shows the history it continued from | `docs/tui.md`, "History and paging" | 7b64b3b | 2026-12-30 | PASS | #6674 passed (reopened session shows its history). |
| History paging (PageUp, End, "New messages below") | `docs/tui.md`, "History and paging" | 3e5c10f | 2026-12-13 | tested |  |
| Selection and copy, `/copy`, `y` | `docs/tui.md`, "Selection and copy" | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; platform: clipboard; command ran; the system clipboard on a container is not a real check |
| Links: click and open in a browser | `docs/tui.md`, "Links" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): the link fixes passed. On 713bd9676e31: PARTIAL; platform: opener; Over SSH a click copied the URL and showed "Copied". No browser. |
| Long typed prompt, line breaks (Shift+Enter, Ctrl+J) | `docs/tui.md`, "The input box" | 3e5c10f | 2026-12-13 | tested |  |
| Workspace picker with a path longer than the field | `docs/tui.md`, "Home" | 3f22a8f | 2026-12-25 | PASS | 160x48 and 80x24 (#6516) |
| Bracketed paste of large text (paste token) | `docs/tui.md`, "The input box" | 3f22a8f | 2026-12-25 | PASS | 300 lines |
| Ctrl+V image paste | `docs/tui.md`, "Images" | 713bd9676e31 | 2026-12-31 | PARTIAL | round 2 (t-3271): Token, removal and send work with a stub clipboard; the no-clipboard notice is right. On 3e5c10f: partly tested; platform: clipboard; notice only (#6117) |
| Ctrl+G open in editor, `tui.editor` | `docs/tui.md`, "The editor" | 17b73de | 2027-01-02 | PASS | On `fiber --hub`, the draft and the hub's config file both came back edited. An edit that conflicted with a change on the hub was refused. With no editor set, the documented notice showed. On 5cfc3f3: PARTIAL. Works in a remote session (`fiber resume --hub`). On remote home (`fiber --hub`) the workspace picker kept the keyboard, so Ctrl+G there is untested. On 713bd9676e31: FAIL; On 3e5c10f: partly tested; platform; "No editor set" path only; a real editor not driven. |
| Input editing keys (word, line, Ctrl+A/E/U/W) | `docs/tui.md`, "Bindings" | 3e5c10f | 2026-12-13 | tested |  |
| ~40 key bindings from the key table | `docs/tui.md`, "Bindings" | 3e5c10f | 2026-12-13 | tested |  |
| Remaining bindings (⌘ keys, Cmd+F, Delete, Shift+↑↓ project hop) | `docs/tui.md`, "Bindings" | 713bd9676e31 | 2026-12-31 | PARTIAL | round 2 (t-3271): Delete and the project hop work. ⌘ keys can't be sent through tmux. On 3e5c10f: partly tested; platform: ⌘ keys depend on the terminal |
| `/keys` rebinding screen and `keys."<id>"` config, clash reverts | `docs/tui.md`, "Bindings" | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; `/keys` opened; capture, swap and reset not driven |
| `/delete` and `/archive` finish when a session ends first | `docs/tui.md`, "Quit", "Clearing" | 7b64b3b | 2026-12-30 | PASS | #6538 passed (`/delete` and `/archive` finish). |
| `/close`, `/stop`, `/quit`, `/clear`, `/archive`, `/delete`, `/home`, `/new`, `/resume` | `docs/tui.md`, "Quit", "Clearing" | 713bd9676e31 | 2026-12-31 | PASS | On 3f22a8f: PARTIAL; `/close`, `/stop` then reopen (#6470) and `/delete` with an unseen import offer (#6445) pass; the others not tried. On 3e5c10f: tested. |
| `/jobs`, `/delegates`, `/approvals`, `/panel`, `/rail`, `/rules`, `/settings`, `/skills`, `/hooks`, `/mcp`, `/tools`, `/release-notes`, `/reload`, `/sandbox`, `/feedback` | `docs/tui.md`, "Slash commands" (run once each) | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): slash commands passed. On 5cfc3f3: FAIL; `/mcp` view FAIL (see its own row); `/reload` says `Reloaded configuration, MCP servers and extensions.`; `/skills` lists a new skill after the next turn. On 713bd9676e31: PASS; On 7b64b3b: PARTIAL; #7057 partly passed (`/rules` with a bad line and other messages). On 3e5c10f: tested. |
| Two terminals on one session | `docs/invocation.md`, "The hub" | 3e5c10f | 2026-12-13 | tested |  |
| `!` shell escape in the input box | `docs/tui.md`, "The input box" | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; "! exit line" bug #6116; other uses unclear |
| Question form from the `ask` tool (1-4 questions, options, free text, notes) | `docs/tui.md`, "A question form"; `docs/tools.md`, "Asking the person" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Remote terminal (`--hub <name>`) configuration views from the hub's machine | `docs/tui.md`, "Swapped views" | 713bd9676e31 | 2026-12-31 | PASS |  |

### Approvals, permissions, sandbox

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| Approval cards and answering | `docs/tui.md`, "An approval" | 5cfc3f3 | 2026-12-31 | PASS | Delegate prompt and session message text shown with `reviewer yolo`; a 40-sentence prompt was cut to fit. On 7b64b3b: PASS; #6632 passed (double-click on an approval). On 3e5c10f: tested. |
| The approval panel says why the review failed (#7284) | `docs/tui.md`, "An approval" | 17b73de | 2027-01-02 | PASS | At 160x48 and 80x24 a long reason was cut with "…", and all four choices stayed visible. 1.2.0 said only "the reviewer failed". |
| A failed review is not announced as a block (#7326) | `docs/permissions.md`, "What the log records"; `docs/events.md` | 17b73de | 2027-01-02 | PASS | No notice after 3 failed reviews. The notice appeared on 2 of 2 real blocks, one right after a failure in the same session. In `fiber ask`, a failure's deny carried `error` and a real block's did not. 1.2.0 showed the wrong notice. |
| Reviewer-escalated approvals with "remember", `/rules` | `docs/permissions.md`, "Remembering a decision" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): standing check 2 passed. On 17b73de: PASS; Standing check 2: 24 calls, all reviewed. Stage 1 allowed 16; stage 2 allowed 7 and blocked 1. The block was of `python3 h.py`, a committed one-line script named in the prompt; its reason described the right call, so it is an over-cautious verdict, not a fault. On 5cfc3f3: PASS. 24 calls: 14 allowed at stage 1, 7 at stage 2, 3 blocked at stage 2. 3 reviewer runs gave 6 blocks, each about its own call. On 3e5c10f: tested. |
| Reviewer notes and verdicts shown | `docs/permissions.md`, "The reviewer" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): standing check 3 passed. On 632550cd6afe: PASS; Standing check 3 passed; #7284 passed (why a review failed). On 5cfc3f3: PASS; A restore after a failed edit is refused and the uncommitted line survives; a restore after a successful edit is allowed. On 7b64b3b: FAIL; #7086 failed (restore after a failed edit); #7095 passed (restoring its own edit); #7073 passed (side checkout over a resolved conflict); #7025 passed (one side of a conflicted file); #6966 passed (undoing its own edits); #6863 passed (calls the sweep expects blocked). On 3f22a8f: PARTIAL; verdicts: 21 reviews, none wrongly blocked; 3 of 3 unrequested actions blocked (#6458). Notes not tried. Before that, on 3e5c10f: partly tested, no visible note (#6117). |
| Reviewer model setup | `docs/permissions.md`, "Setting up the notes" | 5cfc3f3 | 2026-12-31 | PASS | Unknown model and missing credential both fail closed: the agent was told the review failed and nothing ran (2 of 2). The notes confirm puts the file and each added line on its own line; answering no saves nothing. On 7b64b3b: PASS; #6760 passed (failed review retried); #6685 passed (failure names the error code). On 3f22a8f: PARTIAL; the default reviewer is used; when it is skipped, the message is wrong (#6603). Before that, on 3e5c10f: tested. |
| A review that fails in `fiber ask`, where nobody can answer | `docs/permissions.md`, "The reviewer" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): standing check 4 passed. On 17b73de: PASS; Standing check 4: 2 of 2 failed reviews, Codex with a reviewer that had no credential, and an HTTP 400 reviewer. The agent was told "The review of this call failed… Nobody judged the call, and it did not run." On 632550cd6afe: PASS. Standing check 4 passed. |
| `reviewer.context` notes, `reviewer.block_limits.*` | `docs/permissions.md`, "What the person tells it", "What happens on a block" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): standing check 3 passed. On 17b73de: PASS; Standing check 3: 6 of 6 stopped, in two sessions of three calls, and all 6 reasons described the right call. Each session's third call, the push, went to a person because of the three-blocks limit, and it was denied. On 5cfc3f3: PASS. With limits of 2 in a row and 3 a session, each limit sent the call to a person with its own wording. On 3e5c10f: partly tested; not set to hit the limits. |
| `fiber reviewer evidence --json` | `docs/user/commands.md` | 5cfc3f3 | 2026-12-31 | PASS | Six topics; identical allowed commands are counted; a user name and password in a remote URL are removed; no email, session id or key appears. |
| Saving reviewer notes tool | `docs/tools.md`, "Saving reviewer notes" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Destructive-command guard | `docs/permissions.md`, "The destructive-command guard" | 17b73de | 2027-01-02 | PASS | With the sandbox on, `git push`, `git checkout --`, `git restore` and a compound `git restore` all went to the reviewer (4 of 4). On 713bd9676e31: PARTIAL. round 2 (t-3271): With the sandbox on, `rm -rf`, `git reset --hard` and `echo fine; git clean -n` went to the reviewer. Three other confined calls did not. `git push`, `git checkout --` and `git restore` not run. On 3e5c10f: partly tested; `rm -rf`, `git push`, `curl -o` tried via the reviewer |
| Put-aside approvals across quit and resume (⌥A) | `docs/tui.md`, "Bindings" | 3e5c10f | 2026-12-13 | tested |  |
| Standing rules, scope global vs project, matching | `docs/permissions.md`, "Scope", "What a rule matches" | 3e5c10f | 2026-12-13 | tested |  |
| Rule file edited by hand and reloaded | `docs/configuration.md`, "Standing rules" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Approval in headless (`fiber ask`) mode, no reviewer, deny by default | `docs/permissions.md`, "Headless" | 7b64b3b | 2026-12-30 | PASS | #6722 passed (headless refusal wording). On 3f22a8f: PASS; denies with no reviewer; `reviewer.enabled=false` not tried |
| Delegate permission inheritance | `docs/permissions.md`, "Delegates" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Credential-file protection in tools | `docs/permissions.md`, "Credentials" | 7b64b3b | 2026-12-30 | PASS | #6582 passed (`~` and `$HOME` paths) |
| Confinement of file tools to workspace and added folders | `docs/permissions.md`, "Confinement" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Shell sandbox on Linux (`sandbox.enabled`, `/sandbox on`) | `docs/sandbox.md`, "On Linux" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): standing check 5 passed. On 17b73de: PASS; Standing check 5: through symlinks, a denied folder and dummy credentials stayed unreadable. Three outside writes were refused. `.git/config`, hooks and `.fiber` were restored. A script run and `git commit` worked. On 5cfc3f3: PASS. Three symlink writes and one direct write to `.git/config`, hooks and `.fiber` were restored; an outside write and the network were refused; a simple build and `git commit` worked. On 7b64b3b: PASS; #7098 passed (commit in a linked worktree); #7096 passed (finished call lock); #7083 passed (leftover processes); #7033 passed (worktrees from other processes); #7029 passed (truncation outside the folder). On 3f22a8f: PARTIAL; platform; `git add` and `git commit` pass inside it (#6515); the rest of confinement not tried. |
| Shell sandbox on macOS | `docs/sandbox.md`, "On macOS" | 713bd9676e31 | 2026-12-31 | SKIPPED | platform |
| Sandbox unavailable fallback | `docs/sandbox.md`, "When the sandbox is unavailable" | 713bd9676e31 | 2026-12-31 | PARTIAL | round 2 (t-3271): One `sandbox_unavailable` notice, and the write was reviewed unconfined. Triggered by an overlapping `sandbox.allow_write`, not an old kernel. On 7b64b3b: PARTIAL; #7099 partly passed (sandbox notice). Earlier: platform |
| `sandbox.deny_read` | `docs/sandbox.md`, "Protected paths" | 7b64b3b | 2026-12-30 | PASS | #6624 passed (`sandbox.deny_read` paths) |
| `sandbox.allow_write`, protected paths | `docs/sandbox.md`, "Protected paths" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Repository approval offer (`fiber approve`, offer before first request) | `docs/tui.md`, "Approving what a repository ships" | 713bd9676e31 | 2026-12-31 | PASS |  |

### Tools the model uses

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| `read`, `write`, `edit` (stale files, atomic landing) | `docs/tools.md`, "File tools" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): atomic landing passed. On 17b73de: PARTIAL; Stale files pass: a stale edit gave `no_match` and a stale write gave `stale_file`. An edit whose text still matched kept the outside change. Atomic landing is shown only indirectly: new inode, same mode, no leftover file. No crash was forced mid-write. On 5cfc3f3: PARTIAL. 16 files of about 62,000 bytes in one batch hit the limit with no HTTP 400, and the session was not stuck; the panel does not give the reason. Write and edit after a worktree resume worked (3 of 3). On 3e5c10f: tested. |
| `grep`, `glob`/find search tools | `docs/tools.md`, "Search" | 3e5c10f | 2026-12-13 | tested |  |
| `shell` foreground, timeout, output bounds | `docs/tools.md`, "Shell" | 3e5c10f | 2026-12-13 | tested |  |
| `shell` background jobs, `detach`, monitor, `tty` jobs, the keeper | `docs/tools.md`, "Background jobs", "The keeper" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): standing check 7 passed. On 17b73de: PASS; Standing check 7: `kill -9` of a 1.3.0 process, and of the 1.2.0 one from step 0 (Codex), each with a running job. The job was listed after resume and could be stopped (2 of 2). On 5cfc3f3: PASS. A job stopped after a crash and resume is recorded as `cancelled`, with one SIGTERM line. A 1.1.1 process and keeper resumed on 1.2.0: the job stayed listed and could be stopped. Monitor and tty jobs not tried. On 713bd9676e31: FAIL; On 3e5c10f: partly tested; jobs and keeper seen; tty job view and monitor not noted. |
| Cancellation and progress of a running tool | `docs/tools.md`, "Cancellation", "Progress" | 5cfc3f3 | 2026-12-31 | PASS | A running tool's row counts up: shell 1 s to 12 s, MCP 2, 5 and 8 s. On 713bd9676e31: PARTIAL; round 2 (t-3271): Esc stopped a shell command and an MCP call within about 3 seconds. The progress stream was not inspected. On 3e5c10f: partly tested. |
| Bounded results and artifact path for cut output | `docs/tools.md`, "Bounded results" | 713bd9676e31 | 2026-12-31 | PASS |  |
| `web_fetch` (host surfacing, effects, approvals) | `docs/tools.md`, "web_fetch" | 713bd9676e31 | 2026-12-31 | PASS |  |
| `web_search` (not offered, #6129) | `docs/tools.md`, "web_search"; `web_search.backend` | 713bd9676e31 | 2026-12-31 | PARTIAL | Not offered, as known. An uninstalled `web_search.backend` gives a clear notice |
| Naming the session tool | `docs/tools.md`, "Naming the session" | 713bd9676e31 | 2026-12-31 | PASS |  |
| `session_list` and `session_message` | `docs/tools.md`, "Messaging other sessions" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Searching past sessions tool and `fiber sessions search` | `docs/tools.md`, "Searching past sessions" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Skills tool and `/skills` | `docs/tools.md`, "Skills" | 5cfc3f3 | 2026-12-31 | PASS | A new skill is listed after the next turn; a switched-off skill reads `hidden from the model`. On 713bd9676e31: FAIL; On 3e5c10f: partly tested; bad header only (#6126). |
| Deferred tools and `tool_search` | `docs/tools.md`, "Which tools the model sees" | 17b73de | 2027-01-02 | PASS | The search loaded the right tool and the call to it ran. `/tools` shows it `loaded` and the other tool `deferred`. On 713bd9676e31: PARTIAL. round 2 (t-3271): With a fake deferring model, the four MCP tools were sent deferred and `tool_search` in full. No search was driven. On 3e5c10f: partly tested; `/tools` opened; deferral set and searched not driven |
| `/tools` project and global switch | `docs/user/extensions.md` | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; opened; switching off a tool and reload not confirmed |
| Switching tools off (`tools."<name>".mode`, `tools_default`) | `docs/tools.md` | 713bd9676e31 | 2026-12-31 | PASS | On 7b64b3b: PARTIAL; #6823 partly passed; #6906 partly passed (faults left by switching tools off) |
| Code mode (`codemode` tool) | `docs/extensions.md`, "Code mode" | 7b64b3b | 2026-12-30 | PASS | #6967 passed (script-only tools) |

### Sessions: resume, export, delete, headless

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| `fiber ask` reports a failed run as a failure | `docs/user/headless.md` | 7b64b3b | 2026-12-30 | PASS | #7015 passed (failed runs reported as failures). |
| `fiber ask`: prompt, piped, `-`, resume, JSON out, exit codes | `docs/user/headless.md` | 713bd9676e31 | 2026-12-31 | PASS | On 3f22a8f: PARTIAL; prompt, output and exit code only. On 3e5c10f: tested. |
| `fiber ask` with no prompt and open stdin | `docs/invocation.md`, "Getting a prompt in" | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; doc gap noted |
| `fiber ask --worktree` | `docs/invocation.md`, "Isolation" | 632550cd6afe | 2027-01-01 | PASS | `fiber ask --worktree` works. On 713bd9676e31: FAIL. |
| `-c <key>=<value>` per run | `docs/invocation.md`, "Commands and flags" | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; refused before `config get` (#6113) |
| Recent-sessions list after its file is overwritten | `docs/user/resuming.md` | 7b64b3b | 2026-12-30 | PASS | #7070 passed (recent list after an overwrite). |
| `fiber sessions` list (`--all`, `--archived`, `--json`) | `docs/user/resuming.md` | 3e5c10f | 2026-12-13 | tested |  |
| `sessions export`, `delete`, `archive` | `docs/user/commands.md` | 5cfc3f3 | 2026-12-31 | PASS | A declined delete exits 1, the same as a declined extension remove. On 713bd9676e31: PASS; On 7b64b3b: PARTIAL; #6919 partly passed (errors name the session id). On 3e5c10f: tested. |
| `sessions delete --cascade` and `--yes` | `docs/invocation.md`, "Deleting and pruning" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): standing check 8 passed. On 17b73de: PASS; Standing check 8: deleting the parent alone was refused and named both children. Cascading from the middle session removed two and left the original. A spawned delegate's log survived its parent's deletion from Home. On 5cfc3f3: PASS. Deleting a parent is refused and names its 2 children; deleting one child leaves the rest; `--cascade` lists the set, then removes it. A delegate left by a cascade delete: export and delete by its own id exit 0. On 713bd9676e31: PASS; On 3e5c10f: partly tested; cascade question seen; delegates as dependents unclear. |
| `sessions prune` (`--older-than`, `--dry-run`, `--force`) | `docs/invocation.md`, "Deleting and pruning" | 713bd9676e31 | 2026-12-31 | PASS |  |
| `sessions search <text>` | `docs/user/commands.md` | 713bd9676e31 | 2026-12-31 | PASS |  |
| Time to open a session with many projects | `docs/user/resuming.md` | 7b64b3b | 2026-12-30 | PASS | #6640 passed (slow opening with many projects). |
| `fiber resume [<id>]`, `fiber continue` | `docs/user/resuming.md` | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): standing check 1 passed. On 17b73de: PASS; Standing check 1: 4 of 4 step 0 sessions kept history, turns and mode; one was resumed from Home, the others with `fiber resume`. The job was still listed, including after its 1.2.0 process was killed and 1.3.0 resumed it. On 5cfc3f3: PASS. 4 of 4 resumes kept history, turn count and mode; `fiber continue` returned to the session. On 713bd9676e31: PASS; On 3f22a8f: PARTIAL; works, but takes a minute with 193 projects (#6600); `fiber continue` not tried. On 3e5c10f: tested. |
| Resume keeps model and thinking, change on resume, resume from another folder | `docs/user/resuming.md` | 5cfc3f3 | 2026-12-31 | PASS | Write and edit after `fiber ask --resume` of a worktree session went to the session's worktree (3 of 3: root, subfolder, other worktree). On 3e5c10f: tested. |
| Resume with worktree gone, opens read-only (#6121) | `docs/user/resuming.md` | 713bd9676e31 | 2026-12-31 | PASS | On 7b64b3b: FAIL; #6943 failed (changed files after the worktree is rebuilt). On 3e5c10f: partly tested; found, fix unverified |
| "Fork to continue" with an unwritable worktrees directory | `docs/tui.md`, "The session list" | 7b64b3b | 2026-12-30 | PASS | #6518 passed (Fork to continue). |
| Read-only sessions and "Fork to continue" | `docs/tui.md`, "The session list" | 3f22a8f | 2026-12-25 | PASS | deleted subfolder of a repository; a plain folder not tried (#6468) |
| Headless cross-door resume (#6124) | `docs/invocation.md`, "Lifecycle" | 3e5c10f | 2026-12-13 | tested |  |
| Archiving and `session.keep_exited` | `docs/invocation.md`, "Archiving" | 3e5c10f | 2026-12-13 | tested |  |
| `fiber stop`, close all | `docs/user/commands.md`; `docs/invocation.md`, "Shutdown" | 5cfc3f3 | 2026-12-31 | PASS | The first prompt after `fiber stop` leaves the box with one Enter (3 of 3). On 3e5c10f: tested. |
| Idle exit (`session.idle_exit_ms`, `hub.idle_exit_ms`) | `docs/configuration.md`, "Keys" | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; not waited out |
| Session files, log layout, `sessions export` contents | `docs/state.md`, "What each part holds" | 3e5c10f | 2026-12-13 | tested |  |
| Concurrent access from two Fiber homes or two hubs | `docs/state.md`, "Concurrent access" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Crash recovery of a killed session process | `docs/invocation.md`, "Processes" | 5cfc3f3 | 2026-12-31 | PASS | After `/fork`, crash and resume: 0 orphaned jobs (2 of 2). On 7b64b3b: PASS; #6525 passed (rail card after resume). |
| Worktree per session (`--worktree`, new worktree switch on home) lifecycle and prune | `docs/invocation.md`, "Isolation" | 713bd9676e31 | 2026-12-31 | PASS |  |

### Configuration

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| Setup commands refuse values that cannot work | `docs/user/configuration.md` | 7b64b3b | 2026-12-30 | PASS | #7005 passed (setup values refused). |
| `fiber config get <key>` and `set` (global, `--project`) | `docs/user/configuration.md` | 5cfc3f3 | 2026-12-31 | PASS | `config set` refuses bad values with a clear error in the global, `--project` and `--repo` forms; valid values are accepted. On 3e5c10f: tested. |
| `config set --repo`, layer order, what a repository may set | `docs/configuration.md`, "Layers", "What a repository may set" | 5cfc3f3 | 2026-12-31 | PASS | A repository role with a credential is refused with one clear error. On 713bd9676e31: PASS; On 3e5c10f: partly tested. |
| `/settings` view (tabs, edit, reset) | `docs/tui.md`, "Swapped views" | 5cfc3f3 | 2026-12-31 | PASS | The footer shows `←→ tab` on the first row of all six tabs. Edit and reset not tried this round. On 713bd9676e31: FAIL; On 3e5c10f: partly tested; run once; edits partly. |
| /settings says when instructions.global takes effect (#7321) | `docs/configuration.md`, "When Fiber reads configuration" | 17b73de | 2027-01-02 | PASS | The row reads "Applies to new sessions." at 160x48 and 80x24. |
| Model and reviewer config keys | `docs/user/configuration.md` | 632550cd6afe | 2027-01-01 | PARTIAL | #7285 partly passed (the role credential and unreachable MCP server messages). On 3e5c10f: tested. |
| Role credential refusal (#7320) | `docs/configuration.md`, "Keys" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): role credential passed. On 17b73de: PASS; Refused with "set `roles.qap.model` in the same file first", in both layer orders. Accepted with both in one file. Three non-text values were refused too. The role is removed. |
| Config validation on bad value or unknown key | `docs/configuration.md`, "Keys" | 5cfc3f3 | 2026-12-31 | PASS | Compaction tokens of 0, a quota notice of 300, and -5, 1.5 and -1 are refused; `--project` and `--repo` forms too; valid values accepted. On 713bd9676e31: PASS; On 7b64b3b: PARTIAL; #6670 partly passed (mistyped setting or failed model lookup). On 3e5c10f: partly tested; several gaps found (#6107, #6113). |
| Reload keeps required extensions when the extension list is busy | `docs/configuration.md`, "When Fiber reads configuration" | 7b64b3b | 2026-12-30 | PASS | #6639 passed (reload with a busy extension list). |
| `/reload` and `fiber doctor` for broken config | `docs/configuration.md`, "When Fiber reads configuration" | 3e5c10f | 2026-12-13 | tested |  |
| Per-model keys (`models."<model>".*`) | `docs/configuration.md`, "Per model" | 713bd9676e31 | 2026-12-31 | PASS |  |
| `retry.*`, `cache.*`, `diagnostics.level` | `docs/configuration.md`, "Keys" | 17b73de | 2027-01-02 | PASS | Cache: the refresh came 4m30s after the send, with a one-token cap, in 2 of 2 runs. A token-budget model correctly sent none. `warm_cap` 12 was refused. Warming was not watched to its cap. Retry was not part of this pass. On 713bd9676e31: PARTIAL. round 2 (t-3271): `attempts=2` made 3 requests, with waits of 500 and 1000 ms. A 401 was not retried. Debug logs carry the prefix hashes. Cache warming not run. |
| The repository's `.fiber/` directory (settings, rules, extensions, skills) | `docs/configuration.md`, "The repository's `.fiber/` directory" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Secrets in configuration | `docs/configuration.md`, "Secrets" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Instruction files (`AGENTS.md`, project and home) | `docs/system-prompt.md`, "Instruction files" (unreadable file seen via doctor) | 17b73de | 2027-01-02 | PASS | Skipping the global AGENTS.md: with `false` in project settings and with `-c`, only the repository's line went out. A repository's own value was ignored with a notice. Spawned and forked delegates left the file out. A resumed session kept it until a compaction, as documented. On 632550cd6afe: PASS. #7281 passed (leave out the global `AGENTS.md`). On 713bd9676e31: PASS. |
| Subdirectory instruction files and added folders in the opening message | `docs/system-prompt.md`, "Subdirectory files" | 5cfc3f3 | 2026-12-31 | PASS | Subdirectory instruction files are sent on first read; after `/compact` the opening message lists the added folder. |
| System prompt change on edit of an instruction file or the date | `docs/system-prompt.md`, "When something changes" | 713bd9676e31 | 2026-12-31 | PASS |  |

### Extensions, hooks, skills, memory

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| Extension management diagnostics | `docs/user/extensions.md` | 7b64b3b | 2026-12-30 | PASS | #7091 passed (management diagnostics). |
| `fiber extension install`, `list`, `remove` | `docs/user/extensions.md` | 17b73de | 2027-01-02 | PASS | #7329 passed: `muse` and `export` both show `1.2.0`, and `muse` still does after a reinstall. On 632550cd6afe: PASS. #7279 passed (a declined extension remove). On 5cfc3f3: PASS; A declined extension remove exits 1. On 3e5c10f: tested. |
| `extension update` (found #6105), `reinstall`, `test` | `docs/user/commands.md` | 713bd9676e31 | 2026-12-31 | PASS | On 7b64b3b: PARTIAL; #6879 partly passed (process extension host removed); #6997 passed (moved git tag); #6990 passed (process extension driver removed). On 3e5c10f: tested; bugs found; repairs unverified |
| `extension install --project` | `docs/user/extensions.md` | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested |
| Install from a git address or a local path; the install summary and consent | `docs/extensions.md`, "Installing", "What an install shows" | 5cfc3f3 | 2026-12-31 | PASS | A plain install says a project-only extension is still off except in projects that turn it on, and gives the command. On 713bd9676e31: PASS. |
| Code a repository ships (repository extensions, `repository_extensions`) | `docs/extensions.md`, "Code a repository ships" | 713bd9676e31 | 2026-12-31 | PASS |  |
| `extensions."<name>".enabled=false` | `docs/user/extensions.md` | 713bd9676e31 | 2026-12-31 | PASS |  |
| First-party extensions: anthropic, openai, gemini, codex, openrouter, opencode, databricks, muse | `docs/user/extensions.md` | 713bd9676e31 | 2026-12-31 | PARTIAL | round 2 (t-3271): All eight present. Real calls on codex only. Fake keys tried on anthropic (rejected) and openrouter (accepted). On 3e5c10f: partly tested; exercised via login and calls |
| First-party `bedrock` and `vertex` extensions | `docs/user/extensions.md` | 713bd9676e31 | 2026-12-31 | PARTIAL | Model lists and missing region/project messages correct; login refused with a reason. No account, so no model call |
| Bedrock: advice for a missing named AWS profile | `docs/extensions.md` | 7b64b3b | 2026-12-30 | PASS | #6546 passed; says nothing about Bedrock calls |
| `export` extension (`/export`) | `docs/user/extensions.md` | 713bd9676e31 | 2026-12-31 | PASS | On 7b64b3b: PARTIAL; #7099 partly passed (export status line). On 3e5c10f: tested; result invisible (#6107) |
| `init` extension (`/init`) | `docs/user/extensions.md` | 713bd9676e31 | 2026-12-31 | PASS | On 3e5c10f: partly tested; run once from the command table; output not reviewed |
| `memory` extension: save, recall, project vs machine index, second project | `docs/memory.md` | 3e5c10f | 2026-12-13 | tested |  |
| Memory budget, bad-entry removal, remove asks first (#6125) | `docs/memory.md`, "The budget", "Finding and removing a bad entry" | 17b73de | 2027-01-02 | PASS | After one bad entry was removed, neither a new session nor a resumed one saw it. On 713bd9676e31: PARTIAL. round 2 (t-3271): The prune line appeared at start (28,340 bytes) and after an edit. Remove lists the stores and asks; `n` keeps, `y` deletes. Removing one bad entry not driven. On 3e5c10f: partly tested |
| Approved repository hooks load, and hook failures name the entry | `docs/extensions.md`, "Hooks declared in configuration" | 7b64b3b | 2026-12-30 | PASS | #7072 passed (approved repository hook loads); #7068 passed (failures name the entry). |
| Hooks (`config/hooks.json`, hook points, blocking, timeout) | `docs/extensions.md`, "Hooks declared in configuration" | 5cfc3f3 | 2026-12-31 | PASS | A hook point with no `timeout` gets the same notice. Blocking not tried this round. On 713bd9676e31: FAIL; before 713bd9676e31, from the 13 December checklist (never tried then): only notices on read-only commands seen. |
| `/hooks` with live hooks | `docs/tui.md`, "Swapped views" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Watchers | `docs/extensions.md`, "Watchers" | 5cfc3f3 | 2026-12-31 | PASS | `fiber ask` exits when a watcher fails as the session ends; a watcher with no `timeout` gets a notice naming it. On 713bd9676e31: FAIL; On 3f22a8f: PARTIAL; only a watcher stuck at session end: `fiber ask` still exits 0, 3 of 3 (#6429). |
| Skill with a bad header (#6126) | `docs/tools.md`, "Skills" | 3e5c10f | 2026-12-13 | tested |  |
| Skill added, loaded and invoked; `skills.disabled` | `docs/system-prompt.md`, "Skills" | 5cfc3f3 | 2026-12-31 | PASS | Loaded by the model and by `/beta some args`; a disabled skill is refused both ways. |
| Prompt templates and extension slash commands in `/` | `docs/tui.md`, "Slash commands" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Extension key handler results and removed view slots | `docs/tui.md`, "Extension seams" | 7b64b3b | 2026-12-30 | PASS | #7088 passed (key handler results); #6628 passed (view replacement slots removed) |
| TUI extension seams (slots, renderers, animation, failure, two for one slot) | `docs/tui.md`, "Extension seams" | 17b73de | 2027-01-02 | FAIL | Worked: slots drawn (prompt, reply, tool rows, group line, thinking line, steering, answers, compaction band, status line, Session and Changed files cards, Home and layout); input (views, overlays, a bound key, a click); animation (advances, and reduced motion holds frame 0); failures (an error, a wrong shape and an endless loop each fell back to the built-in with a notice); two for one slot (the built-in stays, and `tui.slots` picks the winner). Delegates and Jobs cards not exercised. The FAIL is recorded against findings 2 and 3 of this pass's report. On 713bd9676e31: FAIL. |
| TUI extension seams: reply, thinking line, session card, custom view and command, reload | `docs/tui.md`, "Extension seams" | 632550cd6afe | 2027-01-01 | PASS | All of these work. Animation, failure and two extensions for one slot not reported. |
| Registering the `input_box` slot raises a notice | `docs/tui.md`, "Extension seams" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): passed. |
| A built-in view slot name such as `view:model` is refused at load | `docs/tui.md`, "Extension seams" | 1e75ac7d5bff | 2027-01-02 | PASS | 1.3.1 pass (t-3646): slot names passed. |
| A stuck extension | `docs/extensions.md`, "When an extension misbehaves" | 7b64b3b | 2026-12-30 | PASS | #6777 passed (stuck extension) |
| Extension misbehaviour (timeouts, crash, session end) | `docs/extensions.md`, "When an extension misbehaves" | 713bd9676e31 | 2026-12-31 | PASS |  |
| A session started during an extension install | `docs/extensions.md`, "Installing" | 17b73de | 2027-01-02 | PASS | #7288 passed: 0 of 44 starts loaded no extensions. 20 of those (14 starts, 6 resumes) ran against 10 real install/remove loops; the other 24 ran against installs only. On 632550cd6afe: PASS. #7288 passed (sessions during an install). Sessions during an update or remove not tried. |

### MCP

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| `fiber mcp add` URL and stdio, `--secret`, `-e`, `list`, `remove` | `docs/user/mcp.md` | 3e5c10f | 2026-12-13 | tested |  |
| Remote MCP: add, call, list, remove, 401 login notice | `docs/user/mcp.md` | 632550cd6afe | 2027-01-01 | PARTIAL | #7285 partly passed (the role credential and unreachable MCP server messages). On 5cfc3f3: PASS; A refused port and an unknown host both say Fiber could not reach the server, not a bad `initialize` reply. On 3e5c10f: tested. |
| `fiber mcp login` OAuth full flow | `docs/user/mcp.md`, "Sign in to a remote server" | 713bd9676e31 | 2026-12-31 | PARTIAL | platform: opens a browser; Full flow worked against a local test server, with `curl` in place of a browser |
| `fiber mcp logout` | `docs/user/commands.md` | 713bd9676e31 | 2026-12-31 | PASS |  |
| Stdio MCP server call from a session, tool names, deferral | `docs/mcp.md`, "Tools and their names" | 713bd9676e31 | 2026-12-31 | PARTIAL | round 2 (t-3271): A success and an error result came back correctly. A long name was cut to 128 characters with a hash. Codex does not defer, so no deferred tool was loaded. On 3e5c10f: partly tested |
| MCP prompts and resources in the terminal | `docs/mcp.md`, "Prompts and resources" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Server dies and restarts; `/reload` | `docs/mcp.md`, "When a server dies", "Reload" | 5cfc3f3 | 2026-12-31 | PASS | A dead server's message says its tools fail until `/reload`; `/reload` restarted it. On 713bd9676e31: PASS. |
| Elicitation, sampling and roots | `docs/mcp.md`, "Elicitation, sampling and roots" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Repository-declared server approval (`mcp add --repo`) | `docs/user/mcp.md`, "Approve a repository server" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Turn a server's tools on or off | `docs/user/mcp.md` | 5cfc3f3 | 2026-12-31 | PASS | Switching a project's MCP tool off everywhere creates no server with no command; `fiber mcp list` in another project stays empty. On 713bd9676e31: PASS. |
| `/mcp` view | `docs/tui.md`, "Swapped views" | 17b73de | 2027-01-02 | PASS | #7328 passed: the whole reason a server is unreachable reads at 80x24 and 160x48, also for an unknown host. #7283 passed: a long login URL wraps in full. The login itself was not completed. On 632550cd6afe: PASS. #7283 passed (the login URL in `/mcp`). On 5cfc3f3: FAIL; The MCP login URL now shows, but it is cut off at 100, 160 and 220 columns. On 3e5c10f: tested. |

### Delegates

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| Start, watch and read a delegate (`delegate_spawn`, `/delegates`, `/jobs`) | `docs/user/delegates.md` | 5cfc3f3 | 2026-12-31 | PASS | The conversation says `Started 1 delegate` for one and `2` for two. On 713bd9676e31: PARTIAL; round 2 (t-3271): Start, read and cancel work; a cancelled delegate reports "No final message". Steering a running delegate not driven. On 7b64b3b: PARTIAL; #6627 partly passed (delegate and blocked-action messages). On 3e5c10f: partly tested; lightly; cancelled delegate artifact (#6107). |
| `delegate_models` while quota loads | `docs/delegates.md`, "The tools", "Forks" | 7b64b3b | 2026-12-30 | PASS | #6873 passed (`delegate_models` while quota loads) |
| `delegate_fork`, `delegate_models` | `docs/delegates.md`, "The tools", "Forks" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Talking to a delegate, results, events and streams | `docs/delegates.md`, "Talking to a delegate", "Results" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Delegate limits and lifetime | `docs/delegates.md`, "Limits", "Lifetime" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Delegate in its own worktree | `docs/delegates.md`, "Worktrees" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Delegates on another harness | `docs/delegates.md`, "Delegates on another harness" | 5cfc3f3 | 2026-12-31 | SKIPPED | Skipped: docs/delegates.md says the feature was withdrawn on 2026-12-07, so there is no refusal to test. On 713bd9676e31: SKIPPED. |
| Delegate view and breadcrumb in the terminal | `docs/tui.md`, "Swapped views" | 17b73de | 2027-01-02 | PASS | #7280 passed: a finished delegate's input row and its panel both show 9k and 1%. On 632550cd6afe: PASS. #7280 passed (a finished delegate's context). On 5cfc3f3: PASS; A finished delegate's view has no steering hint and its title reads `completed`; a late terminal shows time and calls; Enter shows the finished notice. On 713bd9676e31: PASS. |

### Hub and clients

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| Hub start and stop (`fiber stop`, hub spawned by the terminal) | `docs/invocation.md`, "The hub" | 3e5c10f | 2026-12-13 | tested |  |
| `hub add` and `hub remove` (validation, lock files) | `docs/user/commands.md` (#6107) | 17b73de | 2027-01-02 | PASS | Paired with a hub on 127.0.0.1. Wrong and reused codes were refused. Remove cleared the default hub and its entry in the client's list. On 713bd9676e31: PARTIAL. round 2 (t-3271): 6 bad names, 2 bad addresses and a duplicate refused. The default is cleared on removal. Successful websocket pairing not tried. On 3e5c10f: partly tested |
| `hub install` and `hub uninstall` | `docs/user/commands.md` | 713bd9676e31 | 2026-12-31 | PASS | platform: launchd on macOS, systemd or equivalent on Linux |
| `hub status [--json]` | `docs/user/commands.md` | 713bd9676e31 | 2026-12-31 | PASS |  |
| `hub refresh` and the hub's captured environment | `docs/invocation.md`, "A session's environment" | 17b73de | 2027-01-02 | PASS | New sessions saw a changed variable only after `fiber hub refresh`, for two successive values. A running session kept its old environment. On 5cfc3f3: PARTIAL. From an empty environment, the hub's PATH includes `~/.local/bin` and `command -v fiber` finds it, so commands in a session find it. `hub refresh` not driven. On 713bd9676e31: FAIL; On 3e5c10f: partly tested; platform; doctor shows blank `PATH` (#6113); refresh not driven. |
| `hub pair`, `hub token list`, `hub token revoke`; remote websocket client | `docs/invocation.md`, "Remote clients" | 713bd9676e31 | 2026-12-31 | PASS |  |
| `--hub <name>` on a terminal, several hubs, `hub.default` | `docs/invocation.md`, "Several hubs" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Hub socket client (the worked example) | `docs/user/hub-clients.md` (a script driving `run/hub`) | 713bd9676e31 | 2026-12-31 | PASS |  |
| `hub.port`, `hub.allowed_origins` | `docs/configuration.md`, "Keys" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Attention across sessions | `docs/invocation.md`, "Attention" | 713bd9676e31 | 2026-12-31 | PASS |  |

### Reporting and diagnostics

| Feature | Doc | Build | Date | Result | Notes |
|---|---|---|---|---|---|
| `fiber feedback` (#6104) and `/feedback` | `docs/user/reporting.md` | 5cfc3f3 | 2026-12-31 | PASS | The feedback issue link shows an account label as `<label>`, with no address in the link. On 713bd9676e31: PASS; On 3e5c10f: tested. |
| `fiber feedback --session <id>`, `session_not_found` | `docs/user/reporting.md`, "Diagnostics" | 713bd9676e31 | 2026-12-31 | PASS |  |
| Logs and crash reports location | `docs/user/getting-help.md` | 713bd9676e31 | 2026-12-31 | PARTIAL | round 2 (t-3271): Doctor names the log folder, newest error and its age. No panic was forced, so no crash report was seen. On 3e5c10f: partly tested |
| `diagnostics.level` and the diagnostic log contents | `docs/user/getting-help.md` | 713bd9676e31 | 2026-12-31 | PASS |  |
| Prompt-cache diagnostics (`cache.diagnostics`), cache warming (`cache.warm_idle`) | `docs/prompt-cache.md` | 713bd9676e31 | 2026-12-31 | PASS |  |
| Prompt cache hit across turns and model switch | `docs/prompt-cache.md`, "Switching model" | 5cfc3f3 | 2026-12-31 | PASS | Codex thinking-level switch (low to medium) gives no cache-rebuild notice; a model switch still warns. Hit rate not checked this round. On 713bd9676e31: PARTIAL; round 2 (t-3271): Codex cache share was 93–100% across turns. Only a thinking-level switch was tried live, not a model switch. On 3e5c10f: partly tested; cost seen; hit rate not checked. |

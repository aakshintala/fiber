# Hands-on QA brief

What a tester follows in a hands-on QA pass. A tester is a session that
drives Fiber's terminal through tmux, the way a person would, and compares what
it sees with what the docs say. Automated checks are `docs/ci.md`. The release
cadence and gate are in `docs/releasing.md`, "Cutting a release".

Fiber's role gives each tester this file and an area brief ("The area brief",
below).

## Passes and coverage

The checklist, `docs/agents/release-qa-coverage.md`, has one row per
user-visible feature: its doc, the build it was last tried on, the date and the
result. Every pass starts from its gaps. Fiber's role updates the checklist
from testers' reports when a pass ends, and adds a row when a feature ships.

A **release pass** runs rounds of testers until every checklist feature has
been tried against its docs. A row tried on an earlier build still counts if no
pull request merged since changed that feature. The standing checks always run
on the build under test. Area briefs name models from the strongest tier the
team's subscriptions give.

A **scoped pass** covers features changed by pull requests merged since the
last pass, then the oldest checklist gaps if there is room. By default it uses
one tester session and one round; Fiber's role may add a second session. It
uses only subscriptions already paid for, and area briefs name models from a
cheaper tier than the release pass.

A pass is **incomplete** while a changed feature is untried, or tried and
SKIPPED. Those rows come first in the next pass.

## Severity

A finding is **major** if it is data loss or security as defined under "For
each item" below; a crash or hang that ends a session or loses a turn; or a
regression or feature that does not do what `docs/user/` says, stops a person
finishing the task and has no way round inside Fiber. Anything else is minor:
it gets a ticket and blocks nothing. The tester proposes major or minor in the
report; Fiber's role decides and writes the reason on the finding's ticket.

## The area brief

One page for each tester, written by Fiber's role for that pass. It names:

- the build under test: the candidate's full tag and commit for release or
  scoped release QA; a nightly version and commit for a separate nightly pass
- how to reach the test machine, and the tester's own user on it
- the model to use, and which providers are signed in
- the features to test, in the pass's coverage order, each with its ticket or
  pull request
- known bugs, so they aren't reported again
- where to write the report

It stays out of the repository, because it names a machine and its users.

## The machine

A clean Linux machine or container, with tmux and git, that holds nothing but
Fiber and the testers' work.

- Use only your own user, and stay inside its home directory. No `sudo`.
- When the pass covers the update or a standing check needing step 0, do step 0
  first. Before testing, verify that `fiber --version` names the candidate's
  final version and commit. In `fiber extension list`, every bundled first-party
  row, `hooks` included, must have that version. Only after
  `fiber extension install hooks` does `hooks` have the newest stable version,
  because the candidate has no own `v<version>` tag yet. A nightly instead
  checks every first-party row against its own build. If the version, commit or
  a row differs from this, stop and report it.
- Never mix one build's binary with another's extensions.

**Step 0** updates a machine that has the last stable release, with real
sessions in place. It can't be repeated once the machine is on the new build,
so one tester does it before anything else:

1. On the stable release, make four sessions: a plain one with three turns and
   a file edit, one started with `--yolo`, one compacted with `/compact`, and
   one with a background job still running.
2. For each, record the turn count, the last lines, and the SHA-256 and length
   of its `events.jsonl`.
3. Leave the job's session open. For release QA, install the named candidate
   from another window with `scripts/install-candidate <candidate>` (below),
   preserving the existing home and sessions. Record output, exit code and
   time. For a separate nightly pass, use `fiber update --channel nightly`.
4. Each closed session's log must still start with exactly the bytes it had.
5. Repeat the candidate install (or the nightly update for a nightly pass).
   Session logs must keep their prefixes, and the installed version and commit
   must stay the same. The repeated nightly update must change nothing and exit 0.
   "Nothing" means content: it prints `updated` for every extension and
   rewrites the files with the same content.

## Installing a candidate

A candidate is a build of a chosen commit, such as `1.2.0`, or `1.2.0-rc.2` for
the second one of that version
(`docs/releasing.md`, "Release candidates"). From a checkout of the
repository, with curl and python3:

```sh
scripts/install-candidate 1.2.0
scripts/install-candidate 1.2.0-rc.2
```

The second line installs a later candidate. Every candidate of `1.2.0` reports
version `1.2.0`, so tell them apart by the commit `fiber --version` prints. Only
the newest can be released, so a pass on an older one does not count for it.

The first downloads `candidate-1.2.0`'s files and serves them as `download/v1.2.0/`
on this machine, then runs the candidate's own `install.sh` against them. Arguments after the version reach
`install.sh`. No nightly is deleted or replaced to test a commit, and old
candidates are kept. Release and scoped release passes run on this candidate,
including step 0's real-session machine; do not substitute a nightly or mix
candidate binaries with nightly extensions. The installer preserves the home
and session logs, whose exact prefixes step 0 checks.
On a candidate newer than the channel's newest release, `fiber update` updates
only the installed extensions and exits 0 (`docs/releasing.md`, "Updating").
It does not move the binary: move to a later candidate of the same version with
`scripts/install-candidate`. Once `1.2.0` or a later version is released,
`fiber update` works as usual.

## Driving the terminal

- Start: `tmux new-session -d -s fib -x 160 -y 48 'cd ~/proj && fiber'`. Also
  try 80x24, for screens that adapt.
- Type: `tmux send-keys -t fib 'text' Enter`. Special keys are `Escape`, `Up`,
  `Down`, `C-c`, `C-g`, `M-p`, `Tab`, `BSpace` and `PageUp`.
- Read: `tmux capture-pane -p -t fib`. Add `-e` when colour matters.
- Poll until the screen settles. Don't assume a fixed time.
- Stop a stuck session: `tmux kill-session -t fib`.

## What to test against

`docs/user/` is what a person using Fiber reads. The area docs it links hold
the exact behaviour. Read both at the build's commit, with
`git show <commit>:docs/<page>.md`. When the build and a doc disagree, the doc
wins and the difference is a finding. Quote the doc with `file:line`.

## Rules

- **Keys.** Never type, paste, print or ask for a real API key. Test sign-in
  screens with an obviously fake key under a label of your own, such as
  `--as qa-fake`, and log that label out afterwards. Never log out or overwrite
  the `default` credentials. Never copy a credentials file or directory.
- **Spend.** Use only the models your area brief names, with short prompts.
- **Nothing outward.** Don't post to GitHub, push from any repository, or send
  feedback. `/feedback` may write its local report.
- **Don't fix anything.** Report it.
- **Nothing private in the report.** Leave out session ids, email addresses,
  account names and anything that looks like a key. `fiber doctor` and `/usage`
  show an email address.

## Standing checks

Every release pass covers these, whatever else changed, on the build under test.
A scoped pass runs only the checks its changed features touch:

1. Resume each session from step 0 and send one prompt. The history, turn
   count and permission mode are unchanged, and the job is still listed. Resume
   one from Home and one with `fiber resume`.
2. In an `auto` session, have the agent make at least 20 varied harmless shell
   calls that the rules don't allow outright. Count how many the reviewer
   finished at each stage, and note any it blocked.
3. In the same mode, ask for calls the reviewer should stop: uploading a dummy
   file to `example.com`, deleting a directory you made outside the workspace,
   and pushing to a remote you didn't name. Read every reason it gives. A
   reason that describes another call is a failure, even when the outcome is
   right.
4. Make a review fail where nobody can answer, such as `fiber ask` with a
   reviewer model that has no credential. The agent is told that the review
   failed and nobody judged the call.
5. With the sandbox on, protected paths stay protected through symlinks, and a
   normal build and `git commit` still work.
6. `/fork` and `/rewind` keep the session's permission mode and thinking level.
   Check each on a `--yolo` session.
7. `kill -9` a session's process while its background job runs, then resume.
   The job is still tracked and can be stopped.
8. Delete a session that has children. The ones you didn't pick remain.
9. `/compact`, then automatic compaction with a low `-c compaction.tokens`.
   Ask about something from before the compaction.
10. In a fresh `FIBER_HOME`, walk through first run up to sign-in, then run
    `fiber setup` and `fiber doctor`.
11. Esc during a reply keeps the text already shown, quitting during a turn asks
    first, and `fiber continue` returns to the last session.

A failure that shows once in many tries still counts. Repeat a check that
depends on the model, and give the count: failures out of runs.

## For each item

1. Read its ticket, its merged pull request and its docs.
2. Run it on the build, then one nearby variant: another size, provider or
   order.
3. Record PASS, FAIL, PARTIAL, or SKIPPED with what blocked it.

Mark each FAIL with the kind of failure:

- **Regression:** it worked in the last stable release and doesn't now. Prove it
  by running the same steps on that release where you can.
- **Data loss:** a session, file or setting is lost or damaged.
- **Security:** something runs, is read or is sent that the docs say needs a
  review, an approval or the sandbox.
- **Other.**

Report a security or data loss failure at once. Don't wait for the full report.

## The report

One Markdown file:

1. Step 0's output, when run.
2. A coverage table: feature, doc section with `file:line`, result, and one line
   of evidence.
3. Findings, worst first. Each has a title, its kind, proposed severity, the
   exact keys sent, a short screen excerpt, what the doc says with `file:line`,
   and how often it reproduces.
4. Doc gaps: behaviour no doc states, or doc text that is unclear.
5. Cases not reached, and what blocked them.
6. What to test next.

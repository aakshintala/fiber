# Releasing and upgrading

How a Fiber version is cut and published, how a person installs it, and how
`fiber update` replaces a running install. This is what is true now, not a
plan. It is settled by
[Releasing and upgrading: how a version ships](https://github.com/aakshintala/fiber/issues/68);
that ticket's resolution holds the rationale and the rejected alternatives.

What a release must pass before it publishes is `docs/ci.md`, "Releases".
What a release measures is `docs/performance.md`.

## Versions

Fiber's version follows SemVer and lives in the `main` package's
`Cargo.toml` (`crates/main/Cargo.toml`). The first release is `1.0.0`. Its
git tag is `v1.0.0`.

From 1.0, a breaking change bumps the major number. One exception: 1.2.0
removes process extensions without a major bump, because no such extension was
known to be in use. The exception covers that release only.

`fiber --version` prints the version and the commit, such as
`fiber 0.3.0 (4f2a9c1)`. A build from source between releases reports the last
released version and its own commit. A build with no git history, such as a
source tarball or a mutation-testing copy, prints `fiber <version>`.

Stable releases are versioned by PR, starting at `1.0.0`, and follow SemVer.
Their cadence and QA gate are in "Cutting a release" below.

A nightly pre-release is built from main once a day, only when main changed
since the last nightly. Before the first release, a tree at `0.0.0` produces
`1.0.0-nightly.YYYYMMDD`. After a stable release, nightlies use the next
minor version as a pre-release: a tree at `1.0.0` produces
`1.1.0-nightly.YYYYMMDD`, and a tree at `1.3.0` produces
`1.4.0-nightly.YYYYMMDD`. Historical `0.x.y` trees other than `0.0.0` keep
their patch-plus-one nightly version. On one base version, two nightly tags
sort by their `YYYYMMDD` identifier, so the later date sorts higher under
SemVer.

## Cutting a release

A release promotes its version's newest tested candidate; it builds nothing itself:

1. A pull request adds the version's section to `CHANGELOG.md` on `main`. It
   changes nothing else. Merge it before choosing the candidate's commit.
2. Build a candidate of the version from that full commit ("Release
   candidates" below), then complete its install smoke and the required
   hands-on QA on those files. When testing finds something to fix, merge the
   fix, correct the changelog section if it needs it, and build a later
   candidate of the same version.
3. The release pull request sets that version in `Cargo.toml` and names the
   newest candidate's full commit. Merging it publishes the candidate's files
   unchanged under `v<version>`, with the merge's changelog section as notes.

So the selected commit holds the section its binaries report. Stable preflight
checks that it does (`docs/ci.md`, "Releases"). Every stable release, including
the daily phase and urgent fixes, requires a candidate. A version may
have several; only the newest published one can be released. Public numbers may
still skip, when a version is given up after its candidates.

Fiber's role gives the go for a minor or patch release, and the chief ratifies
it. The owner gives the go for a major version.

A release ticket gets a merge hold as soon as it is filed, before it starts:
`yard ticket hold <ticket> --merge-only --why "waiting for the release go"`.
Its jobs, checks and reviews still run. Fiber's role clears the hold with
`yard ticket hold <ticket> --merge-only --clear`, only after the go is given,
because yard merges a passing ticket by itself and that merge publishes the
release.

The go/no-go for a stable release requires a passing install smoke on that
candidate (`docs/ci.md`, "Candidate runs"). Stable preflight enforces it.
It also requires hands-on QA on the candidate, as follows:

- Except in the daily phase and for an urgent fix below, a stable release may
  go out as soon as its candidate has a complete release pass on its named
  commit and no major is open. It does not wait for a weekly slot or for a clean
  weekly scoped pass.
- After four consecutive weekly scoped passes that are complete and find no
  major, the daily phase begins: any candidate that passes a scoped pass on what
  changed may be promoted, as often as daily. The scoped pass replaces the
  release pass as the only hands-on QA pass required.
- Except for an urgent fix below, an incomplete pass is not clean: an
  incomplete release pass permits no release, and an incomplete week does not
  count toward the four. A major or an incomplete week resets the count.
- An open major blocks release until its fix is in the named commit and the
  failing steps pass there.
- An urgent fix for a security hole or data loss in the last stable release
  does not wait for a release pass or a scoped pass. Release it from
  the first published candidate containing the fix, with CI and the install smoke
  passing on that build, the failing steps passing, a try of each feature the
  fix touches, and the standing checks. An open major still blocks it. An urgent
  fix counts neither for nor against the four weeks; the go and release pull
  request remain required. The release's `CHANGELOG.md` section opens with one
  plain sentence saying it also carries other changes since the last stable
  release, not all of them tried by hand.

`docs/agents/release-qa.md` defines the passes, their coverage and a major.
The go and release pull request above remain required; promotion is not
automatic.

The release pull request sets the version. It also names the source with a
full commit SHA in `[package.metadata.release] commit` in
`crates/main/Cargo.toml`. It may correct the version's `CHANGELOG.md` section,
but the section itself is already on `main` (see "Cutting a release"). The
selected commit supplies the binaries, tests, docs archive, extensions archive
and benchmarks. The release tag points at that commit, and `fiber --version`
reports it. The changelog section describes changes through the selected
commit only.

Stable preflight requires the newest published candidate of the version: a
published pre-release whose tag points at the named commit and whose own
install smoke passed. Naming an older candidate's commit is refused with a
message that says so. A nightly or another candidate of that commit cannot
qualify it. The newest is the highest build number that any tag or published
release carries; if its tag or its release is missing, promotion refuses
rather than use an older one. The
page links the publishing attempt; a later smoke-only rerun of that same run
can clear an earlier failure. No equal or higher stable release may already
exist. It also requires the selected SHA to exist, to be an ancestor of the
release merge, and to have the same `.github/workflows/` tree as that merge.
The selected commit's `CHANGELOG.md` must hold a non-empty section for the
version, since its binaries report it (`docs/ci.md`, "Releases").

Do not merge between choosing the release commit and publishing. In particular,
a change to `.github/workflows/` makes that candidate ineligible. A workflow fix
requires a later commit and a later candidate of the version.

On every push to `main`, an existing `v<version>` tag makes stable preflight a
no-op, so ordinary pushes do not retry an already-published release. Otherwise
the workflow acquires that candidate's files and compares every byte with the
SHA-256 digests retained by its publishing run. Missing, expired or unverifiable
digests, or changed, missing or extra files, refuse: build a later candidate of
the version. Page sidecars alone cannot
qualify files. The digests are retained for 90 days; do not leave promotion past
that deadline. The candidate's page and tag stay after promotion.

Stable publication repeats qualification and version ordering immediately
before publishing, and redownloads the current candidate files against the
retained digests. It also checks current advisories and Linux x86_64 benchmarks
on the selected source and candidate files. No stable job rebuilds or signs
Fiber. A failed promotion leaves stable unpublished and removes only the draft
it created; retry the same candidate only while it remains eligible and its
files and retained digests still match. Nobody creates a version tag by hand.

After a stable release, the release workflow reads the Linux x86_64
benchmark report from its own run and writes a patch that lowers the ceilings
of `measured` rows as `docs/performance.md`, "When a budget is exceeded",
states. It uploads the patch as an
artifact and lists the changes in its job summary; a person opens the pull
request that applies it. If the report is missing, it logs the absence and
leaves every ceiling unchanged.

### Nightly pre-releases

The nightly job runs on a daily schedule, and on a manual dispatch of
`release.yml` from `main` (`gh workflow run release.yml`) under the same check:
its preflight computes the next nightly
version from the `main` package's `Cargo.toml` and skips every later job when
main is unchanged since the newest nightly tag or when that version's tag
already exists, so a second nightly the same day, scheduled after a manual
one, skips. A nightly is published as a
GitHub pre-release, so `releases/latest` and the stable channel never see
it. The draft is created with `--prerelease` and published last, with the
same rule as a stable release: publishing is what creates the tag, so a
run that fails before it leaves no tag and no Release. The install smoke runs
after the publish and never undoes it (`docs/ci.md`, "The nightly install
smoke"). A nightly ships the same three
target archives plus the docs, extensions and installer assets, through the
same gate and the same signing. A job downstream of `macos-sign` states its
needs' results explicitly, because the stable jobs are skipped on a nightly.
A nightly writes no `CHANGELOG.md` section
and requires none; its notes are the `git log` range since the previous
stable tag. Nightly benchmark jobs run the same Linux x86_64, Linux arm64 and
macOS arm64 measurements as stable releases, but report every result without
gating or lowering ceilings. Stable releases alone write the lowering patch
because they key off `CHANGELOG.md` sections and version bumps that nightlies
never write. A pull request applies the patch outside the workflow. There is
no fallback that publishes from the last green commit.

A red nightly is any failed nightly-path run: the scheduled `0 5 * * *` run or a manual dispatch under the same check, except `rehearse=true` dispatches, which run only the `rehearsal` job, and `site_only=true` dispatches, which run at most the `nightly-site` job. Preflight counts: the decide step fails the run when the tag listing fails, before `nightly-needed` is ever `publish`. Stable pushes are never a red nightly. A red nightly pauses no merges: it is a red `main` bug, and its fix pull request merges as soon as it is green and reviewed (`docs/workflow.md`, "Merging"). A failed install smoke is a red nightly of this kind: the nightly it checked stays published. The dedicated fix lane (aakshintala/switchyard#1261) takes the failure.

A green rerun that skipped the failed scope proves nothing: after a post-publish failure the next run recomputes preflight, finds the already-published tag, decides `skip`, and every later nightly job skips, so the run goes green without re-executing anything. A published nightly is never deleted, so that day's tag stays and that day's nightly is not re-run. The failed scope runs again in the first nightly on a later day after `main` has advanced past the newest nightly tag's commit: that nightly has a new version and no tag, so preflight decides `publish` and every job runs. While `main` is still at that commit, nightlies skip. To test a chosen commit sooner, or when `main` has not advanced, build a candidate of it (below); a candidate goes through the build, release gate, signing and install smoke. A failure before the publish leaves no tag, so a new dispatch from `main` (`gh workflow run release.yml --ref main`) runs everything again.

### Release candidates

A candidate is a build of a chosen commit for testing, made whenever it is
needed. It leaves the nightlies alone. Start one from `main`:

```sh
gh workflow run release.yml --ref main -f candidate_commit=<full commit id> -f candidate_version=1.2.0
```

The run publishes a GitHub pre-release tagged `candidate-1.2.0` at that
commit, the version's first candidate. For a later one, add its build number,
2 or higher:

```sh
gh workflow run release.yml --ref main -f candidate_commit=<full commit id> -f candidate_version=1.2.0 -f candidate_build=2
```

That one is tagged `candidate-1.2.0-rc.2`. Every stamped file, bundled
extension and signed binary carries the final version `1.2.0`, never the
candidate tag or build number. `fiber --version` prints that version and the
commit, and the run's summary names the tag and full commit.

The run refuses, before anything builds, when:

- the commit or the version is missing, or `rehearse` is set
- it was not dispatched from `main`
- the commit is not a full 40-character id, is absent, or is not on `main`
- the commit's `.github/workflows/` tree differs from `main`'s
- the version is not three dot-separated numbers without leading zeros
- the build number is given and is not 2 or higher
- the version's stable release already exists, or the candidate's own tag or
  Release does, including a draft visible to the workflow token
- the version is not above the newest stable release and every other version
  that has a candidate
- the build number is given for a version with no first candidate, or is not
  above every candidate of that version, drafts included
- the tag or release listing fails

A candidate goes through the same build, release gate, signing and install
smoke as a nightly (`docs/ci.md`, "Candidate runs"). It is published draft
first, and publishing refuses a tag or Release of its name that already exists,
so no published nightly, candidate or tag is ever deleted or replaced. A run
that fails before it publishes leaves no tag, so its build number can be reused.
The publish job saves SHA-256 digests of every uploaded file in a workflow
artifact named for the full candidate tag, such as `candidate-1.2.0-rc.2`,
retained for 90 days, before publishing.
A published candidate tag is never built again or replaced. A published
candidate whose smoke fails stays published, and stable preflight does not
accept it; the fix goes into a later candidate of the same version.
Its release page links the run that built it. Old candidates are kept.

The stable channel, the nightly channel and the nightly's skip check ignore
candidates. A tester installs one with `scripts/install-candidate`
(`docs/agents/release-qa.md`, "Installing a candidate"); `install.sh` and
`fiber update` take no candidate version.

### Rehearsing the publish path

A rehearsal dispatch (`gh workflow run release.yml --ref main -f rehearse=true`)
runs only the `rehearsal` job. `docs/ci.md`, "Releases", has what it proves
and what it leaves out.

### The changelog

`CHANGELOG.md` is public product copy. Each version's section describes what a
person can observe, under the headings Breaking changes, New features,
Improvements, Bug fixes and Security, omitting any that are empty. An urgent
fix may also open with the sentence required in "Cutting a release". Each entry
names the change in a few words, then says what it does. Entries carry no
pull request or issue numbers, commit hashes or contributor names, and nothing
without a user-facing outcome, such as CI, tests or refactoring.

A model drafts the section from the diff since the previous tag, with the
commit log as background only, because commit messages go stale and the diff
does not. The person cutting the release checks that every entry traces to the
diff before the pull request merges.

## What a release publishes

One archive per target, each with a checksum file beside it:

| Target | Archive |
|---|---|
| macOS arm64 | `fiber-aarch64-apple-darwin.tar.gz` |
| Linux x86_64 | `fiber-x86_64-unknown-linux-musl.tar.gz` |
| Linux arm64 | `fiber-aarch64-unknown-linux-musl.tar.gz` |

Each archive holds both the `fiber` and `fiber-keeper` binaries and
`THIRD-PARTY-NOTICES`, the notices file `docs/dependencies.md` requires. Both
binaries are shipped stripped. `Cargo.toml` sets `strip = "symbols"` in
`[profile.release]`, so `scripts/release-size` measures their shipped sizes.
Both Linux musl release binaries are position-independent executables (PIE),
so address-space layout randomisation remains enabled. For arm64, the build
uses `musl-gcc` with `-C link-self-contained=no` and `-static-pie`, so the
system musl toolchain supplies `rcrt1.o`, the self-relocating start file a
static PIE needs. The target linker and flags are in `.cargo/config.toml`,
shared by release, nightly and the arm64 CI check. The binaries are statically
linked against musl, so one file runs on any Linux distribution, including
Alpine and ones with an older glibc. Panic reports still contain the message,
thread name and backtrace described in `docs/code-quality.md`, "What a panic
leaves", but stripping removes symbol names from backtrace frames, which
carry addresses without function names. The binaries are installed beside
each other; the running `fiber` resolves its keeper from that directory. The
template is the root `about.hbs` and the licence config is the root
`about.toml`. Each checksum file is named after its archive with `.sha256`
added. Each checksum file holds the archive's SHA-256 as 64 hex digits,
optionally followed by whitespace and the archive's name, as `sha256sum`
writes it. The release also carries `install.sh`.

The release also carries `fiber-docs.tar.gz` and its checksum file: the
repository's `docs/` tree at the release tag, without the documents about
developing Fiber itself (`docs/agents/` and `docs/workflow.md`). The archive
includes the built-in skills, `docs/skills/<name>/SKILL.md`
(`docs/system-prompt.md`, "Skills"). It is the same for every target.
Nothing in the binary embeds documentation.

The release also carries `fiber-extensions.tar.gz` and its checksum file:
every first-party extension at the release tag: every directory under
`providers/` and `extensions/` at the release tag. It is the same for every target. Nothing
in the binary embeds an extension (`docs/extensions.md`, "A fresh install").
The run fails when the packed set is empty or two top-level names collide.
At its top level the archive has one directory per extension, named as it is
installed under `extensions/` in Fiber home (`docs/extensions.md`, "Names"),
with no install record. The docs archive holds the contents of `docs/` at its
top level. The docs and extensions archives are plain ustar
(`tar --format=ustar`), holding only files, directories and relative symlinks
that stay inside their directory.

Archive names carry no version, so
`https://github.com/aakshintala/fiber/releases/latest/download/<archive>`
always fetches the newest.

Each target is built on its own GitHub runner, never cross-compiled.

The Linux binaries use musl's allocator, since Fiber uses the system allocator
(`docs/dependencies.md`). Their static-linking guarantee is described in
"What a release publishes" above. CI's release-profile job builds the Linux
x86_64 musl target, so the budgets in `docs/performance.md` measure the binary
that ships.

## Signing

Both macOS binaries are signed with the owner's Developer ID Application
certificate, with the hardened runtime and a secure timestamp. The release
workflow uploads a zip containing both to Apple's notary service and waits
for the automated scan to pass. A bare binary cannot carry the notarisation ticket
inside it, so when a copy downloaded through a browser first runs, Gatekeeper
checks the ticket online. A copy fetched by `curl`, `install.sh` or
`fiber update` is never checked by Gatekeeper.

The certificate, its password, and the App Store Connect API key's ID, issuer
and private key are five secrets in the repository's `release` environment,
which only the release workflow can read. The certificate expires after five
years and is renewed by replacing the secrets.

The Linux binaries are not signed.

Every archive's integrity check is its SHA-256 file. It catches a corrupted or
truncated download. It does not protect against someone who controls the
repository, and neither would a signature made by that repository's own
release workflow. Extensions are not signed either (`docs/extensions.md`).

## Installing

```sh
curl -fsSL https://github.com/aakshintala/fiber/releases/latest/download/install.sh | sh
```

`install.sh` is POSIX `sh`. It:

1. detects the operating system and CPU, and stops on any combination that is
   not released
2. downloads the archive and its checksum file
3. checks the SHA-256 before moving anything into place
4. extracts and validates both binaries beside their destination, then
   renames `fiber-keeper` first and `fiber` last. The pair is not an atomic
   filesystem operation.
5. installs to the directory the person picks, offered as
   `$FIBER_INSTALL_DIR`, or `~/.local/bin` if that is unset. The question
   says that Return accepts the offered directory; `y`, `Y`, `yes` and end of
   input accept it too. A typed `~` or `~/...` means under `$HOME`. Any other
   answer that is not a full path creates nothing and is asked again. A
   directory
   already on `PATH` needs no change. Otherwise, for `zsh`, `bash` or
   `fish`, `--path` appends one line to the login shell's startup file
   (`~/.zshrc`, `~/.bashrc`, or `fish_add_path` in
   `~/.config/fish/config.fish`) unless the line is already there, without
   asking, while `--no-path` leaves `PATH` alone with a warning naming the
   directory. With the option unset and a terminal, it asks whether to add
   the directory: yes appends the line, and no prints the line to add.
   Without a terminal and without `--path`, it asks nothing and leaves
   `PATH` alone with a warning. For another shell, it prints the directory
   to add instead.
6. runs the binary it installed, once, with the internal install step,
   passing the version. That step downloads the same release's docs and
   extensions archives, checks each SHA-256, and puts `docs/` and each
   first-party extension in place in Fiber home by extracting beside and
   renaming, as `fiber update` does. It takes the extensions lock, and records
   each extension at the release's version and the commit the binary was built
   from. A session that starts meanwhile loads the old or the new extensions
   (`docs/extensions.md`, "Installing").
7. runs `fiber setup` (`docs/invocation.md`, "Commands and flags"), which asks the
   rest: providers, import, default model, completions and the hub.

The script reads its questions from `/dev/tty`, so they work under
`curl | sh`. Its flags answer them, after `sh -s --`:

```sh
curl -fsSL .../install.sh | sh -s -- --dir ~/bin --no-path -- --provider openrouter --no-hub
```

`--dir <path>` picks the directory, `--path` and `--no-path` answer the `PATH`
question, and `--no-setup` skips step 7. Everything after a second `--` goes
to `fiber setup` unchanged. Without a terminal the script asks nothing: it
installs to the default directory, leaves `PATH` alone with a warning, and
runs `fiber setup` without a terminal, which does only what its flags say.

The binary unpacks the archives itself and refuses any entry that is not a
file, a directory or a relative symlink inside its directory.

The script is `install.sh` in the repository's `scripts/` directory. It reads only
`FIBER_INSTALL_DIR`, `FIBER_VERSION`, `FIBER_CHANNEL` and an optional `GITHUB_TOKEN`
(see the nightly channel below); the binary reads `FIBER_HOME`.

`FIBER_VERSION=1.0.0` installs that version instead of the newest, with that
version's docs and first-party extensions. Rolling back is installing an older
version this way.

`fiber update` and `install.sh` follow a channel setting, stable by default.
`install.sh` takes `--channel stable|nightly`, or `FIBER_CHANNEL` when the
flag is absent; an empty `FIBER_CHANNEL` means stable, and the flag beats the
environment either way. An explicit `FIBER_VERSION` wins over the channel and
the channel is ignored. A nightly-form `FIBER_VERSION` stays refused by the
version check above: pinning a single nightly is out of scope. The stable
channel installs from `latest/download` exactly as above, which excludes
pre-releases by GitHub's own rule, so stable ignores nightlies with no
further code. The nightly channel installs the newest nightly: GitHub's
`releases/latest` skips pre-releases, so the nightly channel reads the
release list instead, `https://api.github.com/repos/aakshintala/fiber/releases?per_page=100`,
and picks the newest entry whose tag matches `v<N>-nightly.YYYYMMDD` with
`"prerelease": true` and `"draft": false`, installing from that tag's
`download/<tag>/` URLs. The list is a GitHub API call and so is held to the
API's limit of 60 requests an hour for each address. When `GITHUB_TOKEN` is set
and nonempty, `install.sh` sends it with that one request as
`Authorization: Bearer <token>`, which raises the limit. The header goes to curl
on stdin, so the token is in no process's argv. No other `install.sh` request
carries it, and neither does the test-only `--base-url` list. Unset or empty,
the request goes without the header. The `nightly-install-smoke` job in
`release.yml` sets `GITHUB_TOKEN` to the workflow's token for its install step
only. A failed list fetch fails the install naming the URL, and no matching
nightly fails naming the channel.

Running `install.sh` again reinstalls the first-party extensions, including
one a person removed. `fiber update` never does: it updates only what is
installed.

`install.sh` does not stop or restart a running hub. A hub that was running
keeps its old version until it stops. A terminal launched after the install,
on the new build, connects to that hub and shows the `hub_version` notice
(`docs/tui.md`, "Notices"). A terminal already open on the old build, or any
terminal after reinstalling the same release, matches the hub and shows no
notice. `fiber stop` ends the hub, and the next launch starts the new one. Only
`fiber update` restarts the hub (see "Updating").

There is no Homebrew formula and no `cargo install`.

## Updating

`fiber update` updates the binary and every installed extension together
(`docs/extensions.md`, "Staying current"). It changes only the binary and
`extensions/` and `docs/` in Fiber home, and never touches configuration,
credentials, sessions, rules, approvals, pinned copies or extension data
(`docs/state.md`).

If the stable channel has no release yet, `fiber update` reports: "The stable
channel has no release yet. Run `fiber update --channel nightly`."

It:

1. finds the newest version on its channel: on stable by requesting
   `https://github.com/aakshintala/fiber/releases/latest` and reading the tag
   from the redirect, which is not a GitHub API call and so is not held to the
   API's limit of 60 requests an hour for each address; on nightly from the
   release list instead, whose match rule and limit are the channel's own,
   shared with `install.sh` ("Installing" above)
2. An update happens when the selected release's tag differs from the running one's, or when the tags match but the release was built from a different commit. It picks the archive for the running binary's operating system and architecture from the table in "What a release publishes": a Linux build takes that architecture's musl archive, whatever libc it was built against. A platform the table does not list stops before any download, with an error naming the platform and the published targets. It downloads that archive and its checksum file into the directory that holds the binary, checks the SHA-256 and extracts the binary there, and downloads and checks the same release's docs and extensions archives
3. stages each installed extension in a fresh directory (`docs/state.md`,
   "What each part holds"): a first-party one from the extensions archive,
   and any other at its newest version whose manifest accepts the Fiber
   version being installed. A first-party extension is a top-level directory
   of the extensions archive whose manifest names
   `github.com/aakshintala/fiber/extensions/<dir>` or
   `github.com/aakshintala/fiber/providers/<dir>` for that directory, so a
   release can add one without the running binary knowing its name; the
   update still stages only installed extensions
4. renames the staged extensions into place, then the docs, then the binary

Every download and check finishes before the first rename, so a failure up to
that point changes nothing. In a terminal, `fiber update` shows the version
change and the extension summary `docs/extensions.md` describes, and asks once
before step 4. Without a terminal it goes ahead.

If the running version is already the newest, the extensions are updated,
and the docs are installed if `docs/` is missing from Fiber home. Fiber
installs or replaces `fiber-keeper` whenever the release archive carries
one. `fiber update` never installs an older version.

A candidate newer than the channel's newest release has no published release
("Release candidates"). There `fiber update` leaves `fiber`, `fiber-keeper`
and `docs/` as they are, downloads no release archive, and does not restart the
hub. It updates installed extensions as `fiber extension update` does on a
candidate (`docs/extensions.md`, "Versions"), says that this version is
not published so only extensions were updated, and exits 0. An extension
update that fails still fails the command. Once the channel publishes a newer
release, or this version itself, the update runs the steps above.

`fiber update` also installs or replaces `fiber-keeper` whenever the release
archive carries one.

The binary it replaces is the one that is running. If Fiber cannot write to
that binary's directory, such as `/usr/local/bin` owned by root, it stops with
an error naming the directory. It never asks for elevated privileges.

After step 4, if the hub is running, `fiber update` restarts it: through
its login service when it is installed (`launchctl kickstart` on macOS,
`systemctl --user restart` on Linux), and otherwise by sending it `stop`, after
which the next client starts a new one. Clients reconnect with backoff, and
no session stops (`docs/invocation.md`, "The hub").

Nothing checks for a new version on its own. An idle Fiber does no work.

`fiber update` takes `--channel stable|nightly`, or `FIBER_CHANNEL` when the
flag is absent; an empty or unset `FIBER_CHANNEL` means stable, and the flag
beats the environment. An invalid channel is a usage error naming it.
`upgrade` runs the same command with the same flag. The stable channel finds
the newest version through `releases/latest` as above; the nightly channel
reads the release list instead and updates from its nightlies, because
GitHub's `releases/latest` skips pre-releases. The list, its match rule,
its API limit and its failure modes are the channel's own, shared with
`install.sh` ("Installing" above).

### How `fiber update` replaces the binary

The new binary is renamed over the old one, never written into it. Writing in
place is refused on Linux with `Text file busy`, and on macOS it gets every
later launch from that file killed. After a rename, a running Fiber keeps the
file it started from until it exits
([research/binary-replacement](../research/binary-replacement/README.md)).

A running Fiber sometimes starts another: the terminal starts the hub, the
hub starts sessions, and a session starts a delegate. Fiber records its own path when it starts and
always starts that path. After an upgrade, the new process runs the new
binary. Asking the operating system for the running binary's path instead
would fail on Linux, where the path then reads `fiber (deleted)`.

A parent and child on different versions read each other only when they can
read each other's `schema_version` (`docs/invocation.md`), so a breaking
difference is a clear error, not a misread stream.

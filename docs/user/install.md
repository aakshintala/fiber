# Installing Fiber

Install with the script from the newest release:

```sh
curl -fsSL https://github.com/aakshintala/fiber/releases/latest/download/install.sh | sh
```

Don't start or resume a session while the installer runs. Wait for it to finish first.

Install options and their effects are described in [Installing](../releasing.md#installing). `--dir <path>` chooses the install directory. `--no-setup` skips `fiber setup`.

To pass options to `fiber setup`, use `sh -s --` followed by `--` and the setup options:

```sh
curl -fsSL https://github.com/aakshintala/fiber/releases/latest/download/install.sh | sh -s -- -- --provider openrouter --no-hub
```

The installer forwards everything after the second `--` unchanged.

Pick a version by putting `FIBER_VERSION` in front of `sh`:

```sh
curl -fsSL https://github.com/aakshintala/fiber/releases/latest/download/install.sh | FIBER_VERSION=1.0.0 sh
```

Rolling back is installing an older version the same way. There is no Homebrew formula and no `cargo install`. `fiber setup` is re-runnable at any time: run it again to change any answer, and already-finished steps stay finished.

The installer does not stop or restart a running hub. The hub keeps running the build it started with until `fiber stop`; the next launch starts the new one. `fiber update` restarts the hub ([Installing](../releasing.md#installing)).

`fiber setup` asks for your default model from the providers you are signed in to. It lists each provider's recommended models, then `Other… (type to filter)`. A provider that recommends nothing lists all its models, with no `Other…` row. Answer with a number or a model name; answering `Other…` lists every model, and typing part of a name lists the models that match. A provider you are not signed in to adds nothing to the list. The login prompt that asks which model reviews a provider's calls works the same way (see [Logging in](../model-routing.md#logging-in)).

The installer's setup skips its providers step when there is no terminal and no `--provider` flag, or when no provider is installed. Under `curl | sh` from an interactive terminal the installer reopens the terminal for setup, so the step asks which providers to sign in to instead of skipping. A `--provider` flag logs that provider in whether or not there is a terminal. The skip prints `skipped providers: run fiber login`, even on a machine already signed in, because the skip does not check for credentials. To sign in later, run `fiber login` in a terminal ([Logging in](login.md)).

To install with no terminal at all, run the installer in a session that has none, such as a remote command run over `ssh` without `-t`, or a CI step. Such a process has no `/dev/tty`, so setup asks nothing and skips the providers step unless `--provider` is given:

```sh
ssh build-host 'curl -fsSL https://github.com/aakshintala/fiber/releases/latest/download/install.sh | sh -s -- -- --no-hub'
```

Here setup prints the providers skip line, and each step that has a flag answers it.

The script follows a channel setting, stable by default: `--channel nightly`
or `FIBER_CHANNEL=nightly` installs the newest nightly pre-release instead.
An explicit `FIBER_VERSION` wins over the channel. What each channel reads
is [Installing](../releasing.md).

The nightly channel reads GitHub's release list, which allows 60 requests an hour
for each address. If you set `GITHUB_TOKEN`, `install.sh` sends it as a Bearer
token with that one request to raise the limit. No other request carries it,
and the token is not placed on any command line.

## Updating

`fiber update` updates the binary and every installed extension together, and nothing else: never configuration, credentials, sessions, rules, approvals, pinned copies or extension data. How it stages every download before the first rename, and what it does when the hub is running, is [Updating](../releasing.md).

Don't start or resume a session while `fiber update` runs. Wait for it to finish first.

For each extension it installs from a published release, `fiber update` prints `fiber: updated <name>`, even when that extension's files did not change. The line does not mean a change was made. This is a known code bug, not yet filed as an issue. On a release candidate newer than the channel's newest release, it updates only the extensions and prints `fiber: installed <full name>` for each one ([Updating](../releasing.md)).

`fiber upgrade` runs the same command. If the running version is already the newest, `fiber update` still updates the extensions, installs `docs/` when Fiber home lacks it, and installs or replaces `fiber-keeper` when the release archive carries one ([Updating](../releasing.md)). It never installs an older version. Nothing checks for a new version on its own.

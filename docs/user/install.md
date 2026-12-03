# Installing Fiber

> **Draft.** The install and update flow is still being built ([#412](https://github.com/aakshintala/fiber/issues/412), [#408](https://github.com/aakshintala/fiber/issues/408), and the nightly ticket). This page describes what is true now; anything here can change before the friends release.

Install with the script from the newest release:

```sh
curl -fsSL https://github.com/aakshintala/fiber/releases/latest/download/install.sh | sh
```

Install options and their effects are described in [Installing](../releasing.md#installing). `--dir <path>` chooses the install directory. `--no-setup` skips `fiber setup`.

To pass options to `fiber setup`, use `sh -s --` followed by `--` and the setup options:

```sh
curl -fsSL https://github.com/aakshintala/fiber/releases/latest/download/install.sh | sh -s -- -- --provider openrouter --no-hub
```

The installer forwards everything after the second `--` unchanged.

Pick a version by putting `FIBER_VERSION` in front of `sh`:

```sh
curl -fsSL https://github.com/aakshintala/fiber/releases/latest/download/install.sh | FIBER_VERSION=0.3.0 sh
```

Rolling back is installing an older version the same way. There is no Homebrew formula and no `cargo install`. `fiber setup` is re-runnable at any time: run it again to change any answer, and already-finished steps stay finished.

The script follows a channel setting, stable by default: `--channel nightly`
or `FIBER_CHANNEL=nightly` installs the newest nightly pre-release instead.
An explicit `FIBER_VERSION` wins over the channel. What each channel reads
is [Installing](../releasing.md).

## Updating

`fiber update` updates the binary and every installed extension together, and nothing else: never configuration, credentials, sessions, rules, approvals, pinned copies or extension data. How it stages every download before the first rename, and what it does when the hub is running, is [Updating](../releasing.md).

If the running version is already the newest, only the extensions are updated. `fiber update` never installs an older version. Nothing checks for a new version on its own.

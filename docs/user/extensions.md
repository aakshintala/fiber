# Extensions

Use `fiber extension` commands to install, remove and manage extensions. An extension can add tools, providers, hooks and other features. See the [extension overview](../extensions.md) for how extensions work.

## Install an extension

Run `fiber extension install <name>` to install an extension and its dependencies. A terminal install shows a summary and asks before it continues. Fiber prints `installed <name>` for each extension it installs. Add `--project` to install only for the current project.

`--project` also turns the extension's non-provider parts off everywhere else, for an extension it installs for the first time. A later plain `fiber extension install <name>` does not turn them back on. To enable them everywhere, run `fiber config set extensions."<name>".enabled true`. A provider's data and discovery do not follow that key: they depend on credential presence, so a project-installed provider with credentials stays discoverable in other projects.

See [installing extensions](../extensions.md#installing) and [extension commands](../invocation.md#commands-and-flags) for the full rules.

## Remove an extension

Run `fiber extension remove <name>` to remove an extension. Fiber also removes dependencies that no other extension uses and their data. If you answer no at the question, Fiber prints `nothing was removed.` and exits 1, unlike `fiber sessions delete`, which exits 0 (see [deleting a session](../invocation.md#deleting-and-pruning)).

See [removing extensions](../extensions.md#installing) for what removal deletes and [extension commands](../invocation.md#commands-and-flags) for the full command reference.

## The model picker with no provider installed

With no provider extension installed, the model picker has no models and shows `No models. Install a provider: fiber extension install <name>.` Choose a provider row in the picker to install it, or run that command. See [the model picker](../tui.md#swapped-views) and [installing a provider](../model-routing.md#logging-in).

## Export a transcript

`/export [path]` writes the session's transcript as Markdown. Without a path it writes `<session id>.md` in the workspace. It never overwrites: if the path already exists, it writes nothing and reports `already exists; nothing was written`. Give a new path to export again.

## See the first-party extensions

Run `fiber extension list` to see installed extension names, versions and commits. Every fresh install includes these first-party extensions:

- provider extensions: `anthropic`, `openai`, `gemini`, `codex`, `openrouter`, `opencode`, `databricks`, `muse`, `bedrock` and `vertex`
- other extensions: `hooks`, `init`, `memory`, `export` and `codemode`

The `codemode` extension adds a tool named `codemode`. The tool runs Lua scripts that call other tools and print selected output.

See [extension names](../extensions.md#names), [a fresh install](../extensions.md#a-fresh-install) and [Code mode](../extensions.md#code-mode) for the full details.

## Turn off an extension

To keep an extension installed but stop its non-provider parts from loading, set `extensions."<name>".enabled` to `false`. Provider data and discovery ignore this key; credential presence controls them. For a mixed extension, `false` also stops its init, commands and hooks.

Use `/tools` to switch off one tool without turning off the rest of the extension. The view has separate switches for this project and everywhere. A change takes effect on reload. Switching an MCP server's tool off everywhere does not add the server to other projects (`docs/mcp.md`, "Servers, their state and the per-server commands"). Use `fiber extension remove <name>` to uninstall the extension. Use `fiber logout <provider>` to remove a provider's stored credential. Logout leaves the extension and model cache installed. Removing the last credential switches the provider off unless another source supplies one.

See [extension settings](../configuration.md#extension-settings), [provider credentials](../model-routing.md#credentials), [extension tools](#see-and-switch-extension-tools) and [extension commands](../invocation.md#commands-and-flags) for the full rules.

## See and switch extension tools

An extension can register tools for the model to call. Open `/tools` in the terminal to list declared tools by source. The view shows each tool's state and approximate size. Use the project or everywhere switch to turn an extension tool on or off. The view tells you the cache rebuild cost on reload.

See [seeing the tools](../tools.md#seeing-the-tools) and the [tools view](../tui.md#swapped-views) for the full details.

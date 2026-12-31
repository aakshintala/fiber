# Configuration

Set a default model, choose a reviewer model, or save settings for one project. Run `fiber config get <key>` to see the value Fiber uses.

## Choose a model for new sessions

Set `model` to the provider and model you want Fiber to use for new sessions:

```sh
fiber config set model openai/gpt-5.6
```

Without a scope flag, Fiber writes to the global configuration file. See [configuration keys](../configuration.md#keys) for the setting. See [model selection](../model-routing.md) for how Fiber chooses a model.

## Choose a reviewer model

When you sign in at the terminal, Fiber asks which model should review that provider's calls. Fiber saves your choice for that provider. Set `reviewer.model` to override this choice. Its value takes precedence over the provider's saved pick, then the package default.

```sh
fiber config set reviewer.model <provider/model>
```

See [reviewer configuration](../configuration.md#keys) and [how the reviewer works](../permissions.md#the-reviewer).

## Turn the reviewer off

`reviewer.enabled` is a person-only setting. Set it globally, not in a project or repository configuration:

```sh
fiber config set reviewer.enabled false
```

For one run, use `fiber --yolo` or `fiber ask --yolo`. Either flag is shorthand for `-c reviewer.enabled=false`. See [Permissions](permissions.md).

## Set a value for one project

Use `--project` to set a value for one project. This command sets its default model:

```sh
fiber config set --project model openai/gpt-5.6
```

To set a repository value instead, use `--repo`:

```sh
fiber config set --repo model openai/gpt-5.6
```

A repository can set only keys that allow repository settings. See [configuration keys and scopes](../configuration.md#keys) for the allowed keys.

## Check which value Fiber uses

Run `fiber config get model` to print its effective value and source layer. Higher configuration layers override lower ones, key by key:

1. built-in defaults
2. global configuration
3. repository configuration
4. per-project configuration
5. per-run `-c key=value` on the command line

See [configuration layers](../configuration.md#layers) for how values combine.

## Set a value for one run

Pass `-c key=value` to `fiber` or `fiber ask` to override one setting without
changing a configuration file. Fiber stores the accepted setting text in the
session log and restores it when the session resumes. Explicit `-c` values on
`fiber ask --resume` apply after the saved values.

The session log stores `-c` values as plain text. Do not put a password, key,
or other secret in an override. Use [credential storage](../configuration.md#secrets)
instead.

## Switch tools off

Set `tools_default` globally or for a project to turn off built-in tools:

```sh
fiber config set tools_default off
fiber config set --project tools_default off
```

For one run, pass `-c tools_default=off`. To keep shell while the other
built-ins are off, also set `tools."shell".mode` to `on`. A tool's own mode
wins over `tools_default` even across layers; a global shell mode of `on`
survives a run's `tools_default=off`. Repository configuration cannot set
either key. Extension and MCP tools have their own switches; see
[tool modes](../configuration.md#keys).

To hide a tool from the model but let a `codemode` script call it, set its
mode to `script_only`, for one tool or for every built-in ("code mode only"):

```sh
fiber config set tools.web_fetch.mode script_only
fiber -c tools_default=script_only
```

The model is told the script-only names, and a script reads a tool's
description and schema with `host.tool_info`. With `codemode` off, the model
cannot reach script-only tools, and Fiber says so. See
[tool modes](../tools.md#which-tools-the-model-sees).

For the smallest first request, switch off the built-ins and the `codemode`
and `memory` extensions, and supply a short nonempty `SYSTEM.md` to replace
Fiber's default system text:

```sh
fiber -c tools_default=off -c extensions.codemode.enabled=false -c extensions.memory.enabled=false
```

See [system prompt files](../system-prompt.md) for where to put `SYSTEM.md`.

## Open the settings view

In the terminal, type `/settings` or `/config` to open the configuration keys. See [terminal commands](../tui.md) for how the settings view works.

## Find the configuration files

Fiber home is `~/.fiber` unless `FIBER_HOME` names another directory. The global file is `config.json` at the top of Fiber home. The repository file is `.fiber/config.json` in the workspace. The per-project file is `projects/<key>/config.json` in Fiber home.

To unset `model`, `tui.theme`, `compaction.tokens` or a `roles` entry, `fiber config set <key> null` does not work: it is refused. Delete the key from the file that sets it; the next layer, or the default, then applies. [Configuration](../configuration.md#layers) has the rule.

`fiber config get <key>` names the layer it read the value from. For an object such as `roles`, that is the highest layer holding any part of it, so a key that no layer sets still shows its default without a file name.

See [Fiber home](../state.md) for the directory layout and [configuration files](../configuration.md) for the rules each file follows.

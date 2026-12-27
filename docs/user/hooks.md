# Hooks

A hook runs your command at a fixed point in a session, such as after a tool call. It is declared in a settings file, with no extension to write. The `hooks` extension, installed with Fiber, reads the file. The full rules are [Hooks declared in configuration](../extensions.md#hooks-declared-in-configuration).

## Add a hook

Put this in `config/hooks.json` in Fiber home (`~/.fiber` unless `FIBER_HOME` says otherwise) to run `cargo fmt` after every edit:

```json
{
  "hooks": {
    "fmt": {
      "point": "after_tool",
      "tools": ["edit", "write"],
      "command": "cargo",
      "args": ["fmt"],
      "timeout": 30000,
      "on_failure": "non-blocking"
    }
  }
}
```

`timeout` (milliseconds) and `on_failure` (`blocking` or `non-blocking`) are both required. Run `/reload` or start a new session, then `/hooks` lists what the session registered.

The command reads one JSON line about the call on standard input. At points that can refuse, such as `before_tool`, exiting 2 refuses, with standard error as the reason. See [the hook points](../extensions.md#the-hook-points).

## Approve a repository's hooks

A repository declares hooks in `.fiber/config/hooks.json`. None runs until you approve it. The terminal offers it before the session's first model request: choose approve, skip for this session, or never. A change to the hook or to a file it runs from the repository brings a new offer.

With nobody to ask, as in `fiber ask`, an unapproved hook is skipped, and one marked `required` fails the run. Approve outside a session by running this in the repository; it approves all the code the repository declares:

```sh
fiber approve
```

See [Code a repository ships](../extensions.md#code-a-repository-ships).

# MCP servers

## Add a URL server

Run `fiber mcp add [--project | --repo] <name> <url>` to declare a remote server. `fiber mcp list` shows each declared server's configuration layer and whether a repository server is approved.

See [MCP server commands](../invocation.md#commands-and-flags) and [MCP server configuration](../mcp.md#configuration) for the full rules.

## Add a stdio server

Run `fiber mcp add [--project | --repo] <name> [-e KEY=value]... [--secret KEY]... -- <command> [args]...` to declare a stdio server. `fiber mcp list` shows the declaration and its layer.

See [MCP server commands](../invocation.md#commands-and-flags) and [MCP server configuration](../mcp.md#configuration) for the full rules.

## Keep a server secret

Pass `--secret KEY` when adding a stdio server. With a terminal, Fiber prompts for the value without displaying it. Without one, it reads stdin. Fiber stores the value at `credentials/mcp.<name>.<KEY>` and puts `{ "secret": "mcp.<name>.<KEY>" }` in the server's environment configuration.

See [MCP server commands](../invocation.md#commands-and-flags) and [MCP server configuration keys](../configuration.md#mcp-servers) for the full rules.

## Sign in to a remote server

If a server needs OAuth, run `fiber mcp login <server>`. Fiber opens the server's sign-in flow in your browser.

See [MCP server commands](../invocation.md#commands-and-flags) and [MCP authentication](../mcp.md) for the full rules.

## Remove a server

Run `fiber mcp remove <name>` to remove a server's declaration. Run `fiber mcp list` to check the declared servers and their layers.

See [MCP server commands](../invocation.md#commands-and-flags) and [MCP server configuration](../mcp.md#configuration) for the full rules.

## Turn a server's tools on or off

Type `/tools` to see the declared tools and their switches. Each MCP tool has a `this project` switch and an `everywhere` switch. The switches write `tools.enabled` and `tools.disabled` in global or project configuration.

See [tool listings](../tools.md#seeing-the-tools), [the tools view](../tui.md#swapped-views) and [MCP server configuration keys](../configuration.md#mcp-servers) for the full rules.

## Approve a repository server

A repository stores its server declaration in `.fiber/config.json`. Run `fiber mcp list` to check its approval status. If it is not approved on your machine, the session offers it before its first model request. Choose approve, skip for this session, or never. Run `fiber approve` in the repository to approve its declared code outside a session.

See [repository MCP servers](../mcp.md#a-repositorys-servers), [the repository approval offer](../tui.md#approving-what-a-repository-ships) and [Fiber commands](../invocation.md#commands-and-flags) for the full rules.

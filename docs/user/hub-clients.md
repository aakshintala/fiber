# Talking to the hub

Any program that can hold a socket can drive Fiber: a script, a phone app, or anything else its person writes. It starts sessions, subscribes to their event streams, and sends prompts. The hub speaks the same lines as a session's socket, one JSON object per line ([What the hub speaks](../invocation.md#what-the-hub-speaks)).

## Reaching the hub

On the hub's own machine, open the local socket `run/hub` in Fiber home ([What each part holds](../state.md#what-each-part-holds)). No token travels there.

From another machine, either forward that socket over SSH and add it as a `unix:` address, or connect to the hub's port over a websocket and authenticate with a device token or pair with a code ([Remote clients](../invocation.md#remote-clients)).

Run `fiber hub status --hub <name>` to see a listed hub's running state,
version, commit and connected-client count. Port, paired devices, login service
and linger are available only from `fiber hub status` on that hub's machine.
For [reconnect replay, lost text deltas, slow-reader backpressure, and WebSocket
limits](../invocation.md#remote-clients), see the remote-client behavior
reference.

For a deployed Linux hub, enable systemd linger for the account that runs it. Otherwise, systemd stops the hub and its sessions when that user's last login session ends. Run `loginctl enable-linger` on the hub's machine. Fiber does not enable linger because it changes a system setting outside Fiber.

## Name a remote hub

`fiber hub add <name> <address>` adds a hub to this client's list, and `--hub <name>` uses it. A name is 1 to 64 ASCII letters, digits, `.`, `-` or `_`. It cannot start with `.`, end in `.lock` or `.tmp`, or be `local`. The address is `ws://host[:port][/target]`, `wss://host[:port][/target]` or `unix:/absolute/path`. The optional `/target` is the path the websocket connects to; without it, the path is `/`. For a websocket address it asks for a pairing code.

## The first exchange

Every connection opens with a [`hub_hello`](../events.md#the-envelope) line carrying the hub's [`schema_version`](../events.md#the-envelope), its Fiber version and, when the build knows it, its commit ([The envelope](../events.md#the-envelope)). On the port, the connection's first command is [`authenticate`](../invocation.md#remote-clients) with its device token, or [`pair`](../invocation.md#remote-clients) with a pairing code ([Remote clients](../invocation.md#remote-clients)). Anything else there is answered [`unauthenticated`](../invocation.md#remote-clients) and the connection closes; a wrong, used, or old pairing code is rejected [`pairing_failed`](../invocation.md#remote-clients).

## Over a websocket

On the hub's machine, `fiber hub install --port 7777` makes the hub listen on `127.0.0.1:7777`, and `fiber hub pair laptop` prints a pairing code. Reach the port from elsewhere through `ssh -L` or a TLS proxy ([The hub](../invocation.md#the-hub)). Each text message is one line of the protocol. This script uses the third-party Python `websockets` package to trade the code for a device token:

```python
import asyncio, json, sys
from websockets.asyncio.client import connect

async def main():
    async with connect("ws://127.0.0.1:7777") as ws:
        print(await ws.recv())  # hub_hello
        await ws.send(json.dumps({"id": "c_pair", "command": "pair",
                                  "args": {"code": sys.argv[1]}}))
        print(await ws.recv())  # command_accepted, with the token

asyncio.run(main())
```

Keep the token secret. Later connections send `{"id": "c_auth", "command": "authenticate", "args": {"token": "..."}}` first.

The hub closes a websocket with these codes:

| Code | Why |
|---|---|
| 1000 | The connection ended normally |
| 1001 | The hub is stopping |
| 1002 | A websocket protocol error |
| 1003 | A binary message; send text |
| 1007 | Text that is not valid UTF-8 |
| 1008 | A refused first command (not authenticated or a failed pairing), or `busy`: too many connections or unanswered commands |
| 1009 | A message too large |
| 1011 | A failure inside the hub |

See [Remote clients](../invocation.md#remote-clients).

## Worked example

The script below opens `run/hub`, starts a session with [`start`](../invocation.md#what-the-hub-speaks), subscribes [`full`](../invocation.md#driver-commands) to it, and reads events until the turn completes. [`start`](../invocation.md#what-the-hub-speaks) is a [hub command](../invocation.md#what-the-hub-speaks); [`subscribe`](../invocation.md#driver-commands) is a [driver command](../invocation.md#driver-commands), and every answer is [`command_accepted` or `command_rejected`](../events.md#command-acknowledgements). A command for a session the connection has not subscribed to is rejected [`not_subscribed`](../invocation.md#driver-commands). The example names the scripted provider so it runs with no provider credential. Create this file at `<workspace>/hello.json` before starting the session, or swap in any configured model ([The scripted provider](../model-routing.md#the-scripted-provider)).

```json
{"steps": [{"text": "Hello."}]}
```

The `workspace` passed to the script must be the directory containing `hello.json`.

```python
#!/usr/bin/env python3
"""Start a session through the hub and read one turn."""
import json, socket, sys

sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
sock.connect(sys.argv[1])  # $FIBER_HOME/run/hub
stream = sock.makefile("r")

def send(obj):
    sock.sendall((json.dumps(obj) + "\n").encode())

print(json.loads(next(stream))["kind"])  # hub_hello
send({"id": "c_start", "command": "start", "args": {
    "workspace": sys.argv[2], "model": "scripted/hello.json",
    "content": [{"type": "text", "text": "Say hello."}]}})
for raw in stream:
    line = json.loads(raw)
    if line.get("kind") == "command_accepted" \
            and line["payload"].get("command_id") == "c_start":
        session = line["payload"]["result"]["session_id"]
        break
send({"id": "c_sub", "session_id": session,
      "command": "subscribe", "args": {"level": "full"}})
for raw in stream:
    line = json.loads(raw)
    print(line["kind"])
    if line.get("kind") == "turn_completed":
        break
```

Run it from the workspace directory that holds `hello.json`, passing the hub socket and that directory as an absolute path. Fiber home is `~/.fiber` unless `FIBER_HOME` names another directory, so set `FIBER_HOME` first if it is not exported:

```sh
python3 hello.py "$FIBER_HOME/run/hub" "$PWD"
```

Against a running hub the script prints one kind per line, in this order, exactly as the hub sent them: [`hub_hello`](../events.md#the-envelope), [`command_accepted`](../events.md#command-acknowledgements), …, [`turn_completed`](../events.md#turn_completed).

The script reads the [`start`](../invocation.md#what-the-hub-speaks) acknowledgement without printing it, so the [`command_accepted`](../events.md#command-acknowledgements) it prints is the [`subscribe`](../invocation.md#driver-commands) one. That [`command_accepted`](../events.md#command-acknowledgements) opens the replay: the lines up to its [`last_seq`](../events.md#command-acknowledgements) follow it, then the live stream runs to [`turn_completed`](../events.md#turn_completed).

Every line but the hub's own carries its session, with the envelope of [The envelope](../events.md#the-envelope).

# Archiving sessions

Archiving takes an exited session off the session list and keeps everything on disk. Deleting is different: it removes the session. The full rules are [Archiving](../invocation.md#archiving).

## Archive a session

Run `fiber sessions archive <id>`. In the terminal, press Backspace or click ✕ on an exited row of the session list, or type `/archive`, which stops the session on screen and archives it.

## Fiber archives on its own

The list keeps only each project's newest `session.keep_exited` exited sessions (10 by default) and archives older ones. It also archives an exited session whose workspace no longer exists.

## Find and reopen an archived session

```sh
fiber sessions --archived
fiber resume <id>
```

Add `--all` to the first command to see every project. In the terminal, archived sessions are under the "archived · N" line of the session list. Resuming a session unarchives it.

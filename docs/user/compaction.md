# Compaction

When a session grows large, Fiber compacts it: the model writes a note, and its context restarts from that note. Nothing is deleted from the session log. The full rules are [Compaction](../compaction.md).

## Compact now

Type `/compact`, with optional instructions about what to focus on next:

```text
/compact keep the failing test names
```

The next request misses the prompt cache. See [a person](../compaction.md#a-person).

## Change when it happens

Fiber compacts on its own when the context reaches `compaction.tokens` (400,000 by default) or 0.7 of the model's context window (`compaction.window_fraction`), whichever comes first. So raising `compaction.tokens` above that share of the window changes nothing. To compact earlier:

```sh
fiber config set compaction.tokens 200000
```

`compaction.tokens` is a whole number, 0 or more. `fiber config set` accepts 0 and checks nothing else about its size.

`compaction.enabled false` turns automatic compaction off; a turn that then reaches the model's limit fails with `context_overflow`. See [configuration keys](../configuration.md#keys) and [the triggers](../compaction.md#automatic).

# Memory

Fiber keeps what it learns from one session to the next as Markdown pages on your machine. It comes from the `memory` extension, which a fresh install has. The full rules are [Memory](../memory.md).

## Use it

Ask Fiber to remember something:

```text
Remember that this repository's tests need the database running.
```

The model saves a page with its ordinary file tools and lists it in an index. Every new session gets the indexes and reads a page when it needs it.

## Read, edit or remove it

Pages are in `data/memory/` in Fiber home, with the index for all projects at `data/memory/index.md`. Each project's index is at `projects/<key>/data/memory/index.md`. To remove an entry, delete its page and its index line.

## Pause or delete it

To pause memory and keep the pages:

```sh
fiber config set extensions.memory.enabled false
```

`fiber extension remove memory` removes the extension and, after asking, deletes the stored memory. See [the store](../memory.md#the-store) and [distribution](../memory.md#distribution).

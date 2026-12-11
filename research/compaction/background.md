# Compaction in the background: Claude Code, the providers and Fiber

Date: December 6, 2026

This note is the evidence for
[issue 5655](https://github.com/aakshintala/fiber/issues/5655). It asks whether
Fiber should stop blocking a turn while the compaction note is written.

In short:

- Claude Code 2.1.337 writes the note ahead of time, on a fork of the main
  conversation that uses the same model and the same cached prefix, once the
  context is about 80% of the way to the automatic compaction point.
- In the owner's logs, an ordinary automatic compaction stalls the
  conversation for a median of 58 seconds (p90 211 seconds). A compaction that
  used a note written ahead stalls it for a median of 0.5 seconds (p90 1.8
  seconds).
- Anthropic's API has compaction on demand and documents a background pattern
  for it. OpenAI has a stateless compact endpoint and compaction on the server.
  Both return a block from the provider, written with the provider's own
  prompt.
- A background note can keep Fiber's rule that the session's own model writes
  the note on the cached prefix. It needs new recording, which is set out
  under "Fit with Fiber".

Sources are Claude Code 2.1.337 read with `strings` (build time
2026-12-04T04:46:11Z, git SHA `880a43ce831a9c306f0191847d8afc895dd017e8`),
Claude Code's public changelog, Claude Code session logs read by
[stall_times.py](stall_times.py), and vendor documentation. Minified names
such as `Clo` change from build to build. They are given so the strings can be
found again in 2.1.337, not as stable identifiers.

## 1. Claude Code's background compaction, as shipped

The binary calls it "precomputed compact". An earlier reading of 2.1.282 found
the same strings and could not confirm the mechanism
([README.md](README.md), "Claude Code", "Open contradictions"). This section
confirms it.

### When it is on

Four conditions must all hold (`Svt()`):

- automatic compaction is on (`xg()`)
- the session is not a remote session without its channel open (`T$()`)
- the server feature flag `tengu_sepia_moth` is on; its default in the binary
  is off (`S("tengu_sepia_moth",!1)`)
- the setting `precomputeCompactionEnabled` is on; it defaults to on and is
  described as "Precompute the compaction summary in the background before it
  is needed. Only applies when auto-compact is on."

The `/config` row "Precompute compaction" appears only when the flag is on,
under "Experimental". So Anthropic turns this on per account from the server.
It is not tied to a version a user installs.

### What triggers it, and at what context fill

Claude Code computes three levels from the effective context window (`GIt`):

- warn: the compact point minus 20,000 tokens (`kUs`)
- compact: the effective window minus 13,000 tokens (`KVe`), capped by any
  configured compact point (`dH`)
- blocked: the window minus 3,000 tokens (`Sqr`)

The background note is armed at
`Math.min(window - Math.round(window * precomputeBufferFraction), compactPoint)`
(`aro`). The default fraction is 0.2 (`VVe=0.2`), so the note starts at about
80% of the effective window and never later than the compact point. Server
flags can change the fraction (`tengu_amber_rokovoko`, and a per-window table
`tengu_amber_moleskin`).

There is no background note when a person has set a window below 200,000
tokens (`Tro`; string "A window set below the billing boundary compacts
without a background summary").

The arming check runs at five points (`Clo({armTrigger})`):

| Trigger | When |
|---|---|
| `estimate` | before each request in the query loop, on an estimated token count; the default |
| `api_response` | after a response, on the usage the provider reported |
| `after_turn` | when the turn ends, and only if it would not spend usage credits |
| `beside_turn` | alongside a running turn, using headroom set by the flag `tengu_ambling_tortoise` |
| `idle` | after the session goes idle |

It is not armed again in a step where an automatic compaction already ran, in
a fork made before the first compaction, after a reactive compaction attempt,
or straight after a swap (`ZAa`). After a run of consecutive failures it stops
re-arming (`tengu_precomputed_compact_rearm_capped`).

### What request writes the note

The note is written by a forked agent (`GP`, called from `kyo` through
`sqo`) with:

- the main loop's system prompt, user and system context, tools, model and
  messages, passed as `cacheSafeParams`
- one appended message asking for the summary
- `querySource:"compact"`, `forkLabel:"compact"`, `maxTurns:1`
- tool use refused (`"Tool use is not allowed during compaction"`)
- `skipCacheWrite:!0` and `skipTranscript:!0`, so it reads the cached prefix,
  writes no new cache entry and adds nothing to the transcript

The model is the session's own (`y.model ?? g.loopModel`). Another model is
used only after an error or refusal, as a fallback. This path is taken when
the flag `tengu_compact_cache_prefix` is on, and its default in the binary is
on. Success is logged as `tengu_compact_cache_sharing_success` with the cache
read tokens and the cache hit rate.

If the fork fails, Claude Code falls back to a plain request with the system
prompt "You are a helpful AI assistant tasked with summarizing
conversations." (`tengu_compact_cache_sharing_fallback`). That request does
not share the prefix.

The `PreCompact` hook still runs, and a hook can block the summary or replace
it (`vTa`).

When the flag `tengu_amber_packet` is on, a finished note is saved to a
side file and restored when the session resumes
(`tengu_precomputed_compact_rehydrated`).

### How turns that arrive during the write are carried over

When the fork starts, Claude Code records what it covers: the last message's
id and the set of message ids it saw (`coverage`, from `jAr`).

At the compact point, if the note is ready, Claude Code builds the new context
as the note, then the kept recent messages, then every message whose id is not
in the covered set, word for word (`tail`). The transition is recorded as
`precomputed_compact_swap`.

Before it swaps, Claude Code checks the note is still valid (`JAa`, `aWi`). It
refuses the swap, and compacts the ordinary way instead, for any of these
reasons:

- `covered_messages_changed`: a message the note covers has been edited
- `boundary_uuid_missing` or `kept_message_missing`: a message the swap needs
  has gone
- `unseen_reply`: a reply the fork did not see would be dropped
- `memory_withdrawn` or `tool_results_withdrawn`: content the note relied on
  was taken out of the context
- `hook_rewrite`: a hook changed the messages
- `would_not_fit`: the swapped context would still be over the compact point

### What happens when the note is not ready at the compact point

- If the note is still being written, the turn waits for it and the terminal
  shows that it is compacting. The wait is only for the time left on the
  write. It is logged on `tengu_precomputed_compact_consumed` as `waitedMs`,
  with `leadMs` and `growthTokens`.
- If the write failed, or there is none, or the swap is refused, Claude Code
  compacts the ordinary way: it writes a note there and then, and the turn
  waits for all of it.

### Idle compaction

A separate path compacts a session that has been idle long enough that its
prompt cache is about to expire. With a one-hour cache, the timer fires at 90%
of the cache lifetime, about 54 minutes. It compacts only a context of at least
200,000 tokens, or the minimum set in `CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS`.
The setting `idleCompaction` defaults to on. The notices say "Compacted while
idle, before the prompt cache expired" and "Compacted using a summary written
while you were away".

### Which version shipped it

No changelog entry names the background note. What can be shown:

- The strings were present by 2.1.282 ([README.md](README.md), "Claude Code").
- The changelog says "Made auto-compacting instant" at 2.0.64
  ([CHANGELOG.md](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md)).
  Whether that is this mechanism is unverified.
- Idle compaction was added at 2.1.299, reached the `/config` screen at
  2.1.302, reached VS Code and Desktop at 2.1.314, and had a fix at 2.1.318
  (changelog).
- 2.1.330 fixed "Claude Code freezing for up to several minutes right after
  compacting a very long conversation", and 2.1.336 added "a line that says
  when automatic compaction gives up" (changelog).
- In the owner's logs, the first compaction that used a note written ahead was
  in 2.1.321. Every compaction from 2.1.308 to 2.1.319 was written then and
  there. The logs do not go back before 2.1.308.

Because the server flag gates it, the honest answer is: the code shipped by
2.1.282, and Anthropic turned it on for this account between 2.1.319 and
2.1.321.

## 2. Stall time

[stall_times.py](stall_times.py) reads every Claude Code session log under
`~/.claude/projects/`, finds each compaction record (`compact_boundary`), and
reports two measures:

- duration: the time Claude Code reports the compaction took
  (`compactMetadata.durationMs`)
- gap: the time from the last user or assistant message to the compaction
  record, which is how long the conversation made no progress, including any
  wait for a note still being written

The compaction record says whether the note was written ahead
(`compactMetadata.precomputed`). The script prints aggregates only.

Run on December 6, 2026, over 1,912 compactions:

| Trigger | Note written ahead | Count | Duration median (s) | Duration p90 (s) | Gap median (s) | Gap p90 (s) |
|---|---|---|---|---|---|---|
| automatic | no | 1,383 | 57.2 | 210.5 | 58.1 | 211.2 |
| automatic | yes | 499 | 0.0 | 0.1 | 0.5 | 1.8 |
| person | no | 28 | 37.0 | 83.6 | 37.5 | 110.8 |
| person | yes | 2 | 6.3 | 11.3 | 21.9 | 24.7 |

By version, all triggers:

| Version | Written then: count | Median gap (s) | p90 gap (s) | Written ahead: count | Median gap (s) | p90 gap (s) |
|---|---|---|---|---|---|---|
| 2.1.308 | 30 | 47.4 | 54.0 | 0 | | |
| 2.1.309 | 162 | 62.8 | 73.3 | 0 | | |
| 2.1.312 | 110 | 49.5 | 54.2 | 0 | | |
| 2.1.314 | 115 | 86.5 | 100.7 | 0 | | |
| 2.1.316 | 531 | 99.7 | 266.0 | 0 | | |
| 2.1.318 | 54 | 51.5 | 63.5 | 0 | | |
| 2.1.319 | 105 | 47.7 | 58.1 | 0 | | |
| 2.1.321 | 251 | 49.0 | 62.1 | 21 | 0.9 | 1.7 |
| 2.1.332 | 1 | 124.9 | 124.9 | 426 | 0.5 | 1.9 |
| 2.1.334 | 1 | 104.8 | 104.8 | 8 | 1.3 | 9.3 |
| 2.1.335 | 3 | 55.9 | 64.6 | 18 | 0.3 | 1.4 |
| 2.1.336 | 15 | 56.1 | 73.5 | 15 | 0.2 | 0.6 |
| 2.1.337 | 24 | 59.5 | 69.9 | 8 | 0.3 | 0.4 |

Versions with fewer than 10 compactions in total (2.1.317, 2.1.323 and
2.1.325) are in the script's output but left out here.

What this shows:

- A note written then and there stalls the conversation for about a minute at
  the median, and for three and a half minutes at p90.
- A note written ahead removes almost all of it. The p90 gap of 1.8 seconds
  means a turn rarely waits on a note still being written.
- Even after the switch, many automatic compactions are still written then
  and there: 15 of 30 in 2.1.336 and 23 of 31 in 2.1.337. The logs do not say
  why. Possible causes are a refused swap, a failed note, a fast-growing
  context passing the compact point before the note was armed, or the server
  flag being off for some sessions. This is unverified.

## 3. Compaction on the provider

### Anthropic

Anthropic's Messages API has two forms, both in beta.

Compaction on demand
([compaction-on-demand](https://platform.claude.com/docs/en/build-with-claude/compaction-on-demand)):

- Beta header `compact-2026-09-04`. The request carries
  `"compaction": {"type": "summarize"}` and, optionally, `instructions` (up to
  16,384 characters) that replace the API's own summary prompt.
- The response has `stop_reason` `"compaction"` and one `compaction` block
  with readable `content` and a `signature`. The client must send it back
  exactly as returned, first in `messages`, in place of the messages it
  summarizes.
- The summary uses the request's model, `system`, `tools`, thinking settings
  and `max_tokens`. The docs say to send the same `system` and `tools` as the
  rest of the conversation.
- It is billed like any other request and reported in `usage.iterations`.
  Sending the block back later costs no extra compaction.
- With no summary, the response is still a 200, with a `stop_reason` such as
  `max_tokens`, `tool_use` or `refusal`.

Compaction in the background
([compaction-background](https://platform.claude.com/docs/en/build-with-claude/compaction-background))
is the same request run off the conversation's path. The client records how
many messages it sent, keeps the conversation going on the full history,
appends new turns without editing old ones, and starts no second compaction.
When the block arrives it replaces exactly the messages sent, and every turn
since stays after it. This is the same shape as Claude Code's swap, without
its validity checks.

Compaction at a token threshold
([compaction-threshold](https://platform.claude.com/docs/en/build-with-claude/compaction-threshold)):

- Beta header `compact-2026-01-12`, a `context_management.edits` entry of type
  `compact_20260112`, with a trigger of at least 50,000 input tokens (150,000
  by default), optional `instructions` and `pause_after_compaction`.
- It compacts inside the request that crosses the threshold, so the turn still
  waits for the summary. It is not background compaction.
- It cannot be combined with compaction on demand on one request.

Supported models for compaction on demand include Claude Opus 4.6 and later,
Sonnet 4.6 and later, and the 5-series models, on the Claude API, Bedrock,
Google Cloud and Microsoft Foundry, all in beta.

Unverified: whether the compaction request reads the conversation's prompt
cache. The docs say the summary uses the request's `system` and `tools` and
that `cache_control` on the block places a breakpoint after it. They do not
say whether the summarized messages are read from the cache or billed as fresh
input.

### OpenAI

OpenAI's Responses API has an equivalent
([compaction guide](https://developers.openai.com/api/docs/guides/compaction)):

- `POST /responses/compact` is stateless. It takes the input window and
  returns a compacted window: a `compaction` item whose content is encrypted
  and opaque, plus the items it keeps.
- On `/responses`, `context_management: [{"type": "compaction",
  "compact_threshold": 200000}]` compacts on the server when the context
  crosses the threshold, and the compaction item arrives in the same stream.
- A `{"type": "compaction_trigger"}` input item compacts on demand.

The guide does not describe a background pattern, a beta status, cost or a
model list. Running `/responses/compact` off the conversation's path, as the
Anthropic page describes, looks possible from its stateless shape but is
unverified. The wire name of the encrypted field (`encrypted_content`) is
inferred from the guide's Java example and is unverified.

### What both have in common

- The provider writes the summary with its own prompt, unless the client sends
  `instructions` (Anthropic only).
- The result is a provider-specific block. Anthropic's is signed and must not
  be edited. OpenAI's is encrypted and cannot be read.
- Each works for that provider's models only.

## 4. Fit with Fiber

### Fiber today

Fiber compacts before a request when the context reaches 400,000 tokens or 0.7
of the window, whichever comes first (`docs/compaction.md:26-34`). The
session's own model writes the note: Fiber appends an instruction to the
context, so the note request reads the cached prefix, and it is never a
separate request to another model (`docs/compaction.md:36-40`). The turn waits
for it. On overflow, Fiber moves the last step's tool results to artifacts and
retries the note once (`docs/compaction.md:164-176`). `compaction_started` is
written before the note request, the note is an ordinary assistant message
action, and `compaction_completed` points at it (`docs/events.md:1162-1201`).
A `before_compaction` hook can write the note instead
(`docs/extensions.md:1250-1276`).

### A background note keeps the rule

Claude Code shows that a note written ahead can keep Fiber's rule. Its fork
sends the same system prompt, tools, model and messages, adds one instruction
and refuses tools. That is the request Fiber already makes, sent earlier and
on a snapshot. It reads the same cached prefix and goes to the session's own
model. Claude Code's fallback to a different system prompt would break the
rule. Fiber would leave it out and fall back to its own note request at the
trigger.

The extra cost is one note request per compaction that starts but is thrown
away, when a swap is refused or the session ends first. A note that is used
costs the same as today, because it replaces the synchronous note request.

### What a background note changes in Fiber

- `docs/compaction.md`, "Automatic": a second, lower point where the note is
  started (Claude Code uses 80% of the way to its compact point), and the rule
  that the turn swaps the note in at the trigger, or waits for one still being
  written.
- `docs/compaction.md`, a new section on the swap: the note covers a recorded
  set of actions; everything after them is kept word for word after the note;
  the swap is refused, and Fiber compacts the ordinary way, when a covered
  action changed, when a rewind or fork crossed the coverage boundary, or when
  the swapped context would still be over the trigger.
- `docs/events.md`, "Compaction": today `compaction_started` comes straight
  before the note request, and the note actions sit in order in the step. A
  note written ahead needs either a new event when it starts (with the last
  covered action) or a `compaction_started` that may be far from its
  `compaction_completed`. `compaction_completed` would need the coverage
  boundary, so resume and rewind know which actions the note replaced. The
  note actions would interleave with the conversation's own actions, which
  the event log does not allow today. The note could be kept out of the step's
  actions, like the `before_compaction` hook's `note_text`.
- `docs/events.md`, resume: a note being written when the process died is
  lost, which matches the existing rule for a `compaction_started` with no
  completion (`docs/events.md:1652`).
- `before_compaction`: a hook that writes the note could run at either point.
  It is simplest to run it at the trigger only, as today, and skip the
  background note when a hook is registered.
- Cost: no change to "Cost", because the cache miss after a compaction still
  happens once.

### Compaction on the provider

A provider block does not keep Fiber's rule as written:

- The summary prompt is the provider's, or Fiber's text sent as
  `instructions`, rather than an instruction Fiber appends in the session.
- Whether it reads the cached prefix is unverified for Anthropic and not
  documented for OpenAI.
- The note is a signed or encrypted block, so Fiber cannot show it under the
  divider as plain text (OpenAI) or let a hook edit it (Anthropic).
- It works on one provider at a time, and Fiber runs several.

It would also add little over a background note of Fiber's own: Anthropic's
background pattern is the same swap Fiber would write, and a threshold
compaction still blocks the turn.

## Recommendation

Build a background note, and keep the synchronous note as the fallback.

The logs show what is at stake: a median of about a minute and a p90 of three
and a half minutes of stall per automatic compaction, against half a second
when the note was written ahead. A background note can keep Fiber's rule,
because it is the same request on the same cached prefix to the same model,
only sent earlier. The synchronous path stays for a note that failed, a swap
that is refused, a person's `/compact`, a hook-written note and overflow.

Do not adopt compaction on the provider now. It is in beta, specific to each
provider, writes the note with the provider's own prompt, and returns a block
Fiber cannot fully read or edit. Its main gain, not blocking the turn, comes
from the background note. Revisit it if Fiber later needs the provider's
summary quality or a provider makes it the only way to keep a long session
within its limits.

The change touches `docs/compaction.md` and `docs/events.md` as set out under
"Fit with Fiber", so it needs its own ticket and a doc change first.

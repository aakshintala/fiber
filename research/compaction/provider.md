# Provider-side compaction

Date checked: December 11, 2026

This note gathers current vendor facts for the owner’s decision about provider-side compaction. It does not recommend an option. Vendor pages can change, so each finding below gives its source and check date.

## Summary

- Anthropic’s Messages API offers on-demand compaction and threshold compaction in beta. Both return a summary block that can be replayed; the on-demand block is readable text with a signature.
- OpenAI documents a stateless `POST /responses/compact` endpoint and server-side compaction in the Responses API. The returned block is encrypted and opaque. The endpoint reports token usage, but the compaction guide gives no compaction-specific price or latency figure.
- Fiber’s current rule is different: the session’s own model writes a readable note using Fiber’s prompt and tools. Fiber keeps the full scrollback and records the compaction in its append-only session log (`docs/compaction.md`, checked in this repository at the plan’s base commit).
- None of the vendor pages documents provider-block reuse after a fork or rewind, reuse with a different model, cross-provider use, or block expiry. Anthropic documents what happens when a signed block is changed. OpenAI’s block has no documented signature.

## API state and price

The model lists below describe Claude API Messages support. Anthropic’s support varies by cloud platform; its pages list a separate model set for each platform. Prices are USD per million tokens (MTok), not a fixed fee per compaction.

| Mechanism | Status and request shape | Models | Price evidence |
| --- | --- | --- | --- |
| Anthropic on-demand | Beta. Send `anthropic-beta: compact-2026-09-04` and `compaction: { type: "summarize" }` to Messages. The request creates a separate summary pass. | Claude Fable 5.2, Mythos 5.2, Fable 5.1, Mythos 5.1, Fable 5, Mythos 5, Mythos Preview, Opus 5.5, Opus 5, Sonnet 5.5, Sonnet 5, Haiku 5.5, Opus 4.8, Opus 4.7, Opus 4.6, and Sonnet 4.6. | Anthropic bills the summary pass like another request and reports its token use in `usage.iterations`. The block’s later reuse adds no compaction charge. The model’s regular token rates apply; see the examples below. |
| Anthropic threshold | Beta. Add the `compact_20260112` edit to `context_management.edits`. The default trigger is 150,000 input tokens; the configured trigger cannot be below 50,000. `pause_after_compaction` defaults to `false`. | The Claude API list is the on-demand list plus Haiku 4.5. | Compaction is an additional sampling step that contributes to billing and rate limits. `usage.iterations` separates the compaction pass from the ordinary message pass. Regular model token rates apply. |
| OpenAI standalone compact endpoint | The standard Responses API reference lists `POST /responses/compact`; it is not presented under the Beta APIs or marked beta. The docs do not make a separate general-availability announcement. The operation is stateless. | The reference uses the normal Responses `model` parameter and lists general model IDs. The compaction guide gives no compaction-specific compatibility list; its example uses GPT-6.2 Astra. | The endpoint response reports input and output token usage. The compaction guide gives no fixed fee or compaction-specific rate. The pricing page lists model token rates; for example, GPT-6.2 Astra standard short-context rates are $8 input and $40 output per MTok. |
| OpenAI server-side compaction | The standard Responses API guide documents `context_management: [{ type: "compaction", compact_threshold: ... }]`. It is not marked beta; the docs do not make a separate general-availability announcement. | The compaction guide gives no compaction-specific compatibility list. Its server-side example uses GPT-6.2 Astra. | The compaction guide gives no separate price or compaction-usage breakdown for this internal pass. The pricing page lists standard per-model token rates, but does not explain the billing calculation for server-side compaction. |

Anthropic’s current on-demand model list and beta header are in [Compaction on demand](https://platform.claude.com/docs/en/build-with-claude/compaction-on-demand), checked December 11, 2026. The [threshold compaction guide](https://platform.claude.com/docs/en/build-with-claude/compaction-threshold), checked December 11, 2026, lists the threshold, pause option, usage accounting, and model support. Both feature pages identify the Messages API features as beta.

For Anthropic, compaction use varies with the selected model and reported usage. The current pricing table lists Opus 5.5 at $4 input and $20 output per MTok, Sonnet 5.5 at $2 input and $10 output per MTok, and Haiku 5.5 at $0.10 input and $0.50 output per MTok for prompts up to 100,000 tokens. For Haiku 5.5 prompts above 100,000 tokens, the rates are $0.50 input and $2.50 output per MTok. These are model rates, not fixed compaction prices. Anthropic’s [pricing page](https://platform.claude.com/docs/en/about-claude/pricing), checked December 11, 2026, lists the rates for all models and platforms.

For on-demand compaction, Anthropic says the summary pass is billed and rate-limited like any other request. `usage.iterations` reports compaction input and output separately, while top-level usage is zero for the summary-only response. Sending the block back later costs no extra compaction pass. For threshold compaction, usage likewise reports a compaction iteration and a message iteration. These facts are documented in the [on-demand usage section](https://platform.claude.com/docs/en/build-with-claude/compaction-on-demand#count-compaction-usage) and [threshold usage section](https://platform.claude.com/docs/en/build-with-claude/compaction-threshold#understanding-usage), checked December 11, 2026.

OpenAI’s standard [Responses API reference for compacting a conversation](https://developers.openai.com/api/reference/resources/responses/methods/compact), checked December 11, 2026, reports `input_tokens`, `output_tokens`, cached-token details, and total tokens for the compaction pass. Its [pricing page](https://developers.openai.com/api/docs/pricing), checked December 11, 2026, lists rates by model. Neither the reference nor the [compaction guide](https://developers.openai.com/api/docs/guides/compaction), checked December 11, 2026, states a separate compaction fee or explicitly says how the compact pass maps to the listed rates. For server-side compaction, the guide does not report a separate usage breakdown. Do not treat the example model rates as a measured per-compaction cost.

## What comes back

### Anthropic

On-demand compaction returns one `compaction` block. Anthropic says, “The block holds the summary as text you can read, and a signature.” Its `content` can therefore be human-readable, but the signature makes it a provider block, not an editable Fiber note. The API instructs clients to send the block back exactly as returned. The block must be first in `messages`, and the summarized messages must be removed. Source: [Compaction on demand](https://platform.claude.com/docs/en/build-with-claude/compaction-on-demand), checked December 11, 2026.

Threshold compaction also returns a `compaction` block with summary content. Its examples show ordinary summary text in `content`; with `pause_after_compaction: true`, the response stops after the summary so the client can add or preserve content before continuing. Source: [Compaction at a token threshold](https://platform.claude.com/docs/en/build-with-claude/compaction-threshold), checked December 11, 2026.

Anthropic’s background pattern runs the on-demand request while the application continues with its full history, then replaces only the messages covered by the request. The API publishes the pattern, not latency measurements. Source: [Compaction in the background](https://platform.claude.com/docs/en/build-with-claude/compaction-background), checked December 11, 2026.

### OpenAI

OpenAI’s server-side and standalone paths return a `compaction` item whose `encrypted_content` carries prior state and reasoning. The guide calls it “opaque and not intended to be human-interpretable.” The standalone compact response may also include retained earlier items, and the complete output is the canonical next context. Source: [Compaction](https://developers.openai.com/api/docs/guides/compaction) and [Compact conversation](https://developers.openai.com/api/reference/resources/responses/methods/compact), checked December 11, 2026.

OpenAI does not document a human-readable companion summary beside that encrypted item. The model may use the preserved state, but the docs provide no text a person could expand as the summary itself. Source: [Compaction](https://developers.openai.com/api/docs/guides/compaction), checked December 11, 2026.

### Effect on Fiber’s divider

Fiber’s current terminal promise is a divider that shows the trigger and context size before and after, with the note expandable under it. Provider blocks do not satisfy that promise on their own: OpenAI’s block is opaque, and Anthropic’s signed block is not Fiber’s editable note. Anthropic’s text is readable, but it remains provider-authored and must be replayed intact. A design that offers provider compaction would need to state separately whether the person sees a readable Fiber note, the provider block, or both. Fiber’s scrollback and divider contract is in [`docs/compaction.md`](../../docs/compaction.md), “What a person and a driver see.”

## Replay and failure behavior

“Resume” below means continue a conversation from the compacted state, not restore a provider’s server-side session. The provider docs describe request payloads and blocks, not Fiber’s fork or rewind operations.

| Case | Anthropic | OpenAI |
| --- | --- | --- |
| Resume from the compacted point | Yes. On-demand compaction requires sending the returned block first in `messages` on later requests. Threshold compaction continues by appending the response; the API removes blocks before the compaction block. | Yes. The compact endpoint is stateless; its returned window, including the compaction item, is the canonical input to the next `/responses` call. Server-side compaction can continue by replaying output items or using `previous_response_id`. |
| Fork from a compacted point | Docs do not say whether a provider block can seed multiple independent branches. The stateless payload makes application-side branching conceivable, but the docs do not promise it. | Docs do not describe a fork operation on a compacted window. The compact endpoint is stateless, but fork behavior is not specified. |
| Rewind to an earlier turn | Docs do not describe rewinding to before the compaction point or how to combine an earlier history with a later block. | Docs do not describe rewinding to before the compaction point or how to combine an earlier history with a later block. |
| Change to another model from the same provider | Docs do not say whether a block returned for one supported Claude model is accepted by a different supported Claude model. Examples reuse the same model. | Docs do not say whether a compaction item is accepted by another OpenAI model. The compact guide’s same-model note concerns matching image-context-compression settings to reuse a cached prefix, not block compatibility. |
| Send the block to another provider | Docs do not say. The block is an Anthropic Messages API content type. | Docs do not say. The block is an encrypted OpenAI Responses item. |
| Expiry | Docs do not specify a time-to-live or expiration behavior for a returned compaction block. | Docs do not specify a time-to-live or expiration behavior for a returned compaction item. |
| Signature or integrity failure | For on-demand compaction, changing the returned signature or content produces HTTP 400 `compaction_signature_invalid` or `compaction_content_mismatch`; send the block exactly as returned. The threshold page does not document a signature-failure case. | The block is encrypted and the docs define no signature-failure response. The result of an invalid, expired, or altered encrypted item is not specified in the compaction guide or endpoint reference. |

Anthropic’s on-demand guide documents the block placement and exact replay rule in [Continue from the summary](https://platform.claude.com/docs/en/build-with-claude/compaction-on-demand#continue-from-the-summary) and signature errors in [Errors](https://platform.claude.com/docs/en/build-with-claude/compaction-on-demand#errors), checked December 11, 2026. The threshold guide documents automatic removal of earlier blocks and the `pause_after_compaction` path, checked December 11, 2026. OpenAI’s replay instructions and stateless description are in the [compaction guide](https://developers.openai.com/api/docs/guides/compaction), checked December 11, 2026.

These answers cover only documented behavior. “Docs do not say” is not evidence that a block can or cannot be reused in that case.

## Cost and latency compared with Fiber

Fiber asks the session’s own model to write a note. It appends an instruction to the context, uses the session’s system prompt and tools, and does not send the request to a separate model. The note request is an ordinary assistant action with usage recorded in the session log. Every compaction also makes the next request miss the prompt cache after the system prompt and tools. Sources: [`docs/compaction.md`](../../docs/compaction.md), “Automatic” and “Cost”; [`docs/events.md`](../../docs/events.md), “Compaction.”

The repository has no measured per-compaction dollar cost or latency for Fiber in the cited evidence. [`research/compaction/cost.md`](cost.md) models whole-session costs for pi and Claude Code sessions; it does not measure Fiber’s current compaction. [`research/compaction/background.md`](background.md) reports Claude Code’s compaction gaps, not Fiber’s: the December 6, 2026 sample had a 58.1-second median and 211.2-second p90 when its automatic note was written at the trigger, versus 0.5 seconds and 1.8 seconds when written ahead. Those numbers are not Fiber measurements and are not used as a Fiber baseline.

The vendor docs do not provide a numeric latency comparison with Fiber. They support only these structural comparisons:

- Anthropic on-demand is a separate request. Its background pattern lets the conversation continue while the request runs, but may still wait for the block before the application swaps it in. Anthropic threshold compaction runs inside the request that crosses the threshold; `pause_after_compaction` can stop at the summary.
- OpenAI `/responses/compact` is an additional stateless request. Server-side compaction runs during the Responses call. OpenAI gives a qualitative latency tip to drop items before the latest compaction item because smaller requests can reduce long-tail latency, but publishes no measured compact-call time.
- Fiber’s automatic path writes the note during the turn. Its docs and the cited cost note publish no timing distribution for that request.

No live probe ran. A probe would make billed API calls, and the ruling requires owner approval before any billed probe. The vendor docs already provide token-usage reporting for Anthropic and the OpenAI compact endpoint; the remaining gap is a controlled, comparable latency and cost measurement across identical histories and models.

## Options for the owner

These options are arguments, not a decision. The standing Fiber contract remains unchanged in this ticket.

### A. Do not offer provider compaction

The strongest case is consistency. Fiber keeps one compaction path across providers: the session’s own model writes the readable note with the same system prompt and tools, and the request uses the cached prefix. A person can inspect the note without depending on a vendor-specific block format. A provider change does not change how Fiber records or displays compaction. The trade-off is that Fiber does not use a provider’s native compaction pass, so it forgoes that provider’s summary behavior and any latency benefit unique to that API. Fiber’s current compaction contract is in [`docs/compaction.md`](../../docs/compaction.md), “Automatic” and “The compaction note.”

Scrollback: the person keeps every prior message, sees Fiber’s divider with trigger and before/after context sizes, and can expand the readable note. Session log: Fiber records `compaction_started`, the note request’s assistant action and usage, then `compaction_completed`, which points to the action instead of copying its text. This is the behavior described in [`docs/compaction.md`](../../docs/compaction.md) and [`docs/events.md`](../../docs/events.md), “Compaction.”

### B. Offer per-provider opt-in and keep Fiber’s readable note

The strongest case is choice without losing the person-facing summary. A person could opt into the provider’s compaction when its model or server behavior suits the session, while Fiber still writes its own note for the divider and later inspection. The provider block could carry hidden state the provider knows how to use; the readable note would preserve Fiber’s existing scrollback promise. Opt-in also avoids forcing a beta Anthropic feature or OpenAI-specific format on every provider. The costs are a second summary and its extra inference, more complex recovery and replay, and behavior that still differs by provider. Anthropic’s API pages and OpenAI’s compaction guide document these separate formats and paths (checked December 11, 2026; links above).

Scrollback: the full transcript stays available; the divider can expand Fiber’s readable note. If the interface exposes the provider result, it must label it as an opaque or provider-owned item rather than imply it is Fiber’s note. Session log: it would need to preserve both the note action and the provider block, plus enough provider/model metadata to replay the block. Fiber’s current `compaction_completed` fields name the note action or hook note; they do not define a provider-block field. This option therefore needs an explicit recording design before implementation (`docs/events.md`, “Compaction”).

### C. Let an extension provide the provider alternative

The strongest case is keeping provider-specific policy out of Fiber’s default path. An extension could call the API for the provider it supports, choose when to use it, and keep other providers on Fiber’s existing note. This lets advanced users test vendor features without making every session depend on them. It also fits Fiber’s existing `before_compaction` hook, which can write a note instead of making the session model write one. The limit is that this hook returns a text note; it does not return a provider block. OpenAI’s encrypted item cannot become that note, and Anthropic’s signed block must not be edited. A provider adapter would need a way to preserve its opaque or signed payload as well as any readable note. Sources: [`docs/extensions.md`](../../docs/extensions.md), “`before_compaction`”; the vendor compaction pages linked above, checked December 11, 2026.

Scrollback: if the extension returns readable text, the divider can expand that extension-written note as it does today. If it returns only an opaque provider item, the person cannot inspect the note under Fiber’s current promise; an extension would need to provide a readable companion note or show a clear opaque marker. Session log: today, `compaction_completed` records `note_text` and `extension` for a hook-written note. It does not define storage for a provider payload, its signature or encryption, or replay metadata. An extension-only route would need a durable place for those data or a new recording seam (`docs/events.md`, “Compaction”).

## Sources checked

Vendor sources checked December 11, 2026:

- [Anthropic compaction on demand](https://platform.claude.com/docs/en/build-with-claude/compaction-on-demand)
- [Anthropic compaction at a token threshold](https://platform.claude.com/docs/en/build-with-claude/compaction-threshold)
- [Anthropic compaction in the background](https://platform.claude.com/docs/en/build-with-claude/compaction-background)
- [Anthropic model pricing](https://platform.claude.com/docs/en/about-claude/pricing)
- [OpenAI compaction guide](https://developers.openai.com/api/docs/guides/compaction)
- [OpenAI compact conversation API reference](https://developers.openai.com/api/reference/resources/responses/methods/compact)
- [OpenAI model pricing](https://developers.openai.com/api/docs/pricing)

Fiber sources read at the planned base commit:

- [`docs/compaction.md`](../../docs/compaction.md)
- [`docs/events.md`](../../docs/events.md)
- [`docs/extensions.md`](../../docs/extensions.md)
- [`research/compaction/background.md`](background.md)
- [`research/compaction/cost.md`](cost.md)

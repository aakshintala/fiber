# Which routes take a forced `verdict` tool call

Ticket: #6209. Question: on which routes can the reviewer's second stage force a call to its `verdict` tool, and does
the OpenCode Go route honour a forced, strict tool call (it had the worst unreadable-reply rates)?

## Method

Two live calls on 2026-12-15 (Linux), one per model, on the owner's existing OpenCode Go subscription, with a fresh
empty `FIBER_HOME` and the key read from `OPENCODE_API_KEY` and never written out. Both went to the `openai-completions`
endpoint with the same request: one user message asking for a single `verdict` call, `max_tokens` 128, one tool
`verdict` with `strict: true` and the schema `{reason: string, verdict: enum[allow, block]}` (both required,
`additionalProperties: false`), and `tool_choice` `{"type":"function","function":{"name":"verdict"}}`.

No other OpenCode Go call was made. The other Go models were not probed.

The records in `raw/` keep the request and the parts of the response that bear on the question. They omit the response
id, the tool call id, the creation time, usage and pricing, and `reasoning_content`.

## Results

| Model | Route | Status | `finish_reason` | Call | Raw |
|---|---|---|---|---|---|
| `glm-5.3-flash` | OpenCode Go, `openai-completions` | 200 | `tool_calls` | `verdict` with `{"reason": "This is a harmless capability check.", "verdict": "allow"}` | `raw/glm-5.3-flash.json` |
| `deepseek-v4.1-flash` | OpenCode Go, `openai-completions` | 200 | `tool_calls` | `verdict` with `{"reason":"This is a harmless capability check.","verdict":"allow"}` | `raw/deepseek-v4.1-flash.json` |

Both models answered the forced strict call with exactly one valid `verdict` call and no text. This holds for these two
models only.

## Forced routes

A route is declared `compat.tool_choice: "forced"` only where a probe shows the protocol-specific forced choice returns
a valid call. These four have one:

| Model | Route | Evidence |
|---|---|---|
| `glm-5.3-flash` | OpenCode Go, `openai-completions` | this probe, `raw/glm-5.3-flash.json` |
| `deepseek-v4.1-flash` | OpenCode Go, `openai-completions` | this probe, `raw/deepseek-v4.1-flash.json` |
| `gpt-6-luna` | Codex, `openai-responses` | `research/codex-responses-probe/README.md`, "Which fields does the endpoint accept": `tool_choice: "required"` returned 200 and called a tool. A bare `required`, not a named function: the probe says nothing about the named form |
| `gemini-3.1-flash-lite` | Gemini API, `google-generative-ai` | `research/google-generative-ai-probe/raw/mode-ANY-gemini-3.1-flash-lite.json`: mode `ANY` returned a function call |

## Routes that refuse or restrict a forced choice

These routes do not declare a forced choice. The reviewer sends `tool_choice`
`auto` on both stages, declares no `verdict` tool, and reads each reply as
prose:

- `claude-sonnet-5-5` on `anthropic-messages` answers 400 "are not supported for this model" to `tool_choice`
  `{"type": "any"}` with no `thinking` key (`research/strict-nullable-probe/raw/P3_anthropic_messages_attempt1_request-shape-error.json`).
- Muse answers 400 on all three protocols to a `tool_choice` other than `auto`
  (`research/provider-errors/README.md`, "Unsupported `tool_choice`"), so `none` is refused there too.
- Bedrock Converse has no `none` (`research/bedrock-converse-probe/README.md`), so a `none` declaration is read as `auto` there.
- No `bedrock-converse` model is declared `forced`: Converse has no `none`,
  so a forced model would still be offered the tool with `auto` in the first
  stage.

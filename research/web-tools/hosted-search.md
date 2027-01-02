# Hosted-search probe (#1648)

Probed 2026-10-16 for issue #1648: which listed model ids accept the vendor-hosted search tool. No keys, account data or response bodies are recorded here.

## Method

One request per listed model id: 43 ids on `openai-responses` with one `web_search` tool, and 8 ids on `google-generative-ai` with one `google_search` tool. Each request also carried one function tool, so accepting the search tool is distinct from accepting tools at all. Gemini requests set `includeServerSideToolInvocations`. A request that failed with 429, a 5xx status or a timeout was retried, up to 3 attempts per id; no id needed a retry (every row below shows 1 attempt in the source data). `accepted` means the request returned 200 with the search tool in play; `refused` means the vendor rejected the search tool for that id; `unreachable` means the model id itself was never reached (404 or 403 for the id), so the search tool was not tested on that id. No id was inconclusive.

Result: 30 of the 43 `openai-responses` ids accepted `web_search` (6 refused, 7 unreachable), and 4 of the 8 `google-generative-ai` ids accepted `google_search` (4 refused). A refused or unreachable id stays unmarked in the provider table.

## Results

| model | family | result | HTTP status | error code |
| --- | --- | --- | --- | --- |
| `gpt-4` | openai-responses | refused | 400 | invalid_request_error |
| `gpt-4-turbo` | openai-responses | refused | 400 | invalid_request_error |
| `gpt-4.1` | openai-responses | accepted | 200 | no code in body |
| `gpt-4.1-mini` | openai-responses | accepted | 200 | no code in body |
| `gpt-4.1-nano` | openai-responses | refused | 400 | invalid_request_error |
| `gpt-4o` | openai-responses | accepted | 200 | no code in body |
| `gpt-4o-2024-05-13` | openai-responses | accepted | 200 | no code in body |
| `gpt-4o-2024-08-06` | openai-responses | accepted | 200 | no code in body |
| `gpt-4o-2024-11-20` | openai-responses | accepted | 200 | no code in body |
| `gpt-4o-mini` | openai-responses | accepted | 200 | no code in body |
| `gpt-5` | openai-responses | accepted | 200 | no code in body |
| `gpt-5-mini` | openai-responses | accepted | 200 | no code in body |
| `gpt-5-nano` | openai-responses | accepted | 200 | no code in body |
| `gpt-5-pro` | openai-responses | accepted | 200 | no code in body |
| `gpt-5.1` | openai-responses | accepted | 200 | no code in body |
| `gpt-5.2` | openai-responses | accepted | 200 | no code in body |
| `gpt-5.2-chat-latest` | openai-responses | unreachable | 404 | model_not_found |
| `gpt-5.2-pro` | openai-responses | accepted | 200 | no code in body |
| `gpt-5.3-chat-latest` | openai-responses | unreachable | 404 | model_not_found |
| `gpt-5.3-codex` | openai-responses | accepted | 200 | no code in body |
| `gpt-5.3-codex-spark` | openai-responses | unreachable | 404 | model_not_found |
| `gpt-5.4` | openai-responses | accepted | 200 | no code in body |
| `gpt-5.4-mini` | openai-responses | accepted | 200 | no code in body |
| `gpt-5.4-nano` | openai-responses | accepted | 200 | no code in body |
| `gpt-5.4-pro` | openai-responses | accepted | 200 | no code in body |
| `gpt-5.5` | openai-responses | accepted | 200 | no code in body |
| `gpt-5.5-pro` | openai-responses | accepted | 200 | no code in body |
| `gpt-5.6-luna` | openai-responses | accepted | 200 | no code in body |
| `gpt-5.6-sol` | openai-responses | accepted | 200 | no code in body |
| `gpt-5.6-terra` | openai-responses | accepted | 200 | no code in body |
| `gpt-6-astra` | openai-responses | accepted | 200 | no code in body |
| `gpt-6-luna` | openai-responses | accepted | 200 | no code in body |
| `gpt-6-sol` | openai-responses | accepted | 200 | no code in body |
| `gpt-6.1-sol` | openai-responses | accepted | 200 | no code in body |
| `gpt-daybreak-blue-latest` | openai-responses | unreachable | 403 | access_program_not_enabled |
| `gpt-daybreak-red-latest` | openai-responses | unreachable | 404 | model_not_found |
| `gpt-realtime-2.1` | openai-responses | unreachable | 404 | model_not_found |
| `o1` | openai-responses | refused | 400 | invalid_request_error |
| `o1-pro` | openai-responses | refused | 400 | invalid_request_error |
| `o3` | openai-responses | accepted | 200 | no code in body |
| `o3-mini` | openai-responses | refused | 400 | invalid_request_error |
| `o3-pro` | openai-responses | unreachable | 404 | model_not_found |
| `o4-mini` | openai-responses | accepted | 200 | no code in body |
| `deep-research-max-preview-04-2026` | google-generative-ai | refused | 400 | INVALID_ARGUMENT |
| `deep-research-preview-04-2026` | google-generative-ai | refused | 400 | INVALID_ARGUMENT |
| `gemini-3.1-flash-lite-image` | google-generative-ai | refused | 400 | INVALID_ARGUMENT |
| `gemini-3.1-flash-live-preview` | google-generative-ai | refused | 400 | INVALID_ARGUMENT |
| `gemini-flash-latest` | google-generative-ai | accepted | 200 | no code in body |
| `gemini-flash-lite-latest` | google-generative-ai | accepted | 200 | no code in body |
| `gemma-4-26b-a4b-it` | google-generative-ai | accepted | 200 | no code in body |
| `gemma-4-31b-it` | google-generative-ai | accepted | 200 | no code in body |

The 10 existing Gemini `google_search` marks from #654 keep their rows and were not re-probed, so they have no per-model record here.

## Codex (`providers/codex`), 2027-01-01

Method: `fiber ask` (1.3.0-nightly.20270101, `providers/codex` from d3e25165850b) through its own sign-in, one prompt per listed model asking for one web search. HTTP status was not recorded.

Run 1, with `web_search` set and no `extra_body`: 9 of 9 turns completed, each with `{"type":"web_search"}` declared and one `web_search_call` with status `completed`. `tool_call_completed` held no URL in 9 of 9.

Run 2, with `extra_body.include` also set to `reasoning.encrypted_content` and `web_search_call.action.sources`: 9 of 9 turns completed, 1 search each, with these URL counts logged.

| model | URLs |
| --- | --- |
| `gpt-6.3-astra` | 13 |
| `gpt-6.2-astra` | 12 |
| `gpt-6.2-sol` | 12 |
| `gpt-6.1-terra` | 15 |
| `gpt-6.1-sol` | 12 |
| `gpt-6-astra` | 12 |
| `gpt-6-sol` | 12 |
| `gpt-6-luna` | 16 |
| `gpt-5.6-luna` | 12 |

The first three logged 0 URLs when only `codex.lua` had the `include`, and 12 to 13 once `codex.json` had it too, so both places need it.

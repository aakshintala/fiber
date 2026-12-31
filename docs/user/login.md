# Signing in

Run `fiber` and pick a provider: with nothing configured, the terminal opens sign-in itself, then the model picker (`docs/tui.md`, "First run"). For scripts and machines without a terminal, `fiber login` stays the scriptable route to the same sign-ins.

Fiber 1.0.0 ships ten first-party providers: Anthropic, OpenAI, Gemini API, ChatGPT/codex, OpenRouter, OpenCode Go and Zen, Databricks, muse, AWS Bedrock and Google Vertex. Azure is not built yet. Use `fiber login <provider>` for keys from Anthropic, OpenAI, Gemini API, OpenRouter, Databricks and muse. `fiber login opencode-go` stores the `OPENCODE_API_KEY` shared by OpenCode Go and Zen. `fiber login codex` uses the ChatGPT subscription through a browser or, with `--device`, a device code.

Bedrock and Vertex get credentials from their provider functions, not from a
key Fiber stores. Bedrock uses `AWS_BEARER_TOKEN_BEDROCK`, AWS keys in the
environment, or the AWS CLI's default chain. Vertex uses the active gcloud
configuration or Application Default Credentials. Fiber leaves them out of
the provider lists for `fiber login`, `fiber setup` and `/login`. Direct
`fiber login bedrock` or `fiber login vertex` returns a usage error with that
provider's authentication guidance. Fiber does not ask for or store a key. See
[Protocols and providers](../model-routing.md#protocols-and-providers),
[Logging in](../model-routing.md#logging-in), and
[Keys, tokens and OAuth](../model-routing.md#keys-tokens-and-oauth) for details.

## codex

`fiber login codex` signs in with the ChatGPT subscription through the browser. On a machine without a browser, add `--device` to sign in with a device code instead. For a provider that logs in with a key, `--device` is refused before anything is asked. The full flag list is [Commands and flags](../invocation.md).

codex is a subscription login. The reviewer prompt below still applies to it.

## opencode-go

`fiber login opencode-go` stores the OpenCode key from `OPENCODE_API_KEY`. OpenCode Go and OpenCode Zen share this stored credential, so signing in once covers both. Muse is a separate provider and uses its own key.

## Labels

`fiber login <provider> --as <label>` stores the credential under that label. Without `--as`, the label is the account's email when the login reveals one, and `default` otherwise. A login whose label is already stored is refused, and the message names `--as`. The first label a provider stores becomes its default.

`fiber logout <provider>` deletes a stored key; with several labels it needs `--as` or `--all`.

`fiber login <name>` also stores an extension's secret, and no command deletes one. To delete it, remove its file `credentials/<name>` in Fiber home. The rules are [Secrets](../configuration.md#secrets).

## After the key is stored

When the provider serves each account from its own host, the login asks for that host after the key is stored and before the reviewer, and saves it globally. The login asks which model reviews that provider's calls, with the saved pick preselected, else the package default. It lists the provider's recommended models, then `Other… (type to filter)`, which lists every model; typing part of a model name narrows the list. The pick is saved per provider. Without a terminal the credential is stored and nothing is asked.

When model discovery runs after key login, Fiber reports an HTTP 401 from the provider's `models()` callback as `Rejected key for <provider> under label <label>`. The credential stays stored, and login exits 1 (`authentication_failed`). Other discovery failures stay generic. A cached model list does not trigger a request.

## From inside the terminal

`/login` signs in from the terminal with the same flow as `fiber login`: a provider list, then a browser wait, a device-code step, or a key entry, then the same reviewer step. The steps are [Logging in](../tui.md).

`/logout` deletes a stored key from the terminal with the same steps as `fiber logout`: a label list, a confirm naming the provider and label, then the removed line. The steps are [Logging out](../tui.md).

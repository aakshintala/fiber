# Open agent protocols: A2A, AP2, UCP and MCP

Which open agent protocols the v0.0.2 runtime should speak, in which direction,
and where each sits on the map's layers (runs, coordination, apps). Answers
[#5748](https://github.com/aakshintala/fiber/issues/5748), part of
[#5736](https://github.com/aakshintala/fiber/issues/5736). Probed on
2026-12-07 from specs, official repositories and governing-body pages. Anything
not confirmed from a primary source is marked **unverified**.

## UCP is the Universal Commerce Protocol

The ticket says "confirm which protocol this is first". Confirmed from the
protocol's own repository and site:

- Repository `Universal-Commerce-Protocol/ucp`: "Specification and
  documentation for the Universal Commerce Protocol (UCP)"; site `ucp.dev`.
- Its README: "An open standard enabling interoperability between various
  commerce entities". Its roles are platforms (AI agents and apps),
  businesses, payment service providers and credential providers.
- AP2's own spec names it: "AP2 is designed explicitly to be compatible with
  the Universal Commerce Protocol (UCP)" (`docs/ap2/specification.md`).

Other candidates: none found. A search for the full name gave only this
protocol. That Google and Shopify co-developed it comes from search results
naming Google's developer blog and Shopify's engineering blog; **unverified**,
since the posts weren't read.

## Summary

| | MCP | A2A | AP2 | UCP |
|---|---|---|---|---|
| What | Agent to tools and context | Agent to agent (opaque peers) | Proof an agent may pay: signed mandates | Commerce: discover, check out, order |
| Governance | Linux Foundation project ("a Series of LF Projects, LLC"), in the Agentic AI Foundation. Maintainers sit as individuals, no company seats | Linux Foundation project; Technical Steering Committee of nine company seats. Shown as part of the Agentic AI Foundation | Google's `google-agentic-commerce` org. Standardisation continues in FIDO Alliance working groups | `Universal-Commerce-Protocol` org. Governing Council and domain tech councils, company seats (Google, Shopify, Stripe, Amazon, Meta and others). No foundation found |
| Version | Spec `2026-07-28` (stateless rewrite; `2025-11-25` before) | v1.0.1 (2026-05-28); v1.0.0 2026-03-12 | v0.2.0 (2026-04-28); v0.1.0 2025-09-16 | `2026-08-25` (date-versioned); also `2026-04-08`, `2026-01-11` |
| Maturity | Widest use; dated revisions | 1.0, but 0.x broke often (Agent Card URL moved in 0.3.0) | Pre-1.0. Repo calls itself "code samples and demos" beside the spec | Dated releases, no 1.0 claim |
| Licence | Apache-2.0 for new code and specs, CC-BY-4.0 for docs; older contributions stay MIT during a relicensing | Apache-2.0 | Apache-2.0 | Apache-2.0 |
| Rust | Official `rmcp` 3.12.1 (client and server), implements `2026-07-28` | Official `a2a-rs`, crate `a2a-lf` 0.4.3 (client and server, protocol v1) | None. SDK is Python; samples Python, Go, Android | Only `ucp-schema` (validator). SDKs are Python and TypeScript |
| Roles | Host, client, server | A2A client, A2A server (remote agent) | Shopping agent, credential provider, merchant, merchant payment processor, trusted surface | Platform, business, payment credential provider |
| Human approval | Host must get consent before any tool call; elicitation (form, URL) | `input-required` and `auth-required` task states; no approval step | Trusted surface signs mandates; human-present and human-not-present modes | `requires_escalation` with `continue_url`; AP2 mandates extension for autonomy |

## MCP

**What.** An open protocol for an LLM application to reach tools, resources and
prompts, over JSON-RPC 2.0 (`modelcontextprotocol.io/specification/latest`).
Hosts start connections, clients are connectors in the host, servers provide
context. Transports: stdio and streamable HTTP.

**Governance, licence.** The repo's governance page: "Model Context Protocol a
Series of LF Projects, LLC", with lead, core and ordinary maintainers who sit as
individuals. The Linux Foundation announced the Agentic AI Foundation on
2025-12-09 with MCP, goose and AGENTS.md as founding projects (press release
found by search; **unverified** beyond the snippet). The LICENSE file says the
project is moving from MIT to Apache-2.0: new code and spec contributions are
Apache-2.0, docs CC-BY-4.0, and contributions without relicensing consent stay
MIT. GitHub reports no single licence.

**Version.** Current spec is `2026-07-28` (release tag on the spec repo, same
date). It differs from the handshake `docs/mcp.md` describes: every request
carries its protocol version and capabilities in `_meta`, and servers declare
theirs in a `server/discover` result. Elicitation rides in an
`InputRequiredResult` on the request that needs it, and the client retries with
the answer. Tasks, Skills over MCP and MCP Apps are optional extensions.

**Auth.** Optional. Over HTTP the client is an OAuth 2.1 client and the server a
resource server. Servers must publish protected-resource metadata (RFC 9728);
clients must send a `resource` parameter (RFC 8707) and use PKCE; client
registration prefers Client ID Metadata Documents, with dynamic registration
deprecated; step-up on `insufficient_scope`. Stdio servers should take
credentials from the environment (`basic/authorization`).

**Human approval.** The spec states principles and says it "cannot enforce
these security principles at the protocol level": hosts "must obtain explicit
user consent before invoking any tool", and tool annotations "should be
considered untrusted, unless obtained from a trusted server". Elicitation lets
a server ask the person mid-call. Form mode must not collect secrets or
payment credentials. URL mode sends the person to a page the client can't
read; the client must show the full URL and get consent before opening it
(`client/elicitation`).

**Fiber today.** ADR 0008 and `docs/mcp.md`: built-in client, stdio and
streamable HTTP, OAuth via `fiber mcp login`, effects read from tool hints.
Believing hints fits the spec's "trusted server" wording because the person
installed the server. `docs/mcp.md` also lists `fiber mcp serve` as a server
for delegates ("Not built yet: see #600"), while ADR 0008 says Fiber serves no
MCP for delegating to Fiber.

**On the map.** Tools for a run: the runs layer. A server would sit one layer
up.

**Recommendation: client, keep (built). Server, not now.** When a server comes,
serve coordination (post to the board, read a thread), not run control. Reason:
premise 4 stops Fiber starting other harnesses, but a harness started a layer
above still needs a way to post, and MCP is the surface every harness already
speaks.

## A2A

**What.** "An open protocol enabling communication and interoperability
between opaque agentic applications" (`a2aproject/A2A` README). A client sends
messages to a remote agent that owns its state and tools. The remote agent
publishes an Agent Card: identity, skills, endpoint, declared security schemes.
Cards can be signed and an authenticated extended card can show more.

**Governance, licence.** Linux Foundation project, governed by a Technical
Steering Committee of nine company seats: Google, Microsoft, Cisco, AWS,
Salesforce, ServiceNow, SAP, IBM, Bloomberg (`GOVERNANCE.md`). The README shows
"Part of the Agentic AI Foundation", and the LF's October 2026 release lists
A2A among AAIF's ten projects. When it joined AAIF: **unverified**. Licence
Apache-2.0.

**Version.** v1.0.0 (2026-03-12, "many breaking spec changes"), v1.0.1
(2026-05-28, spec fixes). Clients send an `A2A-Version` header. Bindings:
JSON-RPC, gRPC and HTTP+JSON carry the same operations. Streaming and push
notifications (webhooks) are declared on the card; extensions are declared on
the card and requested by header.

**Auth.** The card declares the schemes: API key, HTTP auth, OAuth 2.0, OpenID
Connect, mutual TLS. The spec also covers in-task authorization: a task enters
`auth-required` and the client resumes it.

**Human approval.** No separate step. A task can stop in `input-required` or
`auth-required`; the client answers with a new message on the same task and
context. The "life of a task" page names `auth-required` without saying how a
person approves. So approval is the client's own UI, as in Fiber.

**Rust.** `a2aproject/a2a-rs`: core types, async client, an axum server with
REST and JSON-RPC, protobuf types, tonic gRPC and a CLI. Crate `a2a-lf` 0.4.3,
updated 2026-11-26, Apache-2.0. The crate is pre-1.0 though it targets protocol
v1.

**On the map.** Coordination, at its edge. A2A is for peers that don't share a
board. Inside Fiber the layer above asks the hub for a run and gets a handle
(ADR 0012), so Fiber's own roles need none. An A2A server per role or per app
is how an outside agent would call into a factory or an assistant. An A2A
client is a connector an app declares.

**Fiber mapping.** A2A task states line up with a run's: `working`,
`input-required` (an approval or a question, `docs/permissions.md`),
`completed`, `failed`, `canceled`. The Agent Card could be generated from an
app's role definition. Fiber's reviewer, standing rules and credential deny stay
the policy; A2A only carries the question and the answer. An approval answered
over A2A needs "an answer records who gave it" (ADR 0012, gap 8).

**Recommendation: not now. Later, a server adapter in front of the hub, on the
coordination layer; the client side is an app's connector, not core.** Build it
when a second program or organisation needs to call a role. Reason: ADR 0012
promises hub-protocol compatibility only once a second program runs on Fiber,
and A2A is a second public surface to version. Meanwhile keep the hub's run
states a clean superset of A2A's task states.

## AP2

**What.** The Agent Payments Protocol: a security layer for agent-made
payments. It "operates as a security feature within a Commerce Protocol" and is
described as an extension for A2A, MCP and UCP (`docs/ap2/specification.md`,
v0.2).

**Governance, licence, version.** Published by Google's `google-agentic-commerce`
org. The site says standardisation continues in the FIDO Alliance's Agentic
Authentication and Payments working groups; no foundation hosts the repo.
v0.2.0 on 2026-04-28 ("Release of V2"). Apache-2.0.

**Roles.** Shopping agent (agentic), credential provider, merchant, merchant
payment processor, and trusted surface. The trusted surface "MUST be
non-agentic": a surface trusted to get informed user consent before it creates
a user-signed mandate. One entity may play several roles.

**Mandates.** A checkout mandate (what is bought, verified by the merchant) and
a linked payment mandate (the payment, verified by the credential provider,
network and processor), bound to a merchant-signed checkout by a hash. They are
signed credentials with a `vct` schema version such as `mandate.payment.1`.

**Human approval.** Two modes. Human present: the person sees the closed
checkout on a trusted surface and signs it. Human not present: the person signs
open mandates holding constraints (budget, instruments, expiry) and the agent's
public key; the agent then signs the closed mandates within them. The overview:
"Trust in payments is anchored to deterministic, non-repudiable proof of
intent from the user."

**Rust.** None. The SDK is Python (`code/sdk/python/ap2`); samples are Python,
Go and Android.

**On the map.** Apps. A payment is a kind of work in an app, and the trusted
surface is a screen of that app. It is not a run, supervision or coordination
primitive.

**Fiber mapping.** AP2 and Fiber's permissions answer the same question from
opposite sides. A Fiber approval is a local, logged decision with no proof a
third party can check. An AP2 mandate is proof for a merchant. Two points
follow from the spec:

- A Fiber run is the shopping agent, which is agentic by definition. A mandate's
  signature has to come from a surface outside the run and its model, such as a
  passkey or a wallet, never from a process the run can influence.
- A payment stays a standing ask in every app. A human-not-present mandate
  resembles a standing rule with a ceiling and an expiry, but the signing key
  is the person's, not Fiber's, and Fiber's credential deny would cover it.

**Recommendation: not now, and never in core.** If an app needs it, it is that
app's connector with the signing surface outside the run. Reason: pre-1.0, no
Rust library, and the hard parts (trusted surface, key custody, liability) are
the keep list's: credentials, spend, and a change to what a person sees.

## UCP

**What.** The Universal Commerce Protocol: discovery and checkout between a
platform (an agent or app) and a business. A business publishes a profile at
`/.well-known/ucp`; platforms send theirs in a `UCP-Agent` header. Capabilities
have reverse-domain names, such as `dev.ucp.shopping.checkout`, and extensions
name a parent. The two sides negotiate the intersection at shared versions.

**Governance, licence, version.** A Governing Council and per-domain Tech
Councils (Shopping, Food), with members as people from companies: Google,
Shopify, Etsy, Meta, Amazon, Target, Stripe, Salesforce, Wayfair, Microsoft
(`MAINTAINERS.md`, `GOVERNANCE.md`). No foundation found; the LF's AAIF release
doesn't name it. Apache-2.0. Releases `v2026-08-25` (latest) and `v2026-04-08`;
versions are dates.

**Transports.** REST as the core, plus MCP (OpenRPC), A2A (Agent Card) and an
embedded binding. UCP rides on MCP and A2A and doesn't compete with them.

**Auth.** Businesses should authenticate platforms by API key, OAuth 2.0, mTLS
or HTTP Message Signatures (RFC 9421), with keys published in the profile. An
identity-linking capability carries OAuth scopes such as
`dev.ucp.shopping.order:read`. Payments go through payment handlers the
business advertises, which keeps card data away from the agent.

**Human approval.** Checkout status `requires_escalation` means "buyer input is
required" or "buyer review and authorization is required". The business must
send a message with severity `requires_buyer_input` or `requires_buyer_review`
and a `continue_url` (absolute HTTPS) for the person to finish on a trusted
page. The spec says the checkout "has to be finalized manually by the user
through a trusted UI unless the AP2 Mandates extension is supported". AP2
mandates are a UCP extension.

**Rust.** `ucp-schema` only (an Apache-2.0 validator). SDKs are Python and
TypeScript. A Fiber client would be hand-written JSON over HTTPS plus the
schemas.

**On the map.** Apps (a connector). It is the protocol for one domain, shopping
(and food ordering), and has no run or coordination concept.

**Fiber mapping.** `continue_url` is MCP's URL-mode elicitation again: send the
person to a page the agent can't read. `fiber mcp login` already has that
shape for OAuth. `requires_escalation` maps to an approval question. Without
AP2 a purchase always ends with the person, so the keep-list line (a payment is
never the agent's) holds without Fiber doing anything.

**Recommendation: not now. An app's connector at most, as a platform (client)
only, and only up to the `continue_url` handoff.** Reason: Fiber is never a
business, the spec is date-versioned with no 1.0, and its governance is company
seats, not a foundation, so it should enter through one app that needs it, not
the runtime.

## How they fit together

AP2's own text: "Agents use MCP for tools and A2A for collaboration"; UCP
carries commerce over both; AP2 adds mandates to UCP. On Fiber's layers:

| Layer | Protocol | Direction |
|---|---|---|
| runs | MCP | client (built, ADR 0008) |
| supervision | none | hub protocol, versioned privately (ADR 0012, gap 3) |
| coordination | MCP server, later A2A server | later; narrow |
| apps | UCP, AP2, A2A client | connectors an app ships |

## How a person's approval meets each

Fiber's rule: only the person's answer, or a person's standing rule, allows a
reviewed call (`docs/permissions.md`). Each protocol offers one place a
question can land. None approves for the person.

- MCP elicitation and A2A `input-required` map to Fiber's ask, answered by the
  caller. A second person answering needs ADR 0012 gap items 7 and 8 (edited
  arguments, who answered).
- MCP URL mode and UCP `continue_url` leave the agent unable to see what the
  person does. Fiber has this shape today for OAuth login.
- AP2 is the only one that makes a cryptographic record a third party can
  check, and the only one where the key must not be reachable from a run.
- An unattended run can only refuse these questions today (`docs/permissions.md`,
  "Supervised sessions"). An A2A server over a supervised role would answer
  `input-required` with a refusal until a person attaches.

## Open questions

1. `docs/mcp.md` describes the `initialize` handshake. Spec `2026-07-28` is
   stateless (per-request `_meta`, `server/discover`). Does Fiber follow it,
   and when? `rmcp` 3.12.1 supports `2026-07-28` and earlier. This is the one
   protocol change that touches built work.
2. Does the hub protocol take A2A's task states as its own, so a later A2A
   server is a thin adapter? A choice for the hub-protocol ticket.
3. Is `fiber mcp serve` (#600) for coordination only, or run control too? ADR
   0008 and `docs/mcp.md` differ on whether Fiber serves MCP at all.
4. Should any commerce connector wait until the app's permission rules exist?
   A payment is on the keep list of every app, so the rule should come first.
5. When did A2A join AAIF, and is MCP's relicensing to Apache-2.0 complete?
   Both **unverified**; neither changes the recommendations.
6. Could Fiber ever ship AP2's signing surface (a passkey prompt), or is it
   always the person's wallet? A user-visible decision, so the owner's.

## Sources

- MCP: `modelcontextprotocol.io/specification/latest` (spec `2026-07-28`),
  `.../basic/authorization`, `.../client/elicitation`; repos
  `modelcontextprotocol/modelcontextprotocol` (LICENSE,
  `docs/community/governance.mdx`, release tags) and
  `modelcontextprotocol/rust-sdk`; crates.io `rmcp`.
- A2A: `github.com/a2aproject/A2A` (README, `GOVERNANCE.md`, releases);
  `a2a-protocol.org/latest/specification/` and `.../topics/life-of-a-task/`;
  `github.com/a2aproject/a2a-rs`; crates.io `a2a-lf`.
- AAIF: Linux Foundation press releases on the foundation and its four new
  projects (`linuxfoundation.org/press`).
- AP2: `github.com/google-agentic-commerce/AP2` (README, `CHANGELOG.md`,
  `docs/overview.md`, `docs/ap2/specification.md`,
  `docs/ap2/agent_authorization.md`); `ap2-protocol.org`.
- UCP: `github.com/Universal-Commerce-Protocol/ucp` and its `.github` repo
  (`GOVERNANCE.md`, `MAINTAINERS.md`); `ucp.dev/latest/specification/overview/`
  and `.../shopping/checkout/` (each read in part, the first 100,000
  characters); the org's repository list.
- Fiber: `docs/mcp.md`, `docs/permissions.md`, ADR 0008, ADR 0012 (branch
  `docs/adr-0012-runtime`), the map #5736.

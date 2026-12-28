# User-journey coverage

## Gaps, worst harm first

1. **Refusal and confinement across surfaces are not established end to end.**
   A terminal allow-once command and an unattended denial have evidence;
   neither proves that a person refusing a command prevents its side effect.
   The sandbox binary read-denial journey does not by itself prove the write,
   network or crash-restoration boundaries. Remote approval and confinement
   journeys remain unaccounted for. See harm rows 1–4.
2. **Credentials and account identity need more than successful login.** There
   is substantial evidence for protected credential reads, storage, logout,
   provider-error redaction and device-token revocation. The mapped evidence
   does not establish a complete terminal or remote login/switch/billed-turn/
   logout journey, or every secret source and log sink. See rows 5, 11, 13.
3. **Recovery and destructive operations have happy-path evidence, not a
   complete data-loss argument.** Quit/resume, rewind, fork, clear, confirmed and cancelled deletion, archive/resume and dirty-worktree pruning are exercised. Abrupt
   power loss, failed compaction preserving instructions, and an actual binary
   update followed by reopening an old session are gaps in the mapped
   journeys. The update journey replaces the executable with marker bytes;
   it cannot prove session compatibility. See rows 6–10.
4. **Wrong-process stop, background lifetimes and full spending accounting
   are not established by the cited terminal/remote journeys.** Ask waits for
   a background job, delegates return a result, and a budget trip cancels a
   child in binary tests. Those do not establish every surface's cancellation,
   detached-job lifetime, cost display or aggregate accounting. See rows
   12, 14–20. Retry has both terminal and CLI evidence; bounded exhaustion and
   remote recovery still need their own evidence (row 21).
5. **Everyday paths still have surface gaps.** Ordinary prompt/answer is
   covered on all three surfaces. Model selection and image paste have real
   terminal-to-provider evidence. Standing instruction files have no mapped
   binary journey; extension/skill/MCP management, export, settings changes,
   import, installation and diagnostics have the narrower coverage described
   in rows 22–37. A CLI prompt is not a Fiber interactive-terminal journey.

This audit recommends **no deletion**. Small tests that prove harmful odd
cases remain evidence even where a start-to-finish journey is missing. A gap
here is an absent proof in this map, not a demonstrated product bug or proof
that no other test exists.

## The map

* [Real harm](harm.md): all 21 activities, each surface separately, followed
  by an odd-case inventory with proving tests at any level or `none`.
* [Stuck](stuck.md): all 16 activities, each surface separately.
* [Surface contracts](surfaces.md): applicability, source locations, and
  unresolved surface distinctions. `S1`–`S37` in the tables refer here.
* [Search and reading record](reading.md): candidate areas and search terms,
  and the boundary between a real-binary test and an actual user journey.

## How to read it

The list is the ticket body received for t-2469, matching the local
`docs/testing/journeys.md:1`. Source baseline: **de987acc3**. The existing
preliminary draft was continued, with its citations rechecked and its gaps
split by surface; this is not a proposal to change the journey policy.

* **covered**: a read test drives the real program from the activity's start
  to an observable result for the stated ordinary path. Its exact path is
  named; coverage does not imply all variants pass.
* **partly**: real-binary evidence exists, but the row names an unproved
  operation, failure path, surface step, or fixture boundary. Several tests
  can jointly cover operations without being one combined mega-test.
* **not covered**: no qualifying start-to-finish journey was identified in
  the searched candidates for that surface. Lower-level, seeded-state or
  local-driver evidence may still be named. This is deliberately narrower
  than asserting that the repository has no tests for that feature.
* **not applicable**: not a separate action on that surface (for example,
  launching the update command is a command-line action, even from a tty).
* **not verified**: applicability cannot be settled as a whole from the cited
  contracts. The surface notes say what distinction would settle it; do not
  turn this into either supported or unsupported by inference.

**Terminal** means the interactive Fiber terminal and its keys/slash commands.
**Command line** includes setup/login prompts, noninteractive commands and
`fiber ask`, not typing into Fiber's conversation. **Another device** means a
listed/paired hub client or a remote driver; a fixture with separate homes on
one machine can test this without physical devices. A local driver test is
supporting evidence, not proof of WebSocket authentication or remote UI wiring.
Neither SSHing into a host to run a local command nor the shared session engine
implicitly covers the third surface.

Locations are repository-relative `file:line`, naming the test attribute or
function. They identify tests whose bodies were read, not tests guessed from
names. The tables explain assertions and fixture limits. time: not available.
No local JUnit artifact was found in the repository search, and this job has no
GitHub sign-in/artifact access. No artifact download was attempted. No duration
is inferred from a deadline, and no timing is reported as zero.

This research-only change runs no Fiber builds or test suites and changes no
test. Its local checks validate the 37-row inventory, citations, local links
and whitespace. They validate the report's structure, not product behaviour
or the current pass/fail status of the cited tests. The opt-in service tests'
ignored annotations are reported rather than counted as default-suite runs.

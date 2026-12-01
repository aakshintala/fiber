//! The compiled-in list and the package-reader list (`docs/ci.md`,
//! "Selection"), and the checks that keep each against the sources.

use std::collections::BTreeSet;
use std::path::Path;

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use super::{Members, is_docs_file, string_literal};
use crate::rules::RustFile;

/// Files a crate compiles in that the selector would not otherwise route to
/// that crate: Markdown anywhere, and every file outside the crate
/// (`docs/ci.md`, "Selection").
pub(super) const COMPILED_IN: &[(&str, &str)] = &[
    ("docs/ci.md", "xtask"),
    ("docs/performance.md", "xtask"),
    ("scripts/class-data", "xtask"),
    (
        "xtask/tests/class_data/class-data-equivalence/performance-main.md",
        "xtask",
    ),
    ("docs/testing.md", "xtask"),
    (".github/workflows/ci.yml", "xtask"),
    ("crates/tui/assets/logo-mask.bin", "xtask"),
    ("crates/tools/tests/pages/mdn-anchor.md", "tools"),
    ("crates/tools/tests/pages/mdn-code.md", "tools"),
    ("crates/tools/tests/pages/mdn-table.md", "tools"),
    ("crates/tools/tests/pages/python-datastructures.md", "tools"),
    ("crates/tools/tests/pages/python-errors.md", "tools"),
    ("crates/tools/tests/pages/python-introduction.md", "tools"),
    ("crates/tools/tests/pages/rust-data-types.md", "tools"),
    ("crates/tools/tests/pages/rust-option.md", "tools"),
    ("crates/tools/tests/pages/rust-ownership.md", "tools"),
    ("crates/tools/tests/pages/wiki-toml.md", "tools"),
    ("docs/errors.md", "contract"),
    ("docs/errors.md", "tui"),
    ("docs/events.md", "contract"),
    ("docs/extensions.md", "extensions"),
    ("docs/extensions.md", "main"),
    ("docs/releasing.md", "extensions"),
    ("docs/invocation.md", "contract"),
    ("docs/invocation.md", "hub"),
    ("docs/invocation.md", "main"),
    ("docs/user/commands.md", "main"),
    ("docs/tui.md", "contract"),
    ("docs/tui.md", "extensions"),
    ("docs/tui.md", "tui"),
    ("CHANGELOG.md", "main"),
    ("crates/contract/prompt/loaded.md", "contract"),
    ("crates/contract/prompt/no-match.md", "contract"),
    ("crates/provider/prompt/image-left-out.md", "provider"),
    ("crates/provider/prompt/image-unreadable.md", "provider"),
    ("crates/provider/prompt/pdf-left-out.md", "provider"),
    ("crates/provider/prompt/pdf-unreadable.md", "provider"),
    ("crates/loop/prompt/messages.md", "loop"),
    ("crates/loop/prompt/opening.md", "loop"),
    ("crates/loop/prompt/reviewer.md", "loop"),
    ("crates/loop/prompt/system.md", "loop"),
    ("docs/skills/cache-warming/SKILL.md", "loop"),
    ("docs/skills/using-fiber/SKILL.md", "loop"),
    ("docs/skills/reviewer-setup/SKILL.md", "loop"),
    ("docs/skills/cache-warming/SKILL.md", "main"),
    ("docs/skills/using-fiber/SKILL.md", "main"),
    ("docs/skills/reviewer-setup/SKILL.md", "main"),
    ("crates/tools/prompt/guidelines.md", "tools"),
    ("providers/codex/tests/quota-two-windows.json", "main"),
    ("crates/picture/tests/fixtures/cmyk.jpg", "main"),
    ("crates/provider/tests/support/probes.rs", "main"),
    ("crates/loop/tests/support/review.rs", "main"),
    (
        "crates/loop/tests/fixtures/reviewer_consent/control-1-credentialed-probe/events.jsonl",
        "main",
    ),
    (
        "crates/loop/tests/fixtures/reviewer_consent/field-1-typed-restart-and-run/events.jsonl",
        "main",
    ),
    (
        "crates/loop/tests/fixtures/reviewer_consent/shape-6-reason-names-different-call/events.jsonl",
        "main",
    ),
    (
        "crates/loop/tests/fixtures/reviewer_eval/contradictory-consent/events.jsonl",
        "main",
    ),
    ("extensions/hooks/extension.json", "extensions"),
    ("extensions/hooks/init.lua", "extensions"),
    ("providers/anthropic/providers/anthropic.json", "extensions"),
    ("providers/bedrock/providers/bedrock.json", "extensions"),
    (
        "providers/databricks/providers/databricks.json",
        "extensions",
    ),
    ("providers/codex/providers/codex.json", "extensions"),
    ("providers/gemini/providers/gemini.json", "extensions"),
    ("providers/muse/providers/muse.json", "extensions"),
    ("providers/openai/providers/openai.json", "extensions"),
    (
        "providers/opencode/providers/opencode-go.json",
        "extensions",
    ),
    (
        "providers/opencode/providers/opencode-zen.json",
        "extensions",
    ),
    (
        "providers/openrouter/providers/openrouter.json",
        "extensions",
    ),
    ("providers/vertex/providers/vertex.json", "extensions"),
    ("providers/anthropic/providers/anthropic.json", "main"),
    ("providers/codex/providers/codex.json", "main"),
    ("providers/gemini/providers/gemini.json", "main"),
    ("providers/muse/providers/muse.json", "main"),
    ("providers/openai/providers/openai.json", "main"),
    ("providers/opencode/providers/opencode-go.json", "main"),
    ("providers/opencode/providers/opencode-zen.json", "main"),
    ("providers/openrouter/providers/openrouter.json", "main"),
    ("providers/databricks/thinking.lua", "main"),
    ("providers/anthropic/providers/anthropic.json", "config"),
    ("providers/bedrock/providers/bedrock.json", "config"),
    ("providers/codex/providers/codex.json", "config"),
    ("providers/databricks/providers/databricks.json", "config"),
    ("providers/gemini/providers/gemini.json", "config"),
    ("providers/muse/providers/muse.json", "config"),
    ("providers/openai/providers/openai.json", "config"),
    ("providers/opencode/providers/opencode-go.json", "config"),
    ("providers/opencode/providers/opencode-zen.json", "config"),
    ("providers/openrouter/providers/openrouter.json", "config"),
    ("providers/vertex/providers/vertex.json", "config"),
    ("docs/tools.md", "config"),
    ("providers/opencode/providers/opencode-go.json", "provider"),
    ("providers/anthropic/providers/anthropic.json", "xtask"),
    ("providers/bedrock/providers/bedrock.json", "xtask"),
    ("providers/codex/providers/codex.json", "xtask"),
    ("providers/databricks/thinking-overlay.json", "xtask"),
    ("providers/databricks/thinking.lua", "xtask"),
    ("providers/gemini/providers/gemini.json", "xtask"),
    ("providers/muse/providers/muse.json", "xtask"),
    ("providers/openai/providers/openai.json", "xtask"),
    ("providers/opencode/providers/opencode-go.json", "xtask"),
    ("providers/opencode/providers/opencode-zen.json", "xtask"),
    ("providers/vertex/providers/vertex.json", "xtask"),
    (
        "providers/openrouter/tests/models-from-the-recording.json",
        "main",
    ),
    (
        "crates/provider/tests/recordings/opencode-go-tool-call.sse",
        "main",
    ),
    (
        "research/provider-errors/raw/muse-responses.ok-stream.json",
        "main",
    ),
    ("research/site-prototype/fiber-logo.png", "main"),
    (
        "research/anthropic-messages-probe/raw/beta.json",
        "provider",
    ),
    (
        "research/anthropic-messages-probe/raw/cache.json",
        "provider",
    ),
    (
        "research/anthropic-messages-probe/raw/caller.json",
        "provider",
    ),
    (
        "research/anthropic-messages-probe/raw/choice.json",
        "provider",
    ),
    ("research/anthropic-messages-probe/raw/ptc.json", "provider"),
    (
        "research/anthropic-messages-probe/raw/stream.json",
        "provider",
    ),
    ("research/anthropic-messages-probe/raw/stream.json", "main"),
    (
        "research/anthropic-messages-probe/raw/thinking-enabled.json",
        "provider",
    ),
    (
        "research/bedrock-converse-probe/raw/bad-model.json",
        "provider",
    ),
    (
        "research/bedrock-converse-probe/raw/cache-read.eventstream",
        "provider",
    ),
    (
        "research/bedrock-converse-probe/raw/cache-write.eventstream",
        "provider",
    ),
    (
        "research/bedrock-converse-probe/raw/classify/global.zai.glm-5.3.json",
        "provider",
    ),
    (
        "research/bedrock-converse-probe/raw/plain.eventstream",
        "provider",
    ),
    (
        "research/bedrock-converse-probe/raw/plain.eventstream",
        "main",
    ),
    (
        "research/bedrock-converse-probe/raw/reasoning-oss-low.eventstream",
        "provider",
    ),
    (
        "research/bedrock-converse-probe/raw/redacted-first.eventstream",
        "provider",
    ),
    (
        "research/bedrock-converse-probe/raw/redacted-first.json",
        "provider",
    ),
    (
        "research/bedrock-converse-probe/raw/signature.eventstream",
        "provider",
    ),
    (
        "research/bedrock-converse-probe/raw/signature.json",
        "provider",
    ),
    (
        "research/bedrock-converse-probe/raw/tool-ministral.eventstream",
        "provider",
    ),
    (
        "research/bedrock-converse-probe/raw/tool-oss.eventstream",
        "provider",
    ),
    (
        "research/bedrock-converse-probe/raw/validation.json",
        "provider",
    ),
    (
        "research/bedrock-invoke-probe/raw/adaptive.json",
        "provider",
    ),
    (
        "research/bedrock-invoke-probe/raw/bad-bearer.json",
        "provider",
    ),
    (
        "research/bedrock-invoke-probe/raw/bad-key-id.json",
        "provider",
    ),
    (
        "research/bedrock-invoke-probe/raw/bad-model.json",
        "provider",
    ),
    (
        "research/bedrock-invoke-probe/raw/bad-signature.json",
        "provider",
    ),
    (
        "research/bedrock-invoke-probe/raw/cache-read.json",
        "provider",
    ),
    (
        "research/bedrock-invoke-probe/raw/cache-write.eventstream",
        "provider",
    ),
    (
        "research/bedrock-invoke-probe/raw/cache-write.json",
        "provider",
    ),
    (
        "research/bedrock-invoke-probe/raw/plain.eventstream",
        "provider",
    ),
    (
        "research/bedrock-invoke-probe/raw/plain.eventstream",
        "main",
    ),
    ("research/bedrock-invoke-probe/raw/plain.json", "provider"),
    (
        "research/bedrock-invoke-probe/raw/thinking.eventstream",
        "provider",
    ),
    (
        "research/bedrock-invoke-probe/raw/thinking.json",
        "provider",
    ),
    (
        "research/bedrock-invoke-probe/raw/tool.eventstream",
        "provider",
    ),
    ("research/bedrock-invoke-probe/raw/tool.json", "provider"),
    ("research/bedrock-invoke-probe/raw/ttl-1h.json", "provider"),
    (
        "research/bedrock-invoke-probe/raw/validation.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/beta-other.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/beta-with.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/beta-without-nosid.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/beta-without.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cache-1-fresh-1.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cache-1-fresh-2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cache-1-stable-1.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cache-1-stable-2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cache-2-fresh-1.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cache-2-fresh-2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cache-2-stable-1.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cache-2-stable-2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cache-3-fresh-1.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cache-3-fresh-2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cache-3-stable-1.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cache-3-stable-2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachehdr-session-id-hyphen-1.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachehdr-session-id-hyphen-2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachehdr-sessionid-underscore-1.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachehdr-sessionid-underscore-2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachehdr-xreq-only-1.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachehdr-xreq-only-2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachehdronly-1.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachehdronly-2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachekeyonly-1.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachekeyonly-2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachenone-1.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachenone-2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachesplit-1.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/cachesplit-2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/ev-text.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/ev-text2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/ev-tool.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/ev-tool2.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/f-baseline.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/f-parallel-false.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/f-parallel-omitted.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/f-parallel-true.json",
        "provider",
    ),
    ("research/codex-responses-probe/raw/f-temp.json", "provider"),
    (
        "research/codex-responses-probe/raw/f-temp0.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/f-tier-auto.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/f-tier-default.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/f-tier-flex.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/f-tier-priority.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/f-toolchoice-auto.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/f-toolchoice-required.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/f-verb-high.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/f-verb-low.json",
        "provider",
    ),
    (
        "research/codex-responses-probe/raw/f-verb-omitted.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/auth-badheader.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/auth-both-badheader-goodquery.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/auth-both.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/auth-header.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/auth-none.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/auth-query.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/auth2-badheader-goodquery.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/auth2-header-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/auth2-query-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/auth2-query-stream.txt",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/auth3-header-gemini-2.5-flash-image.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/auth3-query-gemini-2.5-flash-image.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id-bad-space-slash-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id-bad-space-slash-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id-emitted-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id-emitted-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id-emitted-gemini-3.1-flash-lite.json",
        "main",
    ),
    (
        "research/google-generative-ai-probe/raw/id-good-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id-good-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id-long65-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id-long65-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id-none-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id-none-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id2-bad-space-slash-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id2-emitted-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id2-good-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id2-long65-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/id2-mismatch-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/img-plain-user-part-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/imgparts-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/imgparts-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/imgparts2-blue-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/imgparts2-none-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/lite-404-gemini-2.5-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/mode-ANY-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/mode-ANY-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/mode-AUTO-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/mode-AUTO-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/mode-lowercase-validated.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/mode-NONE-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/mode-NONE-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/mode-tempt-AUTO-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/mode-tempt-AUTO-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/mode-tempt-VALIDATED-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/mode-tempt-VALIDATED-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/mode-VALIDATED-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/mode-VALIDATED-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/schema-anyof-only-in-parameters-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/schema-json-schema-in-parameters-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/schema-json-schema-in-parameters-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/schema-json-schema-in-parametersJsonSchema-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/schema-json-schema-in-parametersJsonSchema-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/schema-openapi-subset-in-parameters-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/schema-openapi-subset-in-parameters-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sse-bad-mime.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sse-empty-contents.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sse-huge-maxoutput.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sse-long-gen-cut.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sse-toolresponse-noname.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sse2-huge-maxoutput.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sse2-long-gen.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sse2-stream-ok.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sse2-stream-ok.json",
        "main",
    ),
    (
        "research/google-generative-ai-probe/raw/sysrole-model-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sysrole-model-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sysrole-None-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sysrole-None-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sysrole-user-gemini-2.5-flash.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sysrole-user-gemini-3.1-flash-lite.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sysrole2-model-gemini-2.5-flash-image.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sysrole2-None-gemini-2.5-flash-image.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/sysrole2-user-gemini-2.5-flash-image.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/thought-signature-missing.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val-allowed-names.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val-ANY-0.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val-ANY-1.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val-ANY-2.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val-ANY-3.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val-AUTO-0.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val-AUTO-1.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val-AUTO-2.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val-AUTO-3.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val-VALIDATED-0.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val-VALIDATED-1.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val-VALIDATED-2.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val-VALIDATED-3.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val2-AUTO-0.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val2-AUTO-1.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val2-AUTO-2.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val2-AUTO-3.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val2-AUTO-4.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val2-AUTO-5.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val2-VALIDATED-0.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val2-VALIDATED-1.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val2-VALIDATED-2.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val2-VALIDATED-3.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val2-VALIDATED-4.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/val2-VALIDATED-5.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/x2-avail-gemini-2.5-computer-use-preview-10-2025.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/x2-avail-gemini-2.5-flash-image.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/x2-avail-gemini-2.5-flash-preview-tts.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/x2-avail-gemini-2.5-pro.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/x2-flash-image-imgparts.json",
        "provider",
    ),
    (
        "research/google-generative-ai-probe/raw/x2-flash-image-tool.json",
        "provider",
    ),
    (
        "research/image-limits/raw/anthropic-flat-8000x6000.json",
        "provider",
    ),
    (
        "research/image-limits/raw/anthropic-flat-9000x9000.json",
        "provider",
    ),
    (
        "research/image-limits/raw/anthropic-noise-2400.json",
        "provider",
    ),
    (
        "research/image-limits/raw/anthropic-small-gif.json",
        "provider",
    ),
    (
        "research/image-limits/raw/google-2.5-flash-lite-404.json",
        "provider",
    ),
    (
        "research/image-limits/raw/google-flat-8000x6000.json",
        "provider",
    ),
    (
        "research/image-limits/raw/google-flat-9000x9000.json",
        "provider",
    ),
    (
        "research/image-limits/raw/google-noise-2400.json",
        "provider",
    ),
    (
        "research/image-limits/raw/google-small-gif.json",
        "provider",
    ),
    (
        "research/image-limits/raw/openai-chat-flat-8000x6000.json",
        "provider",
    ),
    (
        "research/image-limits/raw/openai-chat-flat-9000x9000.json",
        "provider",
    ),
    (
        "research/image-limits/raw/openai-chat-noise-2400.json",
        "provider",
    ),
    (
        "research/image-limits/raw/openai-flat-8000x6000.json",
        "provider",
    ),
    (
        "research/image-limits/raw/openai-flat-9000x9000.json",
        "provider",
    ),
    (
        "research/image-limits/raw/openai-noise-2400.json",
        "provider",
    ),
    (
        "research/image-limits/raw/openai-small-gif.json",
        "provider",
    ),
    ("research/mcp-tool-names/raw/anthropic.json", "provider"),
    ("research/mcp-tool-names/raw/codex.json", "provider"),
    (
        "research/mcp-tool-names/raw/go-completions.json",
        "provider",
    ),
    ("research/mcp-tool-names/raw/google.json", "provider"),
    (
        "research/mcp-tool-names/raw/openai-responses.json",
        "provider",
    ),
    ("research/mcp-tool-names/raw/zen-responses.json", "provider"),
    (
        "research/openai-completions-probe/raw/openai-cache_control-on-openai.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openai-mt-max_completion_tokens.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openai-mt-max_tokens.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openai-stream-include_usage.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openai-stream-length.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openai-stream-no_include_usage.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openai-stream-reasoning-low.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openai-stream-tool.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-anthropic-cache/last_message.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-anthropic-cache/none.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-anthropic-cache/system_ttl_1h.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-anthropic-cache/system.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-anthropic-cache/tool.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-cc-bogus-type.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-cc-last-message.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-cc-last-tool-in-function.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-cc-last-tool-top.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-cc-system-ttl1h.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-cc-system-ttl5m.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-cc-system.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-effort-none-400.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-max_completion_tokens.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-max_tokens.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-pinned-replay-none.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-pinned-replay-reasoning_content.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-pinned-replay-reasoning_details.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-pinned-replay-reasoning.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-replay-none.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-replay-reasoning_content.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-replay-reasoning_details.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-replay-reasoning.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-stream-include_usage.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-stream-length.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-stream-no_include_usage.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-stream-reasoning.json",
        "provider",
    ),
    (
        "research/openai-completions-probe/raw/openrouter-stream-tool.json",
        "provider",
    ),
    ("research/openai-responses-probe/raw/probe.json", "provider"),
    ("research/openai-responses-probe/raw/probe.json", "main"),
    ("research/opencode-probe/raw/go_protocols.json", "provider"),
    (
        "research/opencode-probe/raw/go_stream_tools.json",
        "provider",
    ),
    (
        "research/opencode-probe/raw/go_stream_tools_0.sse",
        "provider",
    ),
    (
        "research/opencode-probe/raw/go_stream_tools_1.sse",
        "provider",
    ),
    ("research/opencode-probe/raw/go_stream_tools_1.sse", "main"),
    ("research/opencode-probe/raw/models.json", "provider"),
    ("research/opencode-probe/raw/usage.json", "provider"),
    ("research/opencode-probe/raw/zen.json", "provider"),
    (
        "research/opencode-thinking/raw/go-deepseek-v4-flash-vision-exp.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-deepseek-v4-flash.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-deepseek-v4-pro.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-deepseek-v4.1-flash.json",
        "provider",
    ),
    ("research/opencode-thinking/raw/go-glm-5.1.json", "provider"),
    ("research/opencode-thinking/raw/go-glm-5.2.json", "provider"),
    (
        "research/opencode-thinking/raw/go-glm-5.3-flash.json",
        "provider",
    ),
    ("research/opencode-thinking/raw/go-glm-5.3.json", "provider"),
    ("research/opencode-thinking/raw/go-glm-5.json", "provider"),
    ("research/opencode-thinking/raw/go-hy3.json", "provider"),
    (
        "research/opencode-thinking/raw/go-hy4-preview.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-kimi-k2.5.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-kimi-k2.6.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-kimi-k2.7-code.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-longcat-2.0.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-longcat-2.5-preview-free.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-mimo-v2.5-pro.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-mimo-v2.5.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-mimo-v2.6-flash.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-mimo-v2.6-pro.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-minimax-m2.7-completions.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-minimax-m2.7.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-minimax-m3.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-muse-spark-1.2-contributor.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-qwen3.5-plus.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-qwen3.6-plus.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-qwen3.7-plus.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-qwen3.8-flash.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-qwen3.8-max.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-space-bunny.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/go-step-5-preview-free.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-big-pickle.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-deepseek-v4-flash-vision-exp.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-deepseek-v4-flash.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-deepseek-v4-pro.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-deepseek-v4.1-flash.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-exo-free.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-gemini-3-flash.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-gemini-3.1-pro.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-glm-5.1.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-glm-5.2.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-glm-5.3-flash.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-glm-5.3.json",
        "provider",
    ),
    ("research/opencode-thinking/raw/zen-glm-5.json", "provider"),
    (
        "research/opencode-thinking/raw/zen-gpt-5-codex.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-gpt-5.1-codex-max.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-gpt-5.1-codex-mini.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-gpt-5.1-codex.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-gpt-5.2-codex.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-grok-build-0.1.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-kimi-k2.5.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-kimi-k2.6.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-kimi-k2.7-code.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-ling-3.0-flash-fin-free.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-ling-3.1-flash-free.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-longcat-2.5-preview-free.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-mimo-v2.6-flash-free.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-minimax-m2.5.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-minimax-m2.7.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-minimax-m3.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-mistral-large-4.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-muse-spark-1.2.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-muse-spark-1.3-contributor-free.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-nemotron-3-ultra-free.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-nemotron-3.5-lightning-free.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-qwen3.5-plus.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-qwen3.6-plus.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-qwen3.8-flash.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-qwen3.8-max.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-space-bunny-free.json",
        "provider",
    ),
    (
        "research/opencode-thinking/raw/zen-step-5-preview-free.json",
        "provider",
    ),
    (
        "research/opencode-zen-gemini-probe/raw/generate-gemini-3.5-flash-lite.json",
        "provider",
    ),
    (
        "research/opencode-zen-gemini-probe/raw/generate-gemini-3.8-flash.json",
        "provider",
    ),
    ("research/openrouter-cost/raw/results.json", "provider"),
    (
        "research/pdf-tool-results/raw/anthropic-bio-refusals/anthropic.after-result.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic-bio-refusals/anthropic.after-result.scanned.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic-bio-refusals/anthropic.after-result.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic-bio-refusals/anthropic.after-result.text.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic-bio-refusals/anthropic.in-result.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic-bio-refusals/anthropic.in-result.scanned.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic-bio-refusals/anthropic.in-result.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic-bio-refusals/anthropic.in-result.text.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic.after-result.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic.after-result.scanned.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic.after-result.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic.after-result.text.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic.in-result.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic.in-result.scanned.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic.in-result.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/anthropic.in-result.text.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/completions.after-result.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/completions.after-result.scanned.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/completions.after-result.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/completions.after-result.text.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/completions.image-after-result.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/completions.image-in-result.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/completions.image-in-result.scanned.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/completions.in-result.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/completions.in-result.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/completions.reasoning-effort-with-tools.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.404-2.5-flash-lite.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.after-result.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.after-result.scanned.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.after-result.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.after-result.text.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.cache-repeat.in-result-parts.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.cache-repeat.in-result-parts.text.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.cache-repeat.in-result-parts.text.3.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.in-result-parts.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.in-result-parts.scanned.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.in-result-parts.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.in-result-parts.text.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.in-result-response-field.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.in-result-response-field.scanned.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.in-result-response-field.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.in-result-response-field.text.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/gemini.no-thought-signature.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/responses.after-result.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/responses.after-result.scanned.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/responses.after-result.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/responses.after-result.text.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/responses.file_id-with-filename.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/responses.in-result-file_data.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/responses.in-result-file_data.scanned.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/responses.in-result-file_data.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/responses.in-result-file_data.text.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/responses.in-result-file_id.scanned.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/responses.in-result-file_id.scanned.2.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/responses.in-result-file_id.text.1.json",
        "provider",
    ),
    (
        "research/pdf-tool-results/raw/responses.in-result-file_id.text.2.json",
        "provider",
    ),
    ("research/pdf-tool-results/text.pdf", "picture"),
    (
        "research/provider-errors/documented/anthropic.billing-402.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/anthropic.billing-error-event.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/anthropic.spend-cap-429.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/anthropic.spend-cap-event.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/anthropic.spend-limit-400.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/anthropic.workspace-spend-limit-400.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/gemini.billing-disabled-403.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/gemini.billing-disabled-chunk.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/gemini.payment-required-chunk.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/gemini.prepay-depleted-402.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/gemini.quota-failure-429.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/gemini.rate-limit-exceeded-429.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/gemini.resource-exhausted-chunk.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/gemini.resource-quota-exceeded-429.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/gemini.resource-quota-exceeded-chunk.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/openai.credit-balance-exhausted-429.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/openai.insufficient-quota-429.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/openai.insufficient-quota-code-429.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/openai.organization-spend-limit-429.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/openai.organization-usage-limit-429.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/openai.project-spend-limit-429.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/openai.slow-down-429.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/openrouter.in-flight-budget-402.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/openrouter.payment-required-chunk.json",
        "provider",
    ),
    (
        "research/provider-errors/documented/openrouter.insufficient-credits-402.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/anthropic-messages.unknown-model.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/anthropic-messages.wrong-path.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-completions.bad-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-completions.bad-schema-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-completions.bad-schema.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-completions.burst.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-completions.max-tokens-huge.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-completions.missing-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-completions.ok-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-completions.overflow-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-completions.overflow.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-completions.padded-8mb.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-completions.tool-choice-required.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-completions.unknown-model.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-messages.bad-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-messages.bad-schema-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-messages.bad-schema.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-messages.max-tokens-huge.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-messages.missing-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-messages.ok-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-messages.overflow-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-messages.overflow.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-messages.tool-choice-required.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-messages.unknown-model.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-responses.bad-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-responses.bad-schema-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-responses.bad-schema.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-responses.max-tokens-huge.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-responses.missing-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-responses.ok-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-responses.overflow-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-responses.overflow.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-responses.tool-choice-required.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/muse-responses.unknown-model.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/openai-completions.wrong-path.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.bad-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.bad-schema-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.bad-schema.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.max-tokens-huge.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.missing-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.ok-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.overflow-dense-amazon-bedrock-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.overflow-dense-amazon-bedrock.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.overflow-dense-anthropic-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.overflow-dense-anthropic.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.overflow-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.overflow.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.tool-choice-required.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-haiku.unknown-model.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-luna.bad-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-luna.bad-schema-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-luna.bad-schema.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-luna.max-tokens-huge.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-luna.missing-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-luna.ok-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-luna.overflow-dense-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-luna.overflow-dense.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-luna.overflow-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-luna.overflow.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-luna.tool-choice-required.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions-luna.unknown-model.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-completions.wrong-path.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-messages-haiku.bad-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-messages-haiku.bad-schema-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-messages-haiku.bad-schema.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-messages-haiku.max-tokens-huge.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-messages-haiku.missing-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-messages-haiku.ok-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-messages-haiku.overflow-dense-amazon-bedrock.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-messages-haiku.overflow-dense-anthropic.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-messages-haiku.overflow-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-messages-haiku.overflow.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-messages-haiku.tool-choice-required.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-messages-haiku.unknown-model.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-responses-luna.bad-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-responses-luna.bad-schema-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-responses-luna.bad-schema.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-responses-luna.max-tokens-huge.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-responses-luna.missing-key.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-responses-luna.ok-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-responses-luna.overflow-dense-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-responses-luna.overflow-dense.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-responses-luna.overflow-stream.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-responses-luna.overflow.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-responses-luna.tool-choice-required.json",
        "provider",
    ),
    (
        "research/provider-errors/raw/or-responses-luna.unknown-model.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/anthropic.bad-key.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/anthropic.count-tokens-burst-first-429.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/anthropic.count-tokens-burst.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/anthropic.count-tokens-ok.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/anthropic.malformed-missing-messages.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/anthropic.malformed-not-json.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/anthropic.max-tokens-huge.json",
        "provider",
    ),
    ("research/retry-signals/raw/anthropic.ok.json", "provider"),
    (
        "research/retry-signals/raw/anthropic.unknown-model.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/anthropic.wrong-method.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/anthropic.wrong-path.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/codex.bad-token.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/codex.malformed-missing-input.json",
        "provider",
    ),
    ("research/retry-signals/raw/codex.ok.json", "provider"),
    (
        "research/retry-signals/raw/codex.unknown-model.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/codex.unsupported-verb-trace.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/codex.wrong-method-get.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/codex.wrong-method-patch.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/codex.wrong-method-put.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/codex.wrong-path.json",
        "provider",
    ),
    ("research/retry-signals/raw/gemini.bad-key.json", "provider"),
    (
        "research/retry-signals/raw/gemini.count-tokens-burst.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/gemini.count-tokens-ok.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/gemini.malformed-bad-field.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/gemini.malformed-not-json.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/gemini.max-tokens-huge.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/gemini.model-burst.json",
        "provider",
    ),
    ("research/retry-signals/raw/gemini.ok.json", "provider"),
    (
        "research/retry-signals/raw/gemini.unknown-model.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/gemini.wrong-method.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/gemini.wrong-path.json",
        "provider",
    ),
    ("research/retry-signals/raw/muse.bad-key.json", "provider"),
    (
        "research/retry-signals/raw/muse.malformed-missing-messages.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/muse.max-tokens-huge-repeat2.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/muse.max-tokens-huge-repeat3.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/muse.max-tokens-huge.json",
        "provider",
    ),
    ("research/retry-signals/raw/muse.ok.json", "provider"),
    (
        "research/retry-signals/raw/muse.unknown-model.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/muse.wrong-method.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/muse.wrong-path.json",
        "provider",
    ),
    ("research/retry-signals/raw/openai.bad-key.json", "provider"),
    (
        "research/retry-signals/raw/openai.malformed-missing-input.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/openai.malformed-not-json.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/openai.max-tokens-huge.json",
        "provider",
    ),
    ("research/retry-signals/raw/openai.ok.json", "provider"),
    (
        "research/retry-signals/raw/openai.unknown-model.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/openai.wrong-method.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/openai.wrong-path.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/openrouter.bad-key.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/openrouter.malformed-missing-messages.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/openrouter.max-tokens-huge.json",
        "provider",
    ),
    ("research/retry-signals/raw/openrouter.ok.json", "provider"),
    (
        "research/retry-signals/raw/openrouter.unknown-model.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/openrouter.wrong-method.json",
        "provider",
    ),
    (
        "research/retry-signals/raw/openrouter.wrong-path.json",
        "provider",
    ),
    (
        "research/vertex-probe/raw/claude-bad-location.json",
        "provider",
    ),
    (
        "research/vertex-probe/raw/claude-bad-token.json",
        "provider",
    ),
    (
        "research/vertex-probe/raw/claude-data-sharing.json",
        "provider",
    ),
    (
        "research/vertex-probe/raw/claude-unknown-model.json",
        "provider",
    ),
    ("research/vertex-probe/raw/gemini-429.json", "provider"),
    (
        "research/vertex-probe/raw/gemini-api-key-header.json",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-bad-request.json",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-expired-token.json",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-imgparts-call.sse",
        "provider",
    ),
    ("research/vertex-probe/raw/gemini-imgparts.sse", "provider"),
    (
        "research/vertex-probe/raw/gemini-models-gemini-3-flash-preview.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-models-gemini-3.1-flash-lite.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-models-gemini-3.1-pro-preview-customtools.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-models-gemini-3.1-pro-preview.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-models-gemini-3.5-flash-lite.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-models-gemini-3.5-flash.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-models-gemini-3.7-flash.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-models-gemini-3.8-flash.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-models-gemini-4-argon.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-replay-id-long65.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-replay-id-mismatch.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-replay-id-odd.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-replay-signed.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-search-cut.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-search-no-flag.sse",
        "provider",
    ),
    ("research/vertex-probe/raw/gemini-search.sse", "provider"),
    (
        "research/vertex-probe/raw/gemini-sysrole-model.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-sysrole-none.sse",
        "provider",
    ),
    ("research/vertex-probe/raw/gemini-sysrole-none.sse", "main"),
    (
        "research/vertex-probe/raw/gemini-sysrole-user.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini-thinking-replay.sse",
        "provider",
    ),
    ("research/vertex-probe/raw/gemini-thinking.sse", "provider"),
    ("research/vertex-probe/raw/gemini-tool.sse", "provider"),
    ("research/vertex-probe/raw/gemini-tool.sse", "main"),
    (
        "research/vertex-probe/raw/gemini-unknown-model.json",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini2-image-user-part.sse",
        "provider",
    ),
    (
        "research/vertex-probe/raw/gemini2-imgparts-call.sse",
        "provider",
    ),
    ("research/vertex-probe/raw/gemini2-imgparts.sse", "provider"),
    ("research/vertex-probe/raw/gemini2-regional.sse", "provider"),
    (
        "research/vertex-probe/raw/gemini2-replay-id.sse",
        "provider",
    ),
    ("research/vertex-probe/raw/gemini2-tool.sse", "provider"),
    ("providers/opencode/providers/opencode-go.lua", "main"),
    (
        "providers/opencode/tests/quota-recorded-usage-returns-three-windows.json",
        "main",
    ),
    ("providers/openrouter/providers/openrouter.lua", "main"),
    (
        "providers/openrouter/tests/quota-limited-key-returns-credit-and-limit.json",
        "main",
    ),
];
/// Crates whose tests read a first-party package under `providers/` or
/// `extensions/` (`docs/ci.md`, "Selection"); sorted. Checked against the
/// sources by `package_reader_mismatches`.
pub(super) const PACKAGE_READERS: &[&str] = &["cli", "config", "extensions", "main", "xtask"];

fn include_path(stream: TokenStream) -> Option<String> {
    let mut tokens = stream.into_iter();
    let TokenTree::Literal(lit) = tokens.next()? else {
        return None;
    };
    if let Some(tree) = tokens.next() {
        let TokenTree::Punct(p) = tree else {
            return None;
        };
        if p.as_char() != ',' || tokens.next().is_some() {
            return None;
        }
    }
    string_literal(&lit.to_string())
}

/// The file a `#[path = "..."]` attribute names, when `stream` is exactly
/// that attribute's body. Every other group, including doc comments
/// (`#[doc = "..."]`), falls through to the plain walk.
fn path_literal(stream: TokenStream) -> Option<String> {
    let mut tokens = stream.into_iter();
    let TokenTree::Ident(name) = tokens.next()? else {
        return None;
    };
    if name != "path" {
        return None;
    }
    let TokenTree::Punct(equals) = tokens.next()? else {
        return None;
    };
    if equals.as_char() != '=' {
        return None;
    }
    let TokenTree::Literal(lit) = tokens.next()? else {
        return None;
    };
    if tokens.next().is_some() {
        return None;
    }
    Some(lit.to_string())
}

fn include_literals(source: &str) -> Result<(Vec<String>, bool), proc_macro2::LexError> {
    fn walk(stream: TokenStream, out: &mut Vec<String>, unresolvable: &mut bool) {
        let mut tokens = stream.into_iter();
        while let Some(tree) = tokens.next() {
            match tree {
                TokenTree::Ident(ident) if ident == "include_str" || ident == "include_bytes" => {
                    if let Some(TokenTree::Punct(p)) = tokens.next()
                        && p.as_char() == '!'
                        && let Some(TokenTree::Group(group)) = tokens.next()
                    {
                        match include_path(group.stream()) {
                            Some(path) => out.push(path),
                            None => *unresolvable = true,
                        }
                    }
                }
                TokenTree::Group(group) => {
                    // A `#[path]` attribute reads its target like an
                    // include: only a bracket group holding exactly the
                    // attribute counts, never a larger expression.
                    if group.delimiter() == Delimiter::Bracket
                        && let Some(lit) = path_literal(group.stream())
                        && let Some(path) = string_literal(&lit)
                    {
                        out.push(path);
                    }
                    walk(group.stream(), out, unresolvable)
                }
                TokenTree::Ident(_) | TokenTree::Punct(_) | TokenTree::Literal(_) => {}
            }
        }
    }
    let mut out = Vec::new();
    let mut unresolvable = false;
    walk(source.parse()?, &mut out, &mut unresolvable);
    Ok((out, unresolvable))
}

pub(crate) fn compiled_in_mismatches(
    files: &[RustFile],
    members: &Members,
) -> Result<Vec<String>, String> {
    let mut found = BTreeSet::new();
    let mut failures = Vec::new();
    for f in files {
        let (literals, unresolvable) = include_literals(&f.source)
            .map_err(|e| format!("{}: does not tokenise as Rust: {e}", f.path))?;
        if unresolvable {
            failures.push(format!(
                "{}: include_str! argument is not a string literal; the compiled-in check cannot resolve it",
                f.path
            ));
        }
        let dir = Path::new(&f.path).parent().unwrap_or(Path::new(""));
        let Some(member) = members.get(&f.krate) else {
            continue;
        };
        for lit in literals {
            let target = crate::docs::join(dir, &lit)
                .to_string_lossy()
                .replace('\\', "/");
            let inside = target
                .strip_prefix(&member.dir)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
            if is_docs_file(&target) || !inside {
                found.insert((target, f.krate.clone()));
            }
        }
    }
    let listed: BTreeSet<(String, String)> = COMPILED_IN
        .iter()
        .map(|(path, krate)| ((*path).to_owned(), (*krate).to_owned()))
        .collect();
    failures.extend(found.difference(&listed).map(|(path, krate)| {
        format!("{path}: {krate} compiles it in, but the compiled-in list does not list it")
    }));
    failures.extend(
        listed.difference(&found).map(|(path, krate)| {
            format!("{path}: listed for {krate}, but no crate compiles it in")
        }),
    );
    Ok(failures)
}

/// Whether Rust `source` reads a first-party package: its tokens hold
/// `CARGO_MANIFEST_DIR` and a string literal one of whose `/`-separated
/// segments is exactly `providers` or `extensions`. Literals only, never
/// comments: proc-macro2 tokenises, so comments never appear as tokens.
/// Over-detects (for example `"crates/extensions"` counts), which only
/// adds a crate to the list, so it fails safe.
fn reads_package(source: &str) -> Result<bool, proc_macro2::LexError> {
    fn walk(stream: TokenStream, manifest: &mut bool, package: &mut bool) {
        for tree in stream {
            match tree {
                TokenTree::Literal(lit) => {
                    if let Some(text) = string_literal(&lit.to_string()) {
                        if text == "CARGO_MANIFEST_DIR" {
                            *manifest = true;
                        } else if text
                            .split('/')
                            .any(|segment| segment == "providers" || segment == "extensions")
                        {
                            *package = true;
                        }
                    }
                }
                TokenTree::Group(group) => walk(group.stream(), manifest, package),
                TokenTree::Ident(_) | TokenTree::Punct(_) => {}
            }
        }
    }
    let mut manifest = false;
    let mut package = false;
    walk(source.parse()?, &mut manifest, &mut package);
    Ok(manifest && package)
}

/// Failures where the package-reader list and the sources disagree, one
/// line each; empty when they agree. A Rust file in a workspace member
/// reads a first-party package when `reads_package` says so, `xtask`
/// included: its drift test reads the committed packages. Err on a file
/// that does not tokenise.
pub(crate) fn package_reader_mismatches(
    files: &[RustFile],
    members: &Members,
) -> Result<Vec<String>, String> {
    let mut found = BTreeSet::new();
    for f in files {
        if !members.contains_key(&f.krate) {
            continue;
        }
        if reads_package(&f.source)
            .map_err(|e| format!("{}: does not tokenise as Rust: {e}", f.path))?
        {
            found.insert(f.krate.clone());
        }
    }
    let listed: BTreeSet<String> = PACKAGE_READERS
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    let mut failures: Vec<String> = found
        .difference(&listed)
        .map(|krate| {
            format!(
                "{krate}: its sources read a first-party package, but the package-reader list does not list it"
            )
        })
        .collect();
    failures.extend(listed.difference(&found).map(|krate| {
        format!("{krate}: listed as reading a first-party package, but no source reads one")
    }));
    Ok(failures)
}

#[cfg(test)]
#[path = "compiled_in_tests.rs"]
mod tests;

# 12. Sign stable releases outside GitHub

Date: 2026-12-25

## Status

Proposed. The chief must ratify this decision and the owner must agree to the
signing steps before it merges. The owner decided on 2026-12-11 that the key
is held off GitHub and not in CI ([#5932](https://github.com/aakshintala/fiber/issues/5932));
this decision also covers [#5930](https://github.com/aakshintala/fiber/issues/5930).
Implementation is separate: until then, `docs/releasing.md` describes the
checksum-only behavior that actually ships.

## Context

A checksum downloaded beside an archive catches corruption but not an
attacker who controls the repository and can replace both. A signature made
by the same GitHub workflow would give that attacker the same authority.
Nightlies, unlike stable releases, publish without a person present. The
installer is itself downloaded from the release it installs, and cannot
establish trust in its own code.

## Decision

### Signed release and verification

Each stable release has one `fiber-release.json` and one detached
`fiber-release.json.minisig`. The manifest has a format version, the exact
stable `v<version>` tag, the full source commit object ID, and an exact
filename-to-SHA-256 mapping for all five archives: the three target archives,
`fiber-docs.tar.gz`, and `fiber-extensions.tar.gz`. It signs the exact manifest
bytes, not a reserialized JSON object. The parser rejects duplicate fields or
archive names, invalid digests, missing or extra archives, unsupported format
versions, and invalid tag or commit syntax. Archive names are fixed, not paths
or URLs supplied by the manifest. The one signature covers the whole set;
individually signed archives would allow mixing assets from different releases.
Checksums may remain for compatibility, but are not an authority for a
signature-aware stable update.

Use a prehashed Ed25519 [Minisign](https://jedisct1.github.io/minisign/)
detached signature, checked in Fiber with
[`minisign-verify`](https://docs.rs/minisign-verify/0.3.2/minisign_verify/).
The Minisign specification documents the key ID, detached format, prehash,
and command-line signing and verification; the crate documents verification
of that format, including prehashed Ed25519, without external dependencies.
[Crates.io's 0.3.2 metadata](https://crates.io/api/v1/crates/minisign-verify/0.3.2)
reports an MIT licence and Rust 1.80 minimum, compatible with the allowed
licences and current pinned toolchain. Reject legacy non-prehashed signatures. The signature's key ID selects only
among public keys compiled into the running binary; a key fetched with the
manifest is never trusted. Verify the complete signature, including the
trusted comment, and never take instructions from its untrusted comment.
Minisign gives the owner a standalone signing and verification tool without
inventing a signature format; a full OpenPGP trust infrastructure and
keyless CI signing add complexity or put the authority back in GitHub.

This is a choice of candidate, not admission of a dependency. The
implementation must satisfy `docs/dependencies.md`: measure its memory and
dependency tree on all three platforms, record them and binary size, check
licences, advisories and maintenance with cargo-deny, confirm no async runtime
and respect the budgets. It must add the direct dependency to that document,
and explain what Fiber would otherwise have to write. If it fails those gates,
the implementation must resolve the decision before shipping, not bypass them.

For stable `fiber update`, authenticate and parse the manifest before using
its contents. Compare its tag to the selected stable release and its commit
to the observed GitHub tag commit; compare each downloaded archive's SHA-256
to its entry. A missing, malformed, unknown-key or invalid signature, a
malformed manifest, or any tag, commit or archive disagreement is an error:
install nothing, including extensions, docs and keeper. Stage and validate
all updates before the first replacement. A tag moved under an installed
version is an error, not an invitation to replace it. First-party extensions
installed by short name must match the commit from which the running release
was built; never follow a moved tag under an installed version (D-1638-1).
Third-party extensions remain unsigned and are not covered by this manifest.

A valid signature alone does not prove freshness. Never update to a stable
version lower than the running stable version or a locally recorded highest
successfully installed signed stable version; record that high-water mark
and its commit durably after a successful installation. At the same version,
require the same commit. A nightly-to-stable switch uses the stable high-water
mark, not the nightly's SemVer ordering. A repository attacker can still hide
new releases or replay the same highest version to a client that has not seen
a newer one; without an independent freshness service or trusted clock there
is no proof that GitHub's latest is actually latest. Do not silently fall back
to checksums on any signature failure. An independent online freshness
service was rejected as another availability and trust dependency.

### Key lifecycle and bootstrap

The owner keeps the active secret key off GitHub and out of CI, protected at
rest, with an offline recovery copy. Compile the active and a separately held
spare public key into releases before the first signed release. Publish their
fingerprints through an independent owner-controlled channel as well as in
release documentation; a key from GitHub alone is not an independent trust
anchor. Never publish secret keys. One signature by either trusted key is
sufficient; the spare is not a second signature or an online CI key.

For planned rotation, ship a release signed by an already trusted key that
embeds the next active key and another spare, then sign later releases with
the next key. Keep the old trusted public keys in subsequent binaries for a
transition; a client that skipped the transition can update directly if the
new signature uses a key it already has, otherwise it must first install an
available signed bridge release verified by its old key. Document the bridge
and do not remove its assets while it is needed. A single detached signature
cannot bridge arbitrary skipped generations automatically.

If the active secret is lost, use the preinstalled spare to sign a recovery
release with new active and spare public keys. If it is stolen, stop using it,
announce the incident and revoked fingerprint through the independent channel,
and use the spare to sign a recovery release that removes the compromised key.
Old clients still trust the stolen key and cannot learn revocation safely from
GitHub alone: an attacker can forge or suppress updates. They must obtain and
verify the recovery release or its key fingerprint through that independent
channel before trusting updates again; clients lacking the spare need a
separately authenticated reinstall. The same applies if both secrets are lost
or compromised. This design cannot remotely revoke trust already embedded in
an offline client.

Versions built before public keys are compiled in update to the first signed
release exactly as today, using checksums from GitHub. That transition is
vulnerable to repository takeover; the signature cannot retroactively protect
an old updater. Once running a signature-aware stable binary, verification is
mandatory, including for the first signed release itself when revisited.

### First install and nightlies

`install.sh` and the archives come from the same release. A first install
therefore trusts GitHub and TLS for the script and any verifier or key it
provides; a compromised script can bypass any check it claims to perform.
For an independently authenticated first install, a person obtains the
public-key fingerprint through the owner-controlled channel, obtains Minisign
independently, verifies `fiber-release.json` with that key using
`minisign -Vm fiber-release.json -p <trusted-public-key-file>`, checks the tag
and commit and compares the SHA-256 of each archive they use to the signed
manifest, then installs from those verified archives without executing the
untrusted downloaded script. Minisign documents this verification command.
The manifest signature does not authenticate `install.sh`; signing the script
beside itself would not fix the bootstrap problem.

Nightlies remain checksum-only: their unattended daily publication cannot use
the owner's offline key. Nightly users give up protection against a GitHub
repository takeover for the nightly binary and its bundled assets, including
any update code it runs. To return to stable, use `fiber update --channel
stable`, which must verify the stable manifest using the compiled-in keys and
respect the stable high-water mark; this assumes the running nightly has not
already been compromised. Otherwise use the independently authenticated
first-install procedure. Old nightlies without keys retain the same bootstrap
limitation as old stable versions.

### Release run

Stable preflight still selects the full source commit and validates the
nightly smoke and workflow-tree rules. The release run builds and tests that
commit once with the release version, creates the five archives and manifest,
and retains these exact bytes and the intended tag, commit and release notes
as artifacts of that run. It then waits before publishing for the owner; no
secret enters GitHub or the runner. The workflow must serialize stable release
attempts by version, including pushes to `main` during the wait. Such pushes
must not launch a second build or publish for that version merely because its
tag does not yet exist. Resume the same run with the retained bytes, not the
current `main` or a rebuild. If the run or artifacts are lost, cancel it and
start a new attempt with a newly generated manifest and a new owner signature;
never reuse a signature for a rebuilt set.

For each release the owner:

1. Retrieves the manifest and all five retained archives from the waiting run
   onto the signing machine. Checks the intended version, tag, full source
   commit, release notes and successful tests and nightly smoke against the
   release decision; independently hashes every archive and compares every
   filename and digest to the manifest. Reviews the source diff, build inputs
   and provenance as far as practical, and inspects or tests artifacts as
   desired before accepting them.
2. Signs the exact manifest offline with the active Ed25519 key using
   `minisign -E -Sm fiber-release.json`, and verifies the resulting detached
   signature locally with the independently held public key. The secret key
   stays on the owner's machine.
3. Returns only the signature to the waiting run. The run verifies it against
   the compiled release trust set and rechecks the retained archives against
   the manifest. Only then does it publish those exact bytes, the manifest and
   signature, creating the tag at the recorded commit. If any check fails, it
   publishes nothing and requires a new decision and signature.

## Consequences

A repository attacker cannot substitute signed stable archives, their tag or
commit after signing without a trusted secret, although they can deny service,
move a tag and cause an error, or withhold newer releases. A signature proves
what the owner authorized, not that a build was honest: compromised source,
dependencies, CI, or artifacts already bad when signed remain possible. The
owner's checks reduce that risk but do not prove reproducibility or eliminate
it. Reproducible independent builds could provide stronger evidence but are
not assumed here. Stable releases now require the owner's availability and
safe key custody; old clients and first installs have explicit bootstrap and
revocation limits.

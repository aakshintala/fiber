#!/bin/bash
# The self-test for `scripts/install.sh`'s nightly release-list request
# (`docs/releasing.md`, "Installing"): the list request carries
# `Authorization: Bearer $GITHUB_TOKEN` when the variable is nonempty and no
# `Authorization` header otherwise, and no other request carries it. A shim
# `curl` first on PATH records each call's arguments and answers the list from
# a canned body, so nothing reaches GitHub. The shim fails every archive
# download, which ends each run after the requests this test checks. It uses
# no bash 4 feature: `scripts_self_test_macos` runs it on bash 3.2.
#
# Usage: scripts/test-install.sh
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

fail() {
  echo "scripts/test-install.sh: $1" >&2
  exit 1
}

mkdir "$tmp/bin" "$tmp/home"
cat >"$tmp/list.json" <<'EOF'
[
  {
    "tag_name": "v1.1.0-nightly.20261211",
    "draft": false,
    "prerelease": true
  }
]
EOF

# One line per call, its arguments joined by spaces, in $SHIM_LOG; the list
# URL (api.github.com or the fixture's releases.json) is answered from
# $SHIM_LIST and every other URL fails as a download error.
cat >"$tmp/bin/curl" <<'EOF'
#!/bin/sh
echo "$*" >>"$SHIM_LOG"
for arg in "$@"; do
  case $arg in
    https://api.github.com/*/releases\?* | */releases.json)
      cat "$SHIM_LIST"
      exit 0
      ;;
  esac
done
exit 22
EOF
chmod 755 "$tmp/bin/curl"

# Runs install.sh with the shim and prints nothing; the calls land in
# $tmp/calls. $1 is the token value, '-' for the variable unset; the rest are
# install.sh args.
run_install() {
  local token=$1
  shift
  : >"$tmp/calls"
  if [ "$token" = - ]; then
    unset GITHUB_TOKEN
  else
    export GITHUB_TOKEN=$token
  fi
  # The install fails at the archive download, by design.
  PATH="$tmp/bin:$PATH" HOME="$tmp/home" FIBER_CHANNEL='' FIBER_VERSION='' \
    FIBER_INSTALL_DIR="$tmp/home/dest" SHIM_LOG="$tmp/calls" \
    SHIM_LIST="$tmp/list.json" sh scripts/install.sh --no-setup "$@" \
    >"$tmp/out" 2>&1 </dev/null || true
}

list_calls() {
  grep -c -e 'api.github.com' -e 'releases.json' "$tmp/calls" || true
}

token_calls() {
  grep -c -e 'Authorization' "$tmp/calls" || true
}

# A set token: the one list request carries the header, in curl's -H form.
secret=ghp_selftest_token_0123456789
run_install "$secret" --channel nightly
[ "$(list_calls)" = 1 ] || fail "expected one list request: $(cat "$tmp/calls")"
grep -F 'api.github.com' "$tmp/calls" | grep -qF -- "-H Authorization: Bearer $secret" ||
  fail "the list request lacks the Bearer header: $(cat "$tmp/calls")"
# The archive downloads carry no token.
[ "$(token_calls)" = 1 ] ||
  fail "a request besides the list carries Authorization: $(cat "$tmp/calls")"
grep -qF 'could not be downloaded from https://github.com/aakshintala/fiber/releases/download/v1.1.0-nightly.20261211' "$tmp/out" ||
  fail "the run did not reach the archive download: $(cat "$tmp/out")"
grep -qF "$secret" "$tmp/out" && fail "the token reached install.sh's output"

# An unset token: no Authorization header anywhere.
run_install - --channel nightly
[ "$(list_calls)" = 1 ] || fail "unset: expected one list request: $(cat "$tmp/calls")"
[ "$(token_calls)" = 0 ] || fail "unset: a request carries Authorization: $(cat "$tmp/calls")"
grep -qF -- '-fsSL --proto-redir =https https://api.github.com/repos/aakshintala/fiber/releases?per_page=100' "$tmp/calls" ||
  fail "unset: the list request changed: $(cat "$tmp/calls")"

# An empty token counts as unset.
run_install '' --channel nightly
[ "$(list_calls)" = 1 ] || fail "empty: expected one list request: $(cat "$tmp/calls")"
[ "$(token_calls)" = 0 ] || fail "empty: a request carries Authorization: $(cat "$tmp/calls")"

# The test-only list at --base-url is not GitHub, so it never gets the token.
run_install "$secret" --channel nightly --base-url https://example.invalid/releases
[ "$(list_calls)" = 1 ] || fail "base-url: expected one list request: $(cat "$tmp/calls")"
[ "$(token_calls)" = 0 ] || fail "base-url: a request carries Authorization: $(cat "$tmp/calls")"

# The stable channel reads no list and sends no token.
run_install "$secret"
[ "$(list_calls)" = 0 ] || fail "stable: a list request ran: $(cat "$tmp/calls")"
[ "$(token_calls)" = 0 ] || fail "stable: a request carries Authorization: $(cat "$tmp/calls")"

echo "scripts/test-install.sh: ok"

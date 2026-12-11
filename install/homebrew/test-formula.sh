#!/usr/bin/env bash
# Tests formula.sh against a fake sha256.sum and a golden formula.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

hex() { printf '%064d' "$1" | tr '0' "$2"; }

{
  echo "$(hex 0 a)  fact-cli-v1.2.3-aarch64-apple-darwin.tar.gz"
  echo "$(hex 0 b)  fact-cli-v1.2.3-aarch64-unknown-linux-musl.tar.gz"
  echo "$(hex 0 c) *fact-cli-v1.2.3-x86_64-apple-darwin.tar.gz"
  echo "$(hex 0 d)  fact-cli-v1.2.3-x86_64-pc-windows-msvc.zip"
  echo "$(hex 0 e)  fact-cli-v1.2.3-x86_64-unknown-linux-musl.tar.gz"
} >"$work/sha256.sum"

fail() { echo "FAIL: $*" >&2; exit 1; }

FACT_BASE_URL="file://$work" "$here/formula.sh" v1.2.3 >"$work/formula.rb"
if [[ "${UPDATE_GOLDEN:-0}" == "1" ]]; then
  cp "$work/formula.rb" "$here/testdata/fact.rb"
fi
diff -u "$here/testdata/fact.rb" "$work/formula.rb" || fail "the formula differs from the golden file"

if FACT_BASE_URL="file://$work" "$here/formula.sh" v1.2.4 >/dev/null 2>&1; then
  fail "a release with no checksums gave a formula"
fi
if FACT_BASE_URL="file://$work" "$here/formula.sh" 'v1.2.3;x' >/dev/null 2>&1; then
  fail "a tag with odd characters was accepted"
fi
echo "formula.sh: ok"

#!/usr/bin/env bash
# Tests verify-artifacts.sh against a stub `gh`: the flags it passes, a pass, a failure that names the
# archive, a retry after a slow attestation, and the checks on the archive list and the checksums.
# It makes no network call.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${here}/../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir "$work/bin"
cat >"$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
[[ "$1 $2" == "attestation verify" ]] || { echo "unexpected gh call: $*" >&2; exit 99; }
file="$3"
name="$(basename "$file")"
echo "$*" >>"$STUB_LOG"
count="$(grep -c " ${name} \| ${name}\$\|/${name} " "$STUB_LOG" || true)"
if [[ "${STUB_NEVER:-}" == "$name" ]]; then exit 1; fi
if [[ "${STUB_SLOW:-}" == "$name" && "$count" -lt 3 ]]; then exit 1; fi
exit 0
STUB
chmod +x "$work/bin/gh"

export PATH="$work/bin:$PATH" STUB_LOG="$work/log" MW_VERIFY_DELAY=0 MW_VERIFY_ATTEMPTS=3

make_dist() {
  dist="$work/dist"
  rm -rf "$dist"
  mkdir "$dist"
  echo one >"$dist/millwright-cli-v1.2.3-x86_64-unknown-linux-musl.tar.gz"
  echo two >"$dist/millwright-cli-v1.2.3-aarch64-apple-darwin.tar.gz"
  echo three >"$dist/millwright-cli-v1.2.3-x86_64-pc-windows-msvc.zip"
  (cd "$dist" && sha256sum ./*.tar.gz ./*.zip | sed 's| \./| |' | LC_ALL=C sort -k2 >sha256.sum)
}

run() {
  : >"$STUB_LOG"
  "$here/verify-artifacts.sh" "$dist" acme/millwright v1.2.3 >"$work/out" 2>"$work/err"
}

make_dist
run || fail "a good release failed: $(cat "$work/err")"
grep -q "verified 3 archives" "$work/out" || fail "no success line: $(cat "$work/out")"
[[ "$(wc -l <"$STUB_LOG")" -eq 3 ]] || fail "expected one gh call for each archive: $(cat "$STUB_LOG")"
while read -r line; do
  for needle in "--repo acme/millwright" "--signer-workflow acme/millwright/.github/workflows/release.yml" \
    "--source-ref refs/tags/v1.2.3" "--deny-self-hosted-runners"; do
    [[ "$line" == *"$needle"* ]] || fail "the call lacks '$needle': $line"
  done
done <"$STUB_LOG"

make_dist
STUB_NEVER=millwright-cli-v1.2.3-aarch64-apple-darwin.tar.gz run && fail "an archive with no attestation passed"
grep -q "aarch64-apple-darwin.tar.gz has no build provenance attestation" "$work/err" || fail "the failed archive is not named: $(cat "$work/err")"
grep -q "1 of 3 archives did not verify" "$work/err" || fail "no summary: $(cat "$work/err")"
grep -q "verified: millwright-cli-v1.2.3-x86_64-pc-windows-msvc.zip" "$work/err" || fail "the other archives were not checked"
[[ "$(grep -c 'aarch64-apple-darwin' "$STUB_LOG")" -eq 3 ]] || fail "a failing archive must be tried 3 times"

make_dist
STUB_SLOW=millwright-cli-v1.2.3-x86_64-pc-windows-msvc.zip run || fail "a slow attestation was not retried: $(cat "$work/err")"

make_dist
rm "$dist"/*.zip
(cd "$dist" && ls ./*.zip >/dev/null 2>&1) && fail "setup"
run && fail "a missing archive that sha256.sum lists passed"
grep -q "are not the archives that sha256.sum lists" "$work/err" || fail "no message for a missing archive: $(cat "$work/err")"
[[ ! -s "$STUB_LOG" ]] || fail "gh ran before the archive list was checked"

make_dist
echo extra >"$dist/millwright-cli-v1.2.3-extra.tar.gz"
run && fail "an archive that sha256.sum does not list passed"
grep -q "are not the archives that sha256.sum lists" "$work/err" || fail "no message for an extra archive: $(cat "$work/err")"

make_dist
echo changed >"$dist/millwright-cli-v1.2.3-aarch64-apple-darwin.tar.gz"
run && fail "a changed archive passed the checksum"
[[ ! -s "$STUB_LOG" ]] || fail "gh ran before the checksums were checked"

make_dist
rm "$dist"/*.tar.gz "$dist"/*.zip "$dist/sha256.sum"
touch "$dist/sha256.sum"
run && fail "an empty release passed"
grep -q "no release archive" "$work/err" || fail "no message for an empty release: $(cat "$work/err")"

make_dist
rm "$dist/sha256.sum"
run && fail "a release with no sha256.sum passed"

make_dist
if "$here/verify-artifacts.sh" "$dist" acme/millwright 'v1.2.3; rm -rf /' 2>/dev/null; then fail "a tag that is not a version was accepted"; fi
if MW_VERIFY_ATTEMPTS=0 "$here/verify-artifacts.sh" "$dist" acme/millwright v1.2.3 2>/dev/null; then fail "zero attempts were accepted"; fi

workflow="$repo_root/.github/workflows/release.yml"
verify_line="$(grep -n 'scripts/verify-artifacts.sh' "$workflow" | head -n 1 | cut -d: -f1)"
create_line="$(grep -n 'gh release create' "$workflow" | head -n 1 | cut -d: -f1)"
attest_line="$(grep -n 'actions/attest-build-provenance' "$workflow" | head -n 1 | cut -d: -f1)"
[[ -n "$verify_line" && -n "$create_line" && -n "$attest_line" ]] || fail "release.yml lacks the verify, attest, or create step"
[[ "$attest_line" -lt "$verify_line" && "$verify_line" -lt "$create_line" ]] \
  || fail "release.yml must attest, then verify, then create the release (lines $attest_line, $verify_line, $create_line)"

echo "verify-artifacts: ok"

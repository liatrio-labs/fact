#!/usr/bin/env bash
# Tests check-reproducible.sh against stub `cargo` and `rustc`: that it runs the release build with
# the flags it documents, in two directories with two cargo homes, and that it passes when the two
# binaries match and fails when a path in the binary differs. It builds nothing.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$work/bin" "$work/home/registry/cache"
echo "a crate" >"$work/home/registry/cache/crate.crate"
echo "[net]" >"$work/home/config.toml"

cat >"$work/bin/rustc" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  "-vV") if [[ -n "${STUB_NO_HOST:-}" ]]; then echo "release: 1.89.0"; else echo "host: x86_64-unknown-linux-gnu"; fi ;;
  "--print sysroot") echo /stub/sysroot ;;
  *) echo "unexpected rustc call: $*" >&2; exit 99 ;;
esac
STUB

cat >"$work/bin/cargo" <<'STUB'
#!/usr/bin/env bash
case "$1" in
  fetch) echo "$*" >>"$STUB_LOG"; exit 0 ;;
  build) ;;
  *) echo "unexpected cargo call: $*" >&2; exit 99 ;;
esac
[[ -f "$CARGO_HOME/registry/cache/crate.crate" ]] || { echo "the cargo home has no registry" >&2; exit 98; }
[[ -f "$CARGO_HOME/config.toml" ]] || { echo "the cargo home has no config" >&2; exit 97; }
{
  echo "$*"
  echo "  home=$CARGO_HOME"
  echo "  incremental=$CARGO_INCREMENTAL epoch=$SOURCE_DATE_EPOCH"
  echo "  rustflags=$RUSTFLAGS"
} >>"$STUB_LOG"
target=""
previous=""
for argument in "$@"; do
  if [[ "$previous" == "--target" ]]; then target="$argument"; fi
  previous="$argument"
done
exe=""
if [[ "$target" == *windows* ]]; then exe=".exe"; fi
mkdir -p "$CARGO_TARGET_DIR/$target/release"
case "${STUB_MODE:-same}" in
  same) echo "the same bytes" ;;
  path) echo "built in $PWD" ;;
  home) echo "built with $CARGO_HOME" ;;
esac >"$CARGO_TARGET_DIR/$target/release/mw$exe"
STUB
chmod +x "$work/bin/rustc" "$work/bin/cargo"

export PATH="$work/bin:$PATH" CARGO_HOME="$work/home" STUB_LOG="$work/log"

run() {
  : >"$STUB_LOG"
  "$here/check-reproducible.sh" >"$work/out" 2>"$work/err"
}

run || fail "matching builds failed: $(cat "$work/err")"
grep -q "reproducible: both builds of x86_64-unknown-linux-gnu are " "$work/out" || fail "no success line: $(cat "$work/out")"

[[ "$(grep -c '^build ' "$STUB_LOG")" -eq 2 ]] || fail "expected two builds: $(cat "$STUB_LOG")"
[[ "$(grep -c '^fetch ' "$STUB_LOG")" -eq 1 ]] || fail "expected one fetch: $(cat "$STUB_LOG")"
[[ "$(grep -c '^build --release --locked --package millwright-cli --target x86_64-unknown-linux-gnu' "$STUB_LOG")" -eq 2 ]] \
  || fail "both builds must be the release build of millwright-cli: $(cat "$STUB_LOG")"
[[ "$(grep -c -- '--offline' "$STUB_LOG")" -eq 1 ]] || fail "only the second build is offline: $(cat "$STUB_LOG")"
[[ "$(grep -c '  incremental=0 epoch=' "$STUB_LOG")" -eq 2 ]] || fail "incremental builds must be off: $(cat "$STUB_LOG")"

homes="$(grep '^  home=' "$STUB_LOG" | sort -u | wc -l)"
[[ "$homes" -eq 2 ]] || fail "the two builds must use two cargo homes: $(cat "$STUB_LOG")"
grep -q "^  home=$work/home\$" "$STUB_LOG" || fail "the first build must use the caller's cargo home"

flags="$(grep '^  rustflags=' "$STUB_LOG")"
for needle in "=/build" "=/cargo" "=/rust"; do
  [[ "$(grep -c -- "--remap-path-prefix=[^ ]*$needle" <<<"$flags")" -eq 2 ]] || fail "both builds must remap $needle: $flags"
done
grep -q -- "--remap-path-prefix=/stub/sysroot=/rust" <<<"$flags" || fail "the toolchain must be remapped: $flags"

STUB_MODE=path run && fail "binaries with the build path in them passed"
grep -q "the two builds of x86_64-unknown-linux-gnu differ" "$work/err" || fail "no failure line: $(cat "$work/err")"

STUB_MODE=home run && fail "binaries with the cargo home in them passed"
grep -q "differ" "$work/err" || fail "no failure line for the cargo home: $(cat "$work/err")"

MW_REPRO_TARGET=x86_64-pc-windows-msvc run || fail "a windows target failed: $(cat "$work/err")"
grep -q "both builds of x86_64-pc-windows-msvc" "$work/out" || fail "the target was not used: $(cat "$work/out")"

if STUB_NO_HOST=1 run; then fail "a missing host triple was accepted"; fi
grep -q "cannot work out the target triple" "$work/err" || fail "no message for a missing triple: $(cat "$work/err")"

echo "check-reproducible: ok"

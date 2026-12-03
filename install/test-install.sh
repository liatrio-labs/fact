#!/usr/bin/env bash
# Tests install.sh against a fake release on disk (file:// addresses), with stubs for `uname`,
# `gh`, and the redirect that names the latest release. Needs no network.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

real_curl="$(command -v curl)"
tools="$work/tools"
mkdir -p "$tools"
for tool in tar gzip sha256sum cut mktemp mkdir cp chmod mv rm; do
  ln -s "$(command -v "$tool")" "$tools/$tool"
done

stubs="$work/stubs"
mkdir -p "$stubs"
cat >"$stubs/uname" <<'STUB'
#!/bin/sh
case "$1" in
  -s) echo "$STUB_OS" ;;
  -m) echo "$STUB_ARCH" ;;
esac
STUB
cat >"$stubs/curl" <<STUB
#!/bin/sh
for last; do :; done
case "\$last" in
  https://github.com/*/releases/latest) printf 'https://github.com/liatrio-labs/millwright/releases/tag/%s' "\$STUB_LATEST" ;;
  *) exec "$real_curl" "\$@" ;;
esac
STUB
cat >"$stubs/gh" <<'STUB'
#!/bin/sh
echo "gh $*" >>"$STUB_GH_LOG"
case "$1 $2" in
  "release view") echo "$STUB_LATEST"; exit 0 ;;
  "release download")
    shift 2
    tag="$1"; shift
    while [ $# -gt 0 ]; do
      case "$1" in
        -p) name="$2"; shift ;;
        -O) out="$2"; shift ;;
      esac
      shift
    done
    [ "$tag" = "$STUB_LATEST" ] && cp "$STUB_RELEASE/$name" "$out"
    exit $? ;;
esac
exit "${STUB_GH_EXIT:-0}"
STUB
chmod +x "$stubs"/*

version="v9.9.9"
release="$work/release"
mkdir -p "$release"

make_release() {
  local target="$1" package archive
  package="millwright-cli-$version-$target"
  archive="$package.tar.gz"
  mkdir -p "$work/build/$package"
  printf '#!/bin/sh\necho "mw 9.9.9 (%s)"\n' "$target" >"$work/build/$package/mw"
  chmod +x "$work/build/$package/mw"
  echo "licence" >"$work/build/$package/LICENSE"
  tar -czf "$release/$archive" -C "$work/build" "$package"
  (cd "$release" && sha256sum "$archive" >"$archive.sha256")
}

for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-apple-darwin aarch64-apple-darwin; do
  make_release "$target"
done

# Runs the installer with the given machine and extra environment; the output is in $work/out.
run() {
  local os="$1" arch="$2"
  shift 2
  rm -rf "$work/bin" "$work/gh.log"
  : >"$work/gh.log"
  env -i HOME="$work/home" PATH="$stubs:$tools" \
    STUB_OS="$os" STUB_ARCH="$arch" STUB_LATEST="$version" STUB_GH_LOG="$work/gh.log" STUB_RELEASE="$release" \
    MW_BASE_URL="file://$release" MW_INSTALL_DIR="$work/bin" "$@" \
    "$(command -v sh)" "$here/install.sh" >"$work/out" 2>&1
}

installed() { [[ -x "$work/bin/mw" ]]; }

# Every supported machine gets its own build.
for machine in "Linux x86_64 x86_64-unknown-linux-musl" "Linux aarch64 aarch64-unknown-linux-musl" \
  "Darwin x86_64 x86_64-apple-darwin" "Darwin arm64 aarch64-apple-darwin"; do
  read -r os arch target <<<"$machine"
  run "$os" "$arch" MW_VERSION="$version" || fail "$os $arch: $(cat "$work/out")"
  [[ "$("$work/bin/mw")" == "mw 9.9.9 ($target)" ]] || fail "$os $arch got the wrong build"
  grep -q "Checksum ok" "$work/out" || fail "$os $arch: no checksum line"
  grep -q "attestation verify .*millwright-cli-$version-$target.tar.gz --repo liatrio-labs/millwright" "$work/gh.log" \
    || fail "$os $arch: the attestation was not verified: $(cat "$work/gh.log")"
done

# The latest release is found through the redirect, and a bare number gets its `v`.
run Linux x86_64 || fail "latest: $(cat "$work/out")"
grep -q "Installing mw v9.9.9" "$work/out" || fail "latest was not resolved: $(cat "$work/out")"
run Linux x86_64 MW_VERSION=9.9.9 || fail "bare number: $(cat "$work/out")"
installed || fail "a bare version number did not install"

# With a token and gh, the files come through `gh release download`, which also works for a
# repository that is not public.
run Linux x86_64 GH_TOKEN=token MW_BASE_URL= || fail "through gh: $(cat "$work/out")"
grep -q "gh release view -R liatrio-labs/millwright" "$work/gh.log" || fail "the latest tag was not read through gh"
grep -q "gh release download $version -R liatrio-labs/millwright -p millwright-cli-$version-x86_64-unknown-linux-musl.tar.gz" "$work/gh.log" \
  || fail "the archive was not downloaded through gh: $(cat "$work/gh.log")"
installed || fail "an install through gh did not install"
if run Linux x86_64 GH_TOKEN=token MW_BASE_URL= MW_VERSION=v1.0.0; then fail "a missing release was installed through gh"; fi
grep -q "could not download" "$work/out" || fail "no gh download message: $(cat "$work/out")"

# A bad checksum installs nothing.
bad="$work/bad"
mkdir -p "$bad"
cp "$release"/*linux-musl* "$bad"/
echo "0000000000000000000000000000000000000000000000000000000000000000  x" \
  >"$bad/millwright-cli-$version-x86_64-unknown-linux-musl.tar.gz.sha256"
if run Linux x86_64 MW_VERSION="$version" MW_BASE_URL="file://$bad"; then
  fail "a wrong checksum was accepted"
fi
installed && fail "a wrong checksum still installed mw"
grep -q "checksum of millwright-cli-$version-x86_64-unknown-linux-musl.tar.gz does not match" "$work/out" \
  || fail "no checksum message: $(cat "$work/out")"

# A failed attestation installs nothing; skipping it installs.
if run Linux x86_64 MW_VERSION="$version" STUB_GH_EXIT=1; then
  fail "a failed attestation was accepted"
fi
installed && fail "a failed attestation still installed mw"
run Linux x86_64 MW_VERSION="$version" STUB_GH_EXIT=1 MW_SKIP_ATTESTATION=1 || fail "skip: $(cat "$work/out")"
installed || fail "skipping the attestation did not install"

# Without gh the checksum is enough, unless the attestation is required.
rm "$stubs/gh"
run Linux x86_64 MW_VERSION="$version" || fail "no gh: $(cat "$work/out")"
grep -q "gh attestation verify millwright-cli-$version-x86_64-unknown-linux-musl.tar.gz" "$work/out" \
  || fail "the command to verify by hand is not printed: $(cat "$work/out")"
if run Linux x86_64 MW_VERSION="$version" MW_REQUIRE_ATTESTATION=1; then
  fail "a required attestation was skipped"
fi
installed && fail "a required attestation that could not run still installed mw"

# Unsupported machines, a missing asset, and bad versions are refused with a reason.
if run FreeBSD amd64 MW_VERSION="$version"; then fail "FreeBSD was accepted"; fi
grep -q "no mw build for FreeBSD on amd64" "$work/out" || fail "no machine message: $(cat "$work/out")"
if run Linux x86_64 MW_VERSION=v1.0.0; then fail "a version with no release was accepted"; fi
grep -q "could not download" "$work/out" || fail "no download message: $(cat "$work/out")"
for bad_version in 'latest' 'v1.2' 'v1.2.3;rm'; do
  if run Linux x86_64 MW_VERSION="$bad_version"; then fail "version '$bad_version' was accepted"; fi
done

echo "install.sh: ok"

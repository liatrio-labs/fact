#!/usr/bin/env bash
# Tests setup/setup.sh against a fake release on disk (file:// addresses), with stubs for
# `uname`, `curl`, and `gh`, and checks that cargo-binstall metadata matches release.yml.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

real_curl="$(command -v curl)"
tools="$work/tools"
mkdir -p "$tools"
for tool in tar gzip sha256sum awk cut tr mktemp mkdir cp chmod mv rm; do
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
if [ "\${STUB_CURL_FAIL:-0}" = "1" ]; then
  exit 22
fi
exec "$real_curl" "\$@"
STUB
cat >"$stubs/gh" <<'STUB'
#!/bin/sh
echo "gh $*" >>"$STUB_GH_LOG"
case "$1 $2" in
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
    [ "$tag" = "$STUB_TAG" ] && cp "$STUB_RELEASE/$name" "$out"
    exit $? ;;
  "attestation verify")
    exit "${STUB_ATTEST_EXIT:-0}" ;;
esac
exit 1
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

run() {
  local os="$1" arch="$2"
  shift 2
  rm -rf "$work/bin" "$work/gh.log" "$work/github_path"
  : >"$work/gh.log"
  : >"$work/github_path"
  env -i HOME="$work/home" PATH="$stubs:$tools" \
    STUB_OS="$os" STUB_ARCH="$arch" STUB_TAG="$version" STUB_GH_LOG="$work/gh.log" STUB_RELEASE="$release" \
    MW_BASE_URL="file://$release" MW_INSTALL_DIR="$work/bin" GITHUB_PATH="$work/github_path" "$@" \
    "$(command -v sh)" "$here/setup.sh" >"$work/out" 2>&1
}

installed() { [[ -x "$work/bin/mw" ]]; }

# Every supported machine gets its own build, verifies checksum and attestation with the release workflow signer, and writes GITHUB_PATH.
for machine in "Linux x86_64 x86_64-unknown-linux-musl" "Linux aarch64 aarch64-unknown-linux-musl" \
  "Darwin x86_64 x86_64-apple-darwin" "Darwin arm64 aarch64-apple-darwin"; do
  read -r os arch target <<<"$machine"
  run "$os" "$arch" MW_VERSION="$version" || fail "$os $arch: $(cat "$work/out")"
  [[ "$("$work/bin/mw")" == "mw 9.9.9 ($target)" ]] || fail "$os $arch got the wrong build"
  grep -q "Checksum ok" "$work/out" || fail "$os $arch: no checksum line"
  grep -q "attestation verify .*millwright-cli-$version-$target.tar.gz --repo liatrio-labs/millwright --signer-workflow liatrio-labs/millwright/.github/workflows/release.yml" "$work/gh.log" \
    || fail "$os $arch: the attestation was not verified: $(cat "$work/gh.log")"
  grep -qx "$work/bin" "$work/github_path" || fail "$os $arch: GITHUB_PATH not updated"
done

# Bare version numbers and prerelease versions work, and an explicit sha256 input (including uppercase) skips the .sha256 fetch.
sha_x64="$(cut -d ' ' -f 1 <"$release/millwright-cli-$version-x86_64-unknown-linux-musl.tar.gz.sha256" | tr '[:lower:]' '[:upper:]')"
rm "$release/millwright-cli-$version-x86_64-unknown-linux-musl.tar.gz.sha256"
run Linux x86_64 MW_VERSION="9.9.9" MW_SHA256="$sha_x64" || fail "explicit sha256: $(cat "$work/out")"
installed || fail "explicit sha256 did not install"
make_release x86_64-unknown-linux-musl

# Private-repo fallback: when curl fails and a token is present, downloads through `gh release download`.
run Linux x86_64 MW_VERSION="$version" MW_BASE_URL= STUB_CURL_FAIL=1 MW_DEFAULT_TOKEN=token || fail "through gh: $(cat "$work/out")"
grep -q "gh release download $version -R liatrio-labs/millwright -p millwright-cli-$version-x86_64-unknown-linux-musl.tar.gz" "$work/gh.log" \
  || fail "the archive was not downloaded through gh: $(cat "$work/gh.log")"
installed || fail "an install through gh did not install"

# A wrong explicit sha256 or a wrong .sha256 asset installs nothing.
if run Linux x86_64 MW_VERSION="$version" MW_SHA256="0000000000000000000000000000000000000000000000000000000000000000"; then
  fail "a wrong explicit sha256 was accepted"
fi
installed && fail "a wrong explicit sha256 still installed mw"
grep -q "does not match" "$work/out" || fail "no checksum message: $(cat "$work/out")"

bad="$work/bad"
mkdir -p "$bad"
cp "$release"/*linux-musl* "$bad"/
echo "0000000000000000000000000000000000000000000000000000000000000000  x" \
  >"$bad/millwright-cli-$version-x86_64-unknown-linux-musl.tar.gz.sha256"
if run Linux x86_64 MW_VERSION="$version" MW_BASE_URL="file://$bad"; then
  fail "a wrong .sha256 file was accepted"
fi
installed && fail "a wrong .sha256 file still installed mw"

# A malformed sha256 input installs nothing.
if run Linux x86_64 MW_VERSION="$version" MW_SHA256="not-hex"; then
  fail "a malformed sha256 was accepted"
fi
installed && fail "a malformed sha256 installed mw"

# A failed attestation installs nothing.
if run Linux x86_64 MW_VERSION="$version" STUB_ATTEST_EXIT=1; then
  fail "a failed attestation was accepted"
fi
installed && fail "a failed attestation still installed mw"
grep -q "attestation of .* did not verify" "$work/out" || fail "no attestation failure message: $(cat "$work/out")"

# Missing gh ALWAYS fails and installs nothing (never skips attestation).
rm "$stubs/gh"
if run Linux x86_64 MW_VERSION="$version"; then
  fail "missing gh did not fail"
fi
installed && fail "missing gh still installed mw"
grep -q "gh is required" "$work/out" || fail "no missing-gh message: $(cat "$work/out")"

# Unsupported machines, empty/unpinned versions, and malformed versions are refused.
ln -s /bin/true "$stubs/gh" || true
if run FreeBSD amd64 MW_VERSION="$version"; then fail "FreeBSD was accepted"; fi
for bad_version in '' 'latest' 'v1.2' 'v1.2.3;rm'; do
  if run Linux x86_64 MW_VERSION="$bad_version"; then fail "version '$bad_version' was accepted"; fi
done

# Verify cargo-binstall metadata in crates/millwright-cli/Cargo.toml matches release.yml packaging.
cli_toml="$root/crates/millwright-cli/Cargo.toml"
release_yml="$root/.github/workflows/release.yml"
grep -q 'pkg-url = "{ repo }/releases/download/v{ version }/{ name }-v{ version }-{ target }.tar.gz"' "$cli_toml" \
  || fail "binstall pkg-url missing or unexpected in Cargo.toml"
grep -q 'bin-dir = "{ name }-v{ version }-{ target }/{ bin }{ binary-ext }"' "$cli_toml" \
  || fail "binstall bin-dir missing or unexpected in Cargo.toml"
grep -q 'pkg-url = "{ repo }/releases/download/v{ version }/{ name }-v{ version }-{ target }.zip"' "$cli_toml" \
  || fail "binstall Windows override missing in Cargo.toml"
grep -q 'pkg_dir="millwright-cli-v\${VERSION}-\${TARGET}"' "$release_yml" \
  || fail "release.yml pkg_dir format drifted from Cargo.toml binstall metadata"

echo "setup.sh: ok"

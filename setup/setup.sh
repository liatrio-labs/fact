#!/bin/sh
# Installs a pinned `fact` binary in a GitHub Actions runner, checking its SHA-256 checksum and
# its Sigstore build provenance attestation with `gh attestation verify`.
# Nothing is installed if either check fails, or if `gh` is missing.
set -eu

say() { printf '%s\n' "$*" >&2; }
fail() { say "error: $*"; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || fail "$1 is required and was not found"; }

need curl
need tar
need gzip
need uname

os="$(uname -s)"
arch="$(uname -m)"
case "$os:$arch" in
  Linux:x86_64 | Linux:amd64) target="x86_64-unknown-linux-musl" ;;
  Linux:aarch64 | Linux:arm64) target="aarch64-unknown-linux-musl" ;;
  Darwin:x86_64) target="x86_64-apple-darwin" ;;
  Darwin:arm64 | Darwin:aarch64) target="aarch64-apple-darwin" ;;
  *) fail "no fact build for $os on $arch. Builds exist for Linux and macOS on x86_64 and aarch64; on Windows use Windows runners." ;;
esac

if command -v sha256sum >/dev/null 2>&1; then
  sha256_of() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
  sha256_of() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
  fail "sha256sum or shasum is required to check the download"
fi

command -v gh >/dev/null 2>&1 || fail "gh is required to verify the build provenance attestation of fact"

repo="${FACT_REPO:-liatrio-labs/fact}"
signer_workflow="${FACT_SIGNER_WORKFLOW:-$repo/.github/workflows/release.yml}"
install_dir="${FACT_INSTALL_DIR:-${RUNNER_TEMP:-${HOME:-.}/.local}/fact-bin}"

version="${FACT_VERSION:-}"
[ -n "$version" ] || fail "version input is required"
case "$version" in
  v[0-9]*.[0-9]*.[0-9]*) ;;
  [0-9]*.[0-9]*.[0-9]*) version="v$version" ;;
  *) fail "'$version' is not a pinned release version such as 0.1.0 or v0.1.0" ;;
esac
case "$version" in
  *[!0-9A-Za-z.+-]*) fail "'$version' has characters that a release tag does not" ;;
esac

is_sha256() {
  case "$1" in
    *[!0-9a-f]*) return 1 ;;
    *) [ "${#1}" -eq 64 ] ;;
  esac
}

expected="$(printf '%s' "${FACT_SHA256:-}" | tr '[:upper:]' '[:lower:]')"
if [ -n "$expected" ] && ! is_sha256 "$expected"; then
  fail "sha256 input '$expected' must be 64 hexadecimal characters"
fi

if [ -z "${GH_TOKEN:-}" ] && [ -z "${GITHUB_TOKEN:-}" ] && [ -n "${FACT_DEFAULT_TOKEN:-}" ]; then
  export GH_TOKEN="$FACT_DEFAULT_TOKEN"
fi

package="fact-cli-$version-$target"
archive="$package.tar.gz"
base="${FACT_BASE_URL:-https://github.com/$repo/releases/download/$version}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT INT TERM

fetch() {
  if [ -n "${FACT_BASE_URL:-}" ]; then
    curl -fsSL -o "$work/$1" "$base/$1" || fail "could not download $base/$1"
  elif curl -fsSL -o "$work/$1" "$base/$1" 2>/dev/null; then
    :
  elif [ -n "${GH_TOKEN:-}" ] || [ -n "${GITHUB_TOKEN:-}" ]; then
    gh release download "$version" -R "$repo" -p "$1" -O "$work/$1" >/dev/null \
      || fail "could not download $1 from the $version release of $repo"
  else
    fail "could not download $base/$1"
  fi
}

say "Setting up fact $version for $target"
fetch "$archive"

if [ -z "$expected" ]; then
  fetch "$archive.sha256"
  expected="$(awk 'NR == 1 { print tolower($1) }' "$work/$archive.sha256")"
  is_sha256 "$expected" || fail "the checksum file $archive.sha256 does not hold a valid SHA-256 digest"
fi

actual="$(sha256_of "$work/$archive" | tr '[:upper:]' '[:lower:]')"
if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
  fail "the checksum of $archive does not match: expected '$expected', got '$actual'. Nothing was installed."
fi
say "Checksum ok ($actual)"

# When `repo` is private, `gh attestation verify` requires `attestations: read` on `repo` via
# `GH_TOKEN`/`FACT_DEFAULT_TOKEN`. The jobs that `fact` generates grant it to `GITHUB_TOKEN`.
gh attestation verify "$work/$archive" --repo "$repo" --signer-workflow "$signer_workflow" >/dev/null \
  || fail "the build provenance attestation of $archive did not verify for $repo ($signer_workflow). Nothing was installed."
say "Attestation ok (built by $signer_workflow)"

tar -xzf "$work/$archive" -C "$work" "$package/fact" \
  || fail "$archive does not hold $package/fact"
mkdir -p "$install_dir"
cp "$work/$package/fact" "$install_dir/fact.new"
chmod 755 "$install_dir/fact.new"
mv "$install_dir/fact.new" "$install_dir/fact"

if [ -n "${GITHUB_PATH:-}" ]; then
  printf '%s\n' "$install_dir" >>"$GITHUB_PATH"
fi

say "Installed $install_dir/fact"

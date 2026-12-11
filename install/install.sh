#!/bin/sh
# Installs the `fact` binary from a GitHub release of liatrio-labs/fact.
#
#   curl -fsSL https://raw.githubusercontent.com/liatrio-labs/fact/main/install/install.sh | sh
#
# It downloads the archive for this machine, checks its SHA-256 against the checksum file of the
# release, and, when the GitHub CLI is installed, verifies the build provenance attestation with
# `gh attestation verify`. Nothing is installed when a check fails.
#
# Settings, all optional:
#   FACT_VERSION               a release tag such as v0.1.0 (default: the latest release)
#   FACT_INSTALL_DIR           where to put `fact` (default: $HOME/.local/bin)
#   FACT_REQUIRE_ATTESTATION   1 fails when `gh` is not installed instead of printing the command
#   FACT_SKIP_ATTESTATION      1 skips the attestation check (the checksum is still checked)
#   FACT_REPO                  owner/name of the repository (default: liatrio-labs/fact)
#   FACT_BASE_URL              where the release files are (default: the GitHub release download
#                            address); for tests and mirrors
#   GH_TOKEN, GITHUB_TOKEN   with `gh` installed, downloads go through `gh release download`, which
#                            works for a repository that is not public
set -eu

repo="${FACT_REPO:-liatrio-labs/fact}"
install_dir="${FACT_INSTALL_DIR:-${HOME:-.}/.local/bin}"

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
  *) fail "no fact build for $os on $arch. Builds exist for Linux and macOS on x86_64 and aarch64; on Windows use install.ps1." ;;
esac

if command -v sha256sum >/dev/null 2>&1; then
  sha256_of() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
  sha256_of() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
  fail "sha256sum or shasum is required to check the download"
fi

through_gh=0
if [ -z "${FACT_BASE_URL:-}" ] && command -v gh >/dev/null 2>&1 && { [ -n "${GH_TOKEN:-}" ] || [ -n "${GITHUB_TOKEN:-}" ]; }; then
  through_gh=1
fi

version="${FACT_VERSION:-}"
if [ -z "$version" ]; then
  if [ "$through_gh" = 1 ]; then
    version="$(gh release view -R "$repo" --json tagName --jq .tagName)" \
      || fail "could not find the latest release of $repo"
  else
    # The latest release is the address that GitHub redirects /releases/latest to.
    final="$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest")" \
      || fail "could not find the latest release of $repo"
    version="${final##*/}"
  fi
fi
case "$version" in
  v[0-9]*.[0-9]*.[0-9]*) ;;
  [0-9]*.[0-9]*.[0-9]*) version="v$version" ;;
  *) fail "'$version' is not a release tag such as v0.1.0" ;;
esac
case "$version" in
  *[!0-9A-Za-z.+-]*) fail "'$version' has characters that a release tag does not" ;;
esac

package="fact-cli-$version-$target"
archive="$package.tar.gz"
base="${FACT_BASE_URL:-https://github.com/$repo/releases/download/$version}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT INT TERM

fetch() {
  if [ "$through_gh" = 1 ]; then
    gh release download "$version" -R "$repo" -p "$1" -O "$work/$1" >/dev/null \
      || fail "could not download $1 from the $version release of $repo"
  else
    curl -fsSL -o "$work/$1" "$base/$1" || fail "could not download $base/$1"
  fi
}

say "Installing fact $version for $target"
fetch "$archive"
fetch "$archive.sha256"

expected="$(cut -d ' ' -f 1 <"$work/$archive.sha256")"
actual="$(sha256_of "$work/$archive")"
if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
  fail "the checksum of $archive does not match: expected '$expected', got '$actual'. Nothing was installed."
fi
say "Checksum ok ($actual)"

if [ "${FACT_SKIP_ATTESTATION:-0}" = "1" ]; then
  say "Skipped the attestation check (FACT_SKIP_ATTESTATION=1)."
elif command -v gh >/dev/null 2>&1; then
  gh attestation verify "$work/$archive" --repo "$repo" >/dev/null \
    || fail "the build provenance attestation of $archive did not verify. Nothing was installed."
  say "Attestation ok (built by $repo)"
elif [ "${FACT_REQUIRE_ATTESTATION:-0}" = "1" ]; then
  fail "gh is not installed, and FACT_REQUIRE_ATTESTATION=1 asks for the attestation check"
else
  say "The attestation was not checked because gh is not installed. To check it:"
  say "  gh attestation verify $archive --repo $repo"
fi

tar -xzf "$work/$archive" -C "$work" "$package/fact" \
  || fail "$archive does not hold $package/fact"
mkdir -p "$install_dir"
cp "$work/$package/fact" "$install_dir/fact.new"
chmod 755 "$install_dir/fact.new"
mv "$install_dir/fact.new" "$install_dir/fact"

say "Installed $install_dir/fact"
case ":${PATH:-}:" in
  *":$install_dir:"*) ;;
  *) say "Add $install_dir to your PATH to run it: export PATH=\"$install_dir:\$PATH\"" ;;
esac

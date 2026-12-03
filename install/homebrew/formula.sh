#!/bin/sh
# Writes the Homebrew formula for a release to standard output, from the release's sha256.sum.
#
#   install/homebrew/formula.sh v0.1.0 > Formula/millwright.rb
#
# The formula belongs in the tap repository (liatrio-labs/homebrew-tap), where the release workflow's
# homebrew job pushes it. MW_REPO and MW_BASE_URL work as they do for install.sh.
set -eu

tag="${1:?usage: formula.sh <release tag, such as v0.1.0>}"
repo="${MW_REPO:-liatrio-labs/millwright}"
base="${MW_BASE_URL:-https://github.com/$repo/releases/download/$tag}"

case "$tag" in
  v[0-9]*.[0-9]*.[0-9]*) ;;
  *) echo "error: '$tag' is not a release tag such as v0.1.0" >&2; exit 1 ;;
esac
case "$tag" in
  *[!0-9A-Za-z.+-]*) echo "error: '$tag' has characters that a release tag does not" >&2; exit 1 ;;
esac
version="${tag#v}"

sums="$(curl -fsSL "$base/sha256.sum")" || { echo "error: could not download $base/sha256.sum" >&2; exit 1; }

sha_of() {
  file="millwright-cli-$tag-$1.tar.gz"
  sum="$(printf '%s\n' "$sums" | awk -v file="$file" '{ name = $2; sub(/^\*/, "", name); if (name == file) print $1 }')"
  case "$sum" in
    [0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]*) ;;
    *) echo "error: sha256.sum has no checksum for $file" >&2; exit 1 ;;
  esac
  if [ "${#sum}" -ne 64 ]; then
    echo "error: the checksum for $file is not 64 hex digits" >&2
    exit 1
  fi
  printf '%s' "$sum"
}

arm_mac="$(sha_of aarch64-apple-darwin)"
intel_mac="$(sha_of x86_64-apple-darwin)"
arm_linux="$(sha_of aarch64-unknown-linux-musl)"
intel_linux="$(sha_of x86_64-unknown-linux-musl)"
download="https://github.com/$repo/releases/download/$tag/millwright-cli-$tag"

cat <<RUBY
class Millwright < Formula
  desc "Define your software factory as code"
  homepage "https://github.com/$repo"
  version "$version"
  license "MIT"

  on_macos do
    on_arm do
      url "$download-aarch64-apple-darwin.tar.gz"
      sha256 "$arm_mac"
    end
    on_intel do
      url "$download-x86_64-apple-darwin.tar.gz"
      sha256 "$intel_mac"
    end
  end

  on_linux do
    on_arm do
      url "$download-aarch64-unknown-linux-musl.tar.gz"
      sha256 "$arm_linux"
    end
    on_intel do
      url "$download-x86_64-unknown-linux-musl.tar.gz"
      sha256 "$intel_linux"
    end
  end

  def install
    # Homebrew enters a lone top-level directory of the archive; look in both places to be safe.
    bin.install Dir["{.,*}/mw"].first
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/mw --version")
  end
end
RUBY

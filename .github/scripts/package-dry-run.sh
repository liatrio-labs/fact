#!/usr/bin/env bash
# Packages every crate that a crates.io upload of millwright-cli needs, and builds each one from its
# own tarball. Nothing is uploaded and the repository is not changed.
#
# Cargo does not verify a package whose crate says `publish = false`, and it leaves such crates out of
# the local registry that it builds the others against. So the script copies the repository, drops the
# `publish = false` lines from the copy, and packages the copy. The check holds whatever the owner
# decides about `publish = false`. It needs the network for the crates.io index.
#
# Usage: .github/scripts/package-dry-run.sh
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT

# Tracked files and new files that git does not ignore, so that a change that is not committed yet is checked.
git -C "${repo}" ls-files -z --cached --others --exclude-standard \
  | tar -C "${repo}" --null -T - -cf - \
  | tar -C "${work}" -xf -

for manifest in "${work}"/crates/*/Cargo.toml; do
  sed -i.bak '/^publish = false$/d' "${manifest}"
  rm -f "${manifest}.bak"
done

cd "${work}"
export CARGO_TARGET_DIR="${work}/target"
# The publish set. The test `the_dry_run_script_packages_the_publish_set` keeps this list equal to the
# crates that millwright-cli needs. The dev-only crates (millwright-testkit, millwright-evals) are not in it.
cargo package --locked \
  --package millwright-diag \
  --package millwright-config \
  --package millwright-run \
  --package millwright-adapters \
  --package millwright-cli

echo "package dry run: ok"

#!/usr/bin/env bash
# Builds the release binary of `fact` twice, from two copies of the repository in two directories with
# different names and depths, each with its own CARGO_HOME, and fails when the two binaries differ. The build is the release build
# (`cargo build --release --locked --package fact-cli --target <target>`); the only additions
# are the flags that make a build independent of where it runs:
#
#   --remap-path-prefix  the build directory, CARGO_HOME, and the toolchain become fixed names, so
#                        the paths that panics and assertions embed do not depend on the machine
#                        (the second build reads a copy of the first CARGO_HOME at another path,
#                        which is what a rebuild on another machine looks like)
#   SOURCE_DATE_EPOCH    the time of the last commit, for any build script that embeds a time
#   CARGO_INCREMENTAL=0  no incremental state between the two builds
#
# Anyone who wants to check a published `fact` rebuilds the tag with the same flags. The script does
# not change the repository and uploads nothing.
#
# Usage: .github/scripts/check-reproducible.sh
#   FACT_REPRO_TARGET  the target triple to build; the host triple when unset
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
target="${FACT_REPRO_TARGET:-$(rustc -vV | sed -n 's/^host: //p')}"
if [[ -z "${target}" ]]; then
  echo "error: cannot work out the target triple; set FACT_REPRO_TARGET" >&2
  exit 2
fi
exe=""
if [[ "${target}" == *windows* ]]; then
  exe=".exe"
fi

work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT

cargo_home="${CARGO_HOME:-${HOME}/.cargo}"
sysroot="$(rustc --print sysroot)"
epoch="$(git -C "${repo}" log -1 --format=%ct 2>/dev/null || echo 0)"

copy_repository() {
  mkdir -p "$1"
  git -C "${repo}" ls-files -z --cached --others --exclude-standard \
    | tar -C "${repo}" --null -T - -cf - \
    | tar -C "$1" -xf -
}

# Builds in directory $1 with CARGO_HOME $2, plus the cargo arguments from $3 on, and prints the
# SHA-256 of the binary.
build() {
  local dir="$1" home="$2"
  shift 2
  copy_repository "${dir}"
  (
    cd "${dir}"
    export CARGO_HOME="${home}"
    export CARGO_TARGET_DIR="${dir}/target"
    export CARGO_INCREMENTAL=0
    export SOURCE_DATE_EPOCH="${epoch}"
    export RUSTFLAGS="--remap-path-prefix=${dir}=/build --remap-path-prefix=${home}=/cargo --remap-path-prefix=${sysroot}=/rust"
    cargo build --release --locked --package fact-cli --target "${target}" "$@" >&2
  )
  sha256sum "${dir}/target/${target}/release/fact${exe}" | cut -d' ' -f1
}

first="${work}/a/fact"
second="${work}/second-build/with/a/deeper/path/fact"
second_home="${work}/another/cargo/home"

echo "downloading the dependencies into ${cargo_home}" >&2
(cd "${repo}" && cargo fetch --locked --target "${target}" >&2)

echo "building ${target} in ${first}" >&2
hash_one="$(build "${first}" "${cargo_home}")"

mkdir -p "${second_home}"
cp -a "${cargo_home}/registry" "${second_home}/registry"
for config in config config.toml; do
  if [[ -f "${cargo_home}/${config}" ]]; then
    cp -a "${cargo_home}/${config}" "${second_home}/${config}"
  fi
done

echo "building ${target} in ${second}" >&2
hash_two="$(build "${second}" "${second_home}" --offline)"

if [[ "${hash_one}" == "${hash_two}" ]]; then
  echo "reproducible: both builds of ${target} are ${hash_one}"
  exit 0
fi

echo "error: the two builds of ${target} differ" >&2
echo "  ${first}: ${hash_one}" >&2
echo "  ${second}: ${hash_two}" >&2
echo "first differing bytes (offset, byte in the first, byte in the second; octal):" >&2
cmp -l "${first}/target/${target}/release/fact${exe}" "${second}/target/${target}/release/fact${exe}" \
  | head -n 20 >&2 || true
echo "help: find what put the build path or the time in the binary; \`strings\` on both binaries and a diff show it" >&2
exit 1

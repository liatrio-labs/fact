#!/usr/bin/env bash
# Checks the built release archives before the release is created: the archives are exactly the ones
# that `sha256.sum` lists, their checksums match, and each one has a build provenance attestation that
# was signed by this repository's release workflow for this tag, on a GitHub-hosted runner.
# Nothing is uploaded and nothing is changed.
#
# `gh attestation verify` reads the attestation from the GitHub API, which can lag a few seconds behind
# the step that wrote it, so each archive is tried up to FACT_VERIFY_ATTEMPTS times, FACT_VERIFY_DELAY
# seconds apart. The caller needs GH_TOKEN and the `attestations: read` permission.
#
# Usage: .github/scripts/verify-artifacts.sh <dist-dir> <owner/repo> <tag>
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: verify-artifacts.sh <dist-dir> <owner/repo> <tag>" >&2
  exit 2
fi
dist="$1"
repo="$2"
tag="$3"
attempts="${FACT_VERIFY_ATTEMPTS:-5}"
delay="${FACT_VERIFY_DELAY:-6}"

if [[ ! "${tag}" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "error: tag '${tag}' must match vX.Y.Z" >&2
  exit 2
fi
if [[ ! "${attempts}" =~ ^[1-9][0-9]*$ || ! "${delay}" =~ ^[0-9]+$ ]]; then
  echo "error: FACT_VERIFY_ATTEMPTS and FACT_VERIFY_DELAY must be numbers" >&2
  exit 2
fi
if [[ ! -f "${dist}/sha256.sum" ]]; then
  echo "error: ${dist}/sha256.sum does not exist. Write it before the verification." >&2
  exit 1
fi

archives=()
shopt -s nullglob
for path in "${dist}"/*.tar.gz "${dist}"/*.zip; do
  archives+=("$(basename "${path}")")
done
shopt -u nullglob
if [[ ${#archives[@]} -gt 0 ]]; then
  mapfile -t archives < <(printf '%s\n' "${archives[@]}" | LC_ALL=C sort)
fi

if [[ ${#archives[@]} -eq 0 ]]; then
  echo "error: no release archive in ${dist}. Nothing was verified, so the release stops." >&2
  exit 1
fi

listed="$(awk '{ sub(/^\*/, "", $2); print $2 }' "${dist}/sha256.sum" | LC_ALL=C sort)"
found="$(printf '%s\n' "${archives[@]}")"
if [[ "${listed}" != "${found}" ]]; then
  echo "error: the archives in ${dist} are not the archives that sha256.sum lists." >&2
  echo "  in ${dist}:" >&2
  sed 's/^/    /' <<<"${found}" >&2
  echo "  in sha256.sum:" >&2
  sed 's/^/    /' <<<"${listed}" >&2
  exit 1
fi

(cd "${dist}" && sha256sum -c sha256.sum >&2)

failed=()
for name in "${archives[@]}"; do
  verified=0
  for ((attempt = 1; attempt <= attempts; attempt++)); do
    if gh attestation verify "${dist}/${name}" \
      --repo "${repo}" \
      --signer-workflow "${repo}/.github/workflows/release.yml" \
      --source-ref "refs/tags/${tag}" \
      --deny-self-hosted-runners >/dev/null 2>&1; then
      verified=1
      break
    fi
    if ((attempt < attempts)); then
      sleep "${delay}"
    fi
  done
  if [[ ${verified} -eq 1 ]]; then
    echo "verified: ${name}" >&2
  else
    echo "error: ${name} has no build provenance attestation from ${repo}/.github/workflows/release.yml at refs/tags/${tag} (tried ${attempts} times)." >&2
    failed+=("${name}")
  fi
done

if [[ ${#failed[@]} -gt 0 ]]; then
  echo "error: ${#failed[@]} of ${#archives[@]} archives did not verify. The release stops. Run 'gh attestation verify <archive> --repo ${repo}' on a failed archive for the reason." >&2
  exit 1
fi
echo "verified ${#archives[@]} archives"

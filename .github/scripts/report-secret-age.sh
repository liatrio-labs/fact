#!/usr/bin/env bash
# Reports the age (in days) of credentials stored in a GitHub Actions environment, warning when
# any secret is older than `warn-after-days`. Inspects only secret names and `updated_at`
# metadata from the Actions secrets API and never reads or prints secret values.
#
#   report-secret-age.sh <owner/repo> <environment> [warn-after-days]
set -euo pipefail

repo="${1:?usage: report-secret-age.sh <owner/repo> <environment> [warn-after-days]}"
environment="${2:?usage: report-secret-age.sh <owner/repo> <environment> [warn-after-days]}"
warn_days="${3:-90}"

if [[ ! "$repo" =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ ]]; then
  echo "error: repo must be in owner/name form, got '$repo'" >&2
  exit 2
fi
if [[ ! "$environment" =~ ^[A-Za-z0-9._-]+$ ]]; then
  echo "error: environment name contains invalid characters: '$environment'" >&2
  exit 2
fi
if [[ ! "$warn_days" =~ ^[0-9]+$ ]]; then
  echo "error: warn-after-days must be a whole number, got '$warn_days'" >&2
  exit 2
fi

if ! payload="$(gh api --paginate "repos/${repo}/environments/${environment}/secrets?per_page=100" 2>/dev/null)"; then
  echo "::notice::Could not read secret metadata for environment '${environment}' in ${repo}; skipping credential age report."
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    echo "Credential age report skipped: token cannot read secret metadata for \`${environment}\`." >>"${GITHUB_STEP_SUMMARY}"
  fi
  exit 0
fi

now="${NOW_EPOCH:-$(date -u +%s)}"
if [[ ! "$now" =~ ^[0-9]+$ ]]; then
  echo "error: NOW_EPOCH must be a Unix epoch integer, got '$now'" >&2
  exit 2
fi

# `gh api --paginate` prints one JSON object per page; jq reads every page in the stream.
rows="$(jq -r '(.secrets // [])[] | [.name, .updated_at] | @tsv' <<<"$payload")"
if [[ -z "$rows" ]]; then
  echo "No credentials configured in ${repo} environment '${environment}'."
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    echo "No credentials configured in \`${environment}\` environment." >>"${GITHUB_STEP_SUMMARY}"
  fi
  exit 0
fi

warned=0
count=0
summary_lines=""

while IFS=$'\t' read -r name updated_at; do
  [[ -n "$name" ]] || continue
  updated_epoch="$(date -u -d "$updated_at" +%s)"
  age_days=$(((now - updated_epoch) / 86400))
  if ((age_days < 0)); then
    age_days=0
  fi
  line="${name}: ${age_days}d old (updated ${updated_at})"
  echo "$line"
  summary_lines="${summary_lines}- ${line}"$'\n'
  count=$((count + 1))
  if ((age_days >= warn_days)); then
    echo "::warning::Credential ${name} in ${repo} (${environment}) is ${age_days}d old (updated ${updated_at}); rotate credentials at or over ${warn_days}d."
    warned=$((warned + 1))
  fi
done <<<"$rows"

echo "credential-age: ${count} checked, ${warned} at or over ${warn_days}d"

if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
  {
    echo "### Sandbox credential age (\`${environment}\`)"
    printf '%s' "$summary_lines"
  } >>"${GITHUB_STEP_SUMMARY}"
fi

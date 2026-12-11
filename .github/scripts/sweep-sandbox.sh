#!/usr/bin/env bash
# Deletes the throwaway repositories (fact-sandbox-<id>) of an organization that are older than a
# number of hours, in case a nightly run died before it cleaned up after itself.
#
#   sweep-sandbox.sh <org> [max-age-hours]
#
# DRY_RUN=1 lists what would be deleted. Only names that are exactly `fact-sandbox-` and a run id
# (digits, as `nightly.yml` names them) are touched, so a repository that merely starts with the
# prefix, such as `fact-sandbox-production`, is left alone.
set -euo pipefail

org="${1:?usage: sweep-sandbox.sh <org> [max-age-hours]}"
hours="${2:-24}"
dry_run="${DRY_RUN:-0}"

if [[ ! "$hours" =~ ^[0-9]+$ ]]; then
  echo "error: max-age-hours must be a whole number, got '$hours'" >&2
  exit 2
fi

now="$(date -u +%s)"
limit=$((hours * 3600))
deleted=0
kept=0

repositories="$(gh repo list "$org" --limit 1000 --json name,createdAt)"
while IFS=$'\t' read -r name created; do
  [[ -n "$name" ]] || continue
  if [[ ! "$name" =~ ^fact-sandbox-[0-9]+$ ]]; then
    continue
  fi
  age=$((now - $(date -u -d "$created" +%s)))
  if ((age < limit)); then
    kept=$((kept + 1))
    continue
  fi
  if [[ "$dry_run" == "1" ]]; then
    echo "would delete $org/$name (created $created)"
  else
    gh repo delete "$org/$name" --yes
    echo "deleted $org/$name (created $created)"
  fi
  deleted=$((deleted + 1))
done < <(jq -r '.[] | [.name, .createdAt] | @tsv' <<<"$repositories")

echo "sweep: ${deleted} older than ${hours}h, ${kept} newer and kept"

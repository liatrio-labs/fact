#!/usr/bin/env bash
# Tests report-secret-age.sh against a stub `gh`: fresh credentials, stale credentials emitting a
# warning, empty environments, unreadable secret metadata, and input validation.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

now_epoch="$(date -u -d "2026-12-03T00:00:00Z" +%s)"
iso_days_ago() { date -u -d "@$((now_epoch - $1 * 86400))" +%Y-%m-%dT%H:%M:%SZ; }

cat >"$work/secrets.json" <<JSON
{
  "total_count": 2,
  "secrets": [
    {"name": "FACT_SANDBOX_TOKEN", "created_at": "$(iso_days_ago 120)", "updated_at": "$(iso_days_ago 15)"},
    {"name": "FACT_SANDBOX_APP_KEY", "created_at": "$(iso_days_ago 120)", "updated_at": "$(iso_days_ago 105)"}
  ]
}
JSON

cat >"$work/empty.json" <<'JSON'
{
  "total_count": 0,
  "secrets": []
}
JSON

cat >"$work/paged.json" <<JSON
{
  "total_count": 3,
  "secrets": [
    {"name": "FACT_SANDBOX_TOKEN", "created_at": "$(iso_days_ago 120)", "updated_at": "$(iso_days_ago 15)"},
    {"name": "FACT_SANDBOX_APP_KEY", "created_at": "$(iso_days_ago 120)", "updated_at": "$(iso_days_ago 105)"}
  ]
}
{
  "total_count": 3,
  "secrets": [
    {"name": "FACT_SANDBOX_ON_PAGE_TWO", "created_at": "$(iso_days_ago 400)", "updated_at": "$(iso_days_ago 200)"}
  ]
}
JSON

mkdir "$work/bin"
cat >"$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
if [[ "${1:-}" != "api" ]]; then
  echo "unexpected gh call: $*" >&2
  exit 99
fi
case "$*" in
  *"repos/acme/web/environments/sandbox/secrets"*)
    if [[ "${STUB_MODE:-ok}" == "fail" ]]; then
      echo "HTTP 403: Must have admin rights to Repository." >&2
      exit 1
    elif [[ "${STUB_MODE:-ok}" == "empty" ]]; then
      cat "$STUB_EMPTY"
    elif [[ "${STUB_MODE:-ok}" == "paged" ]]; then
      cat "$STUB_PAGED"
    else
      cat "$STUB_SECRETS"
    fi
    ;;
  *)
    echo "unexpected gh call: $*" >&2
    exit 99
    ;;
esac
STUB
chmod +x "$work/bin/gh"

export PATH="$work/bin:$PATH"
export NOW_EPOCH="$now_epoch"
export STUB_SECRETS="$work/secrets.json"
export STUB_EMPTY="$work/empty.json"
export STUB_PAGED="$work/paged.json"

fail() { echo "FAIL: $*" >&2; exit 1; }

# Fresh threshold: 120d warns on none when warn_days=120, warns on 105d when warn_days=90.
GITHUB_STEP_SUMMARY="$work/summary.md" STUB_MODE=ok "$here/report-secret-age.sh" acme/web sandbox 90 >"$work/age.out"
grep -q "FACT_SANDBOX_TOKEN: 15d old" "$work/age.out" || fail "missing fresh credential age"
grep -q "FACT_SANDBOX_APP_KEY: 105d old" "$work/age.out" || fail "missing stale credential age"
grep -q "^::warning::Credential FACT_SANDBOX_APP_KEY .* is 105d old" "$work/age.out" || fail "expected warning for stale credential"
if grep -q "::warning::Credential FACT_SANDBOX_TOKEN" "$work/age.out"; then
  fail "fresh credential should not emit warning"
fi
grep -q "credential-age: 2 checked, 1 at or over 90d" "$work/age.out" || fail "wrong summary counts"
grep -q "FACT_SANDBOX_APP_KEY: 105d old" "$work/summary.md" || fail "step summary missing credential line"

# Higher threshold emits no warning.
STUB_MODE=ok "$here/report-secret-age.sh" acme/web sandbox 120 >"$work/high.out"
grep -q "credential-age: 2 checked, 0 at or over 120d" "$work/high.out" || fail "unexpected warning at threshold 120"

# Secrets on later pages are reported too.
STUB_MODE=paged "$here/report-secret-age.sh" acme/web sandbox 90 >"$work/paged.out"
grep -q "FACT_SANDBOX_ON_PAGE_TWO: 200d old" "$work/paged.out" || fail "missing secret from second page"
grep -q "credential-age: 3 checked, 2 at or over 90d" "$work/paged.out" || fail "paged counts wrong"

# Empty environment exits cleanly without crashing.
STUB_MODE=empty "$here/report-secret-age.sh" acme/web sandbox 90 >"$work/empty.out"
grep -q "No credentials configured" "$work/empty.out" || fail "expected empty environment note"

# Insufficient permissions emit notice and pass cleanly.
STUB_MODE=fail "$here/report-secret-age.sh" acme/web sandbox 90 >"$work/denied.out"
grep -q "^::notice::Could not read secret metadata" "$work/denied.out" || fail "expected skip notice on 403"

# Reject unsafe arguments.
if "$here/report-secret-age.sh" "acme/web/extra" sandbox 90 2>/dev/null; then
  fail "malformed repo accepted"
fi
if "$here/report-secret-age.sh" acme/web sandbox "90; rm -rf /" 2>/dev/null; then
  fail "non-numeric warn-after-days accepted"
fi

echo "report-secret-age: ok"

#!/usr/bin/env bash
# Tests sweep-sandbox.sh against a stub `gh`: what it deletes, what it keeps, and that it
# deletes nothing on a dry run.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

iso() { date -u -d "$1 hours ago" +%Y-%m-%dT%H:%M:%SZ; }

cat >"$work/repos.json" <<JSON
[
  {"name": "fact-sandbox-100", "createdAt": "$(iso 30)"},
  {"name": "fact-sandbox-101", "createdAt": "$(iso 25)"},
  {"name": "fact-sandbox-production", "createdAt": "$(iso 400)"},
  {"name": "fact-sandbox-101-b", "createdAt": "$(iso 25)"},
  {"name": "fact-sandbox-102", "createdAt": "$(iso 2)"},
  {"name": "fact-sandbox-notes.old", "createdAt": "$(iso 90)"},
  {"name": "fact-sandbox-", "createdAt": "$(iso 90)"},
  {"name": "fact-sandboxed", "createdAt": "$(iso 90)"},
  {"name": "fact", "createdAt": "$(iso 9000)"}
]
JSON

mkdir "$work/bin"
cat >"$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
case "$1 $2" in
  "repo list") cat "$STUB_REPOS" ;;
  "repo delete") echo "$3" >>"$STUB_DELETED" ;;
  *) echo "unexpected gh call: $*" >&2; exit 99 ;;
esac
STUB
chmod +x "$work/bin/gh"

export PATH="$work/bin:$PATH" STUB_REPOS="$work/repos.json" STUB_DELETED="$work/deleted"
: >"$STUB_DELETED"

fail() { echo "FAIL: $*" >&2; exit 1; }

DRY_RUN=1 "$here/sweep-sandbox.sh" acme 24 >"$work/dry.out"
[[ ! -s "$STUB_DELETED" ]] || fail "a dry run deleted something"
grep -q "would delete acme/fact-sandbox-100 " "$work/dry.out" || fail "dry run does not list the old repository"

"$here/sweep-sandbox.sh" acme 24 >"$work/real.out"
sort "$STUB_DELETED" >"$work/deleted.sorted"
printf '%s\n' acme/fact-sandbox-100 acme/fact-sandbox-101 >"$work/expected"
diff "$work/expected" "$work/deleted.sorted" || fail "deleted the wrong repositories"
grep -q "sweep: 2 older than 24h, 1 newer and kept" "$work/real.out" || fail "wrong summary: $(cat "$work/real.out")"

: >"$STUB_DELETED"
"$here/sweep-sandbox.sh" acme 1 >/dev/null
[[ "$(wc -l <"$STUB_DELETED")" -eq 3 ]] || fail "a shorter limit should delete all three run-id sandboxes"

if "$here/sweep-sandbox.sh" acme "24; rm -rf /" 2>/dev/null; then
  fail "a limit that is not a number was accepted"
fi

echo "sweep-sandbox: ok"

# 0006: Identity and secrets

- Status: Draft
- Applies to: v0.1

## Why the factory needs its own GitHub App

1. **Chaining.** Events caused by the workflow's `GITHUB_TOKEN` do not start new workflow runs (except `workflow_dispatch` and `repository_dispatch`; see [GitHub's docs](https://docs.github.com/en/actions/concepts/security/github_token)). millwright advances an item by changing its stage label, and that label change must start the next stage's workflow. A GitHub App installation token does trigger workflows.
2. **Identity.** Comments, labels, and PRs from the factory show as `acme-web-factory[bot]`, not `github-actions[bot]` and not a person. Reviewers can tell factory work from human work, and audit logs name the factory.
3. **Least privilege.** Installation tokens are short-lived (one hour), can be narrowed per request to a subset of the app's permissions and to one repository, and never belong to a person. A personal access token has none of these properties.
4. **Bot gates.** Tools such as claude-code-action refuse bot actors unless listed in `allowed_bots`. A dedicated app gives mw one exact name to list.

The app has **no webhook** (`hook_attributes.active: false`). Nothing receives events from it. It exists only as an identity for minting tokens inside the user's own Actions jobs. This keeps the no-control-plane rule.

**OPEN (Q-TOKEN-ONLY):** a reduced mode without an app is possible: mw could chain stages with `workflow_dispatch`, which `GITHUB_TOKEN` can trigger. It removes the app setup step, but comments come from `github-actions[bot]`, a label change by the factory no longer starts the next stage (so labels become display only), and claude-code-action would need `github-actions[bot]` in `allowed_bots`. Not in v0.1.

## Permissions

mw computes the app's permissions from the factory, not from a fixed template:

| Permission | Level | Needed when |
| --- | --- | --- |
| `metadata` | read | Always (GitHub requires it). |
| `issues` | write | Always: stage labels, state comment, handoffs. |
| `pull_requests` | write | Any stage is PR-scoped or opens PRs. |
| `contents` | write | A stage creates branches (Cursor `branch.control`) or mw opens PRs from pushed branches. Otherwise `read`. |
| `actions` | read | A stage uses the `ci_logs` context or the `ci-green` check. |
| `checks` | read | `ci-green` check, or `check_suite` triggers. |
| `organization_projects` | write | `stage_marker: project_field`. |
| `workflows` | — | **Never.** A push with a factory-app token that touches `.github/workflows/` fails, which is the intent. This covers only tokens mw mints (mw itself, claude-code-action). Agents that push with their own vendor integration (Cursor, Claude cloud tasks) are not bound by it; see [0007](0007-security.md#workflow-files-and-vendor-identities). |
| `secrets`, `administration` | — | **Never.** Secrets are written by the person running `mw apply`, with their own credentials. |

At run time each stage mints a token with only what that stage needs. The plan stage gets `issues: write` and `contents: read`; the code stage gets `contents: write` too; the review stage gets `pull_requests: write` and `contents: read`. The app holds the union; each token holds a subset.

## Creating the app: manifest flow

`mw apply` (or `mw app create`) uses GitHub's [app manifest flow](https://docs.github.com/en/apps/sharing-github-apps/registering-a-github-app-from-a-manifest):

1. mw builds the manifest: name (`identity.github_app.name`, at most 34 characters), `url` (the repository), `hook_attributes: { active: false }`, `default_permissions` (computed), `default_events: []`, `public: false`, and `redirect_url` pointing at a one-shot local server on `127.0.0.1:<random port>`.
2. mw starts that local server and opens the browser to a local page that auto-submits the manifest form to `https://github.com/settings/apps/new` (user-owned) or `https://github.com/organizations/<org>/settings/apps/new` (org-owned), with a random `state` value.
3. The person reviews and confirms in GitHub. GitHub redirects to the local server with `code` and `state`. mw checks `state`.
4. mw exchanges the code: `POST /app-manifests/{code}/conversions`. The response contains the app id, slug, private key (PEM), client id, and client secret. GitHub requires all three steps within one hour.
5. mw immediately stores:
   - `MW_APP_ID` as an Actions **variable** (not secret; it is not sensitive and must be readable in `vars`).
   - `MW_APP_PRIVATE_KEY` as an Actions **secret**.
   - The client secret and webhook secret are discarded. mw does not use them.
6. The private key exists only in mw's memory. It is never written to disk unless the person passes `--save-key <path>`, which writes it with `0600` permissions and prints a warning.
7. mw opens `https://github.com/apps/<slug>/installations/new` and polls `GET /repos/{owner}/{repo}/installation` (authenticated as the app with a JWT) until the installation appears, with a visible wait line and Ctrl-C to stop (apply resumes there).

Headless fallback (no browser, for example over SSH): mw prints the local URL and the manifest JSON, and accepts the `code` pasted back. **OPEN (Q-HEADLESS-APP):** whether to support `--device` style flows that avoid the local server entirely; the manifest flow requires a browser redirect.

Using an existing app: `identity.github_app.existing` skips creation. `apply` checks that the app id variable and key secret exist, that a JWT signed with the key is accepted, that the app is installed on the repository, and that its permissions cover the computed set. Missing permissions are shown as a planned change the person makes in the app settings.

One app per factory is the default. **OPEN (Q-SHARED-APP):** whether to support one org-wide factory app shared by many repositories. It reduces app sprawl and suits platform teams, but it widens the blast radius of one key and interacts with the guardrails question ([0008](0008-guardrails-open-question.md)).

## Key rotation

`mw app rotate-key` opens the app settings page to generate a new key (GitHub has no API for app private key creation), accepts the downloaded PEM path or stdin, verifies it by signing a JWT, writes the new secret, then reminds the person to delete the old key in the browser. The command checks that no workflow run is in progress first, or warns.

## Secret references

The YAML never contains a secret value. It names where the value lives:

```yaml
api_key: { secret: MW_CURSOR_API_KEY }               # Actions secret in identity.secrets_scope
api_key: { secret: MW_CURSOR_API_KEY, scope: org }   # Actions secret at org scope
app_id:  { variable: MW_APP_ID }                     # Actions variable
api_key: { env: CURSOR_API_KEY }                     # local development only
```

How references are used:

| Phase | What mw does with a reference |
| --- | --- |
| `validate` | Checks the name format and that it is a reference, not a literal. Scans for token-shaped literals anywhere. |
| `plan` | Lists secret names through the API (names only; GitHub never returns values) and marks each `exists` or `missing`. |
| `apply` | Writes only the secrets mw itself produces (app key). Blocks on missing user secrets with the exact `mw secrets set` command. |
| Workflow generation | Each stage job's `env` lists exactly the secrets that stage references. No `secrets: inherit`, no job-wide dumps. |
| `mw run` | Reads values from the environment the workflow provided. Masks each value with `::add-mask::` before any output. Never logs them, never passes them to agents unless the stage config says so (MCP headers). |

`mw secrets set NAME` reads the value from a hidden prompt or stdin, fetches the repository (or org) public key, encrypts the value with a libsodium sealed box as GitHub requires ([encrypting secrets for the REST API](https://docs.github.com/en/rest/guides/encrypting-secrets-for-the-rest-api)), and uploads it. Candidate crate: `crypto_box` (RustCrypto) with its sealed box feature, which avoids a C libsodium dependency. The value is held in a zeroizing buffer and never written to disk.

Org-scoped secrets: writing them needs an organization admin. mw sets repository access on the org secret to "selected repositories" including only this repository, never "all repositories", unless `scope: org-all` is written explicitly (which fails lint `MW-S014`).

## Provider credentials

| Provider | Secret | Recommendation |
| --- | --- | --- |
| Cursor | `MW_CURSOR_API_KEY` | Use a Cursor service account API key so runs are billed to the team pool and are not tied to a person who may leave. |
| claude-code-action | `MW_ANTHROPIC_API_KEY` or `MW_CLAUDE_CODE_OAUTH_TOKEN` | Use a workspace-scoped API key with a spend limit. |
| Claude cloud tasks | `MW_CLAUDE_ROUTINE_TOKEN` (+ variable `MW_CLAUDE_ROUTINE_ID`) | The token is per routine and has no read access, which is good: a leaked token can only fire that one routine, up to its rate limit. |

`mw doctor` validates each key with a harmless authenticated read where the provider has one, and reports the identity behind it (for example the Cursor service account name).

## Local authentication (the person running mw)

mw needs a GitHub token for `plan`, `apply`, `status`, and `doctor`. Resolution order:

1. `GH_TOKEN` or `GITHUB_TOKEN` environment variables.
2. The GitHub CLI: `gh auth token` (most developers already have `gh`).
3. A token mw stored earlier in the OS keychain (via the `keyring` crate) from `mw auth login`.

`mw auth login` uses the OAuth device flow, which needs a registered OAuth or GitHub App client id but no server. **OPEN (Q-DEVICE-FLOW-APP):** whether millwright registers and ships its own public client id for device flow, or requires `gh` or an environment token. Shipping one is the better first-run experience; it also means a millwright-branded app that users authorize, which some organizations block.

Required scopes for the person: `repo` (or fine-grained: contents, issues, pull requests, administration read, secrets write, variables write on the repository), `workflow` only if `apply --pr` pushes generated workflow files, `read:org` for org checks, `admin:org` only for org-scoped secrets. `mw doctor` shows which are missing and why each is needed.

## Threats this design addresses

| Threat | Mitigation |
| --- | --- |
| Secret pasted into `millwright.yaml` | Literal values rejected where a reference is expected; token-shape scan across config and prompts. |
| App key leaks from a job | Key is in exactly the jobs that mint tokens; tokens are short-lived and narrowed; the app has no `workflows`, `secrets`, or `administration` permission. |
| Agent obtains the app key | Agents never receive the key or the minting environment. They receive at most a narrowed installation token (claude-code-action) or no GitHub token at all (Cursor uses its own GitHub integration). |
| Stale key after a person leaves | The key belongs to the app, not a person; rotation is one command. |
| A PAT tied to one person | Not used anywhere in the factory. The Copilot adapter question (needs a user token) is open for this reason. |

# 0006: Identity and secrets

- Status: Draft
- Applies to: v0.1

The first part of this spec is neutral: why the factory needs its own identities, how secrets are referenced, and how the person running `mw` authenticates. The [GitHub adapter section](#github-adapter-the-factory-github-app) describes the factory GitHub App used by the first-release adapters.

## Factory identities

The factory acts in each system it writes to (tracker, code host, event source) as a dedicated bot identity, not as a person and not as the event source's default job identity. The reasons are the same in every system:

1. **Chaining.** A write by the factory must be able to start the next step. Some systems deliberately do not start jobs for writes by their default job identity (GitHub's `GITHUB_TOKEN` is the known case).
2. **Attribution.** Comments, stage changes, and pull requests from the factory show as the factory. Reviewers can tell factory work from human work, and audit logs name the factory.
3. **Least privilege.** Credentials are short-lived where the system allows, narrowed per stage, and never belong to a person who may leave.
4. **Bot gates.** Tools that refuse bot actors unless they are listed (claude-code-action's `allowed_bots`) need one exact name to list.

Each adapter declares the identity kind it needs, how to create it (API, or a `manual` step), how to narrow its credentials per stage, and which permissions each stage needs. Adapters on the same vendor share one identity (the GitHub adapters share one GitHub App). The identity has no inbound endpoint: nothing receives events on mw's behalf. It exists only to obtain credentials inside the team's own jobs. This keeps the no-control-plane rule.

Rules that apply to every identity:

- mw computes the identity's permissions from the factory, not from a fixed template.
- At run time each stage obtains credentials with only what that stage needs, where the system can narrow them.
- No identity ever gets permission to change the event source's job definitions (on GitHub, `workflows`), to manage secrets, or to administer the system. The person running `mw apply` does those writes with their own credentials.
- Agents never receive identity keys. They receive at most a narrowed, short-lived credential, or none.

| System kind | First release | Later candidates |
| --- | --- | --- |
| Tracker and code host on GitHub | GitHub App (below) | — |
| Linear | — | A Linear OAuth application acting as an app actor, or a dedicated workspace member with an API key (weaker) |
| Jira | — | An Atlassian service account or OAuth app |
| GitLab | — | Group or project access tokens, or a GitLab application |

## Secret references

Frontmatter, in agent files and `_factory.md`, never contains a secret value. It names where the value lives:

```yaml
api-key: { secret: MW_CURSOR_API_KEY }               # secret in the event adapter's store
api-key: { secret: MW_CURSOR_API_KEY, scope: org }   # explicit scope, if the store has scopes
app_id:  { variable: MW_APP_ID }                     # non-secret variable in the same store
api-key: { env: CURSOR_API_KEY }                     # local development only
```

References can appear in a profile's `auth`, an agent file's `auth` or `mcp` headers, and a hook's `env`. mw collects them per agent file, so each stage's job gets only the secrets its own file (after inheritance) refers to. References resolve in the secret store of the event adapter, because that is where stage jobs run and read them. Credentials for every other system (tracker API keys, agent keys, identity keys) live there too.

How references are used:

| Phase | What mw does with a reference |
| --- | --- |
| `validate` | Checks the name format and that it is a reference, not a literal. Scans for token-shaped literals anywhere. |
| `plan` | Lists secret names through the store's API (names only; stores do not return values) and marks each `exists` or `missing`. |
| `apply` | Writes only the secrets mw itself produces (identity keys). Blocks on missing user secrets with the exact `mw secrets set` command. |
| Job generation | Each stage job receives exactly the secrets that stage references. No "inherit all", no job-wide dumps. |
| `mw run` | Reads values from the environment the job provided. Masks each value in the event source's log before any output. Never logs them, never passes them to agents unless the stage config says so (MCP headers). |

`mw secrets set NAME` reads the value from a hidden prompt or stdin and writes it to the event adapter's store through the adapter. The value is held in a zeroizing buffer and never written to disk.

### Provider credentials

| Adapter | Secret | Recommendation |
| --- | --- | --- |
| Cursor | `MW_CURSOR_API_KEY` | Use a Cursor service account API key so runs are billed to the team pool and are not tied to a person who may leave. |
| claude-code-action | `MW_ANTHROPIC_API_KEY` or `MW_CLAUDE_CODE_OAUTH_TOKEN` | Use a workspace-scoped API key with a spend limit. |
| Claude cloud tasks | `MW_CLAUDE_ROUTINE_TOKEN` (+ variable `MW_CLAUDE_ROUTINE_ID`) | The token is per routine and has no read access, which is good: a leaked token can only fire that one routine, up to its rate limit. |

`mw doctor` validates each key with a harmless authenticated read where the vendor has one, and reports the identity behind it (for example the Cursor service account name).

## Local authentication (the person running mw)

mw needs credentials for each system in the factory for `plan`, `apply`, `status`, and `doctor`. Each adapter defines a resolution order. The pattern is the same everywhere: an environment variable first, then the vendor's own CLI if it has one, then a token mw stored in the OS keychain (via the `keyring` crate) from `mw auth login <system>`.

| System | Resolution order |
| --- | --- |
| GitHub | `GH_TOKEN` or `GITHUB_TOKEN`; `gh auth token`; keychain from `mw auth login github` (OAuth device flow) |
| Cursor, Anthropic | Only needed for `doctor` checks: `MW_CURSOR_API_KEY`, `MW_ANTHROPIC_API_KEY` in the environment |
| Linear (later) | `LINEAR_API_KEY`; keychain |

`mw doctor` shows, per system, which credential it found, which permissions are missing, and why each is needed.

## Threats this design addresses

| Threat | Mitigation |
| --- | --- |
| Secret pasted into an agent file or `_factory.md` | Literal values rejected where a reference is expected; token-shape scan across frontmatter and prompt bodies. |
| Identity key leaks from a job | Key is in exactly the jobs that obtain credentials; credentials are short-lived and narrowed; no identity can change job definitions, secrets, or administration. |
| Agent obtains an identity key | Agents never receive keys or the credential-minting environment. They receive at most a narrowed credential, or none (Cursor uses its own GitHub integration). |
| Stale key after a person leaves | Keys belong to the factory identity, not a person; rotation is one command. |
| A personal token tied to one person | Not used anywhere in the factory. The Copilot adapter question (needs a user token) is open for this reason. |

## GitHub adapter: the factory GitHub App

This section applies to the first-release GitHub adapters (`github-issues`, `github`, `github-actions`). They share one GitHub App, configured under `identities.github` with `kind: github-app`.

### Why a GitHub App

1. **Chaining.** Events caused by the workflow's `GITHUB_TOKEN` do not start new workflow runs (except `workflow_dispatch` and `repository_dispatch`; see [GitHub's docs](https://docs.github.com/en/actions/concepts/security/github_token)). millwright advances a task by changing its stage label, and that label change must start the next stage's workflow. A GitHub App installation token does trigger workflows.
2. **Attribution.** Writes show as `acme-web-factory[bot]`, not `github-actions[bot]` and not a person.
3. **Least privilege.** Installation tokens are short-lived (one hour), can be narrowed per request to a subset of the app's permissions and to one repository, and never belong to a person. A personal access token has none of these properties.
4. **Bot gates.** claude-code-action refuses bot actors unless listed in `allowed_bots`. A dedicated app gives mw one exact name to list.

The app has **no webhook** (`hook_attributes.active: false`).

**OPEN (Q-TOKEN-ONLY):** a reduced mode without an app is possible: mw could chain stages with `workflow_dispatch`, which `GITHUB_TOKEN` can trigger. It removes the app setup step, but comments come from `github-actions[bot]`, a label change by the factory no longer starts the next stage (so labels become display only), and claude-code-action would need `github-actions[bot]` in `allowed_bots`. Not in v0.1.

### Permissions

| Permission | Level | Needed when |
| --- | --- | --- |
| `metadata` | read | Always (GitHub requires it). |
| `issues` | write | `coordination: github-issues`: stage labels, state comment, handoffs. |
| `pull_requests` | write | Any stage is pull-request-scoped or opens pull requests. |
| `contents` | write | A stage creates branches (Cursor `branch.control`) or mw opens pull requests from pushed branches. Otherwise `read`. |
| `actions` | read | A stage uses the `ci-logs` context or the `ci-green` check. |
| `checks` | read | `ci-green` check, or `check_suite` triggers. |
| `organization_projects` | write | Only with `stage-marker: project-field` or a `set-status` hook. |
| `workflows` | — | **Never.** A push with a factory-app token that touches `.github/workflows/` fails, which is the intent. This covers only tokens mw mints (mw itself, claude-code-action). Agents that push with their own vendor integration (Cursor, Claude cloud tasks) are not bound by it; see [0007](0007-security.md#workflow-files-and-vendor-identities). |
| `secrets`, `administration` | — | **Never.** Secrets are written by the person running `mw apply`, with their own credentials. |

At run time each stage mints a token with only what that stage needs. The plan stage gets `issues: write` and `contents: read`; the code stage gets `contents: write` too; the review stage gets `pull_requests: write` and `contents: read`. The app holds the union; each token holds a subset.

### Creating the app: manifest flow

`mw apply` (or `mw app create`) uses GitHub's [app manifest flow](https://docs.github.com/en/apps/sharing-github-apps/registering-a-github-app-from-a-manifest):

1. mw builds the manifest: name (`identities.github.name`, at most 34 characters), `url` (the repository), `hook_attributes: { active: false }`, `default_permissions` (computed), `default_events: []`, `public: false`, and `redirect_url` pointing at a one-shot local server on `127.0.0.1:<random port>`.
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

Using an existing app: `identities.github.existing` skips creation. `apply` checks that the app id variable and key secret exist, that a JWT signed with the key is accepted, that the app is installed on the repository, and that its permissions cover the computed set. Missing permissions are shown as a planned change the person makes in the app settings.

One app per factory is the default. **OPEN (Q-SHARED-APP):** whether to support one org-wide factory app shared by many repositories. It reduces app sprawl and suits platform teams, but it widens the blast radius of one key and interacts with the guardrails question ([0008](0008-guardrails-open-question.md)).

### Key rotation

`mw app rotate-key` opens the app settings page to generate a new key (GitHub has no API for app private key creation), accepts the downloaded PEM path or stdin, verifies it by signing a JWT, writes the new secret, then reminds the person to delete the old key in the browser. The command checks that no workflow run is in progress first, or warns.

### Actions secrets

`mw secrets set NAME` fetches the repository (or org) public key, encrypts the value with a libsodium sealed box as GitHub requires ([encrypting secrets for the REST API](https://docs.github.com/en/rest/guides/encrypting-secrets-for-the-rest-api)), and uploads it. Candidate crate: `crypto_box` (RustCrypto) with its sealed box feature, which avoids a C libsodium dependency. In jobs, `mw run` masks each value with `::add-mask::`, and each generated job's `env` lists exactly the secrets its stage references (no `secrets: inherit`).

Org-scoped secrets: writing them needs an organization admin. mw sets repository access on the org secret to "selected repositories" including only this repository, never "all repositories", unless `scope: org-all` is written explicitly (which fails lint `MW-S014`).

### Local GitHub authentication

`mw auth login github` uses the OAuth device flow, which needs a registered OAuth or GitHub App client id but no server. **OPEN (Q-DEVICE-FLOW-APP):** whether millwright registers and ships its own public client id for device flow, or requires `gh` or an environment token. Shipping one is the better first-run experience; it also means a millwright-branded app that users authorize, which some organizations block.

Required scopes for the person: `repo` (or fine-grained: contents, issues, pull requests, administration read, secrets write, variables write on the repository), `workflow` only if `apply --pr` pushes generated workflow files, `read:org` for org checks, `admin:org` only for org-scoped secrets.

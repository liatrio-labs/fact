# 0006: Identity and secrets

- Status: Draft
- Applies to: v0.1

The first part of this spec is neutral: why the factory needs its own identities, how secrets are referenced, and how the person running `mw` authenticates. The [GitHub adapter section](#github-adapter-the-factory-github-app) describes the factory GitHub App used by the first-release adapters.

## Factory identities

The factory acts in each system it writes to (project tool, code host, event source) as a dedicated bot identity, not as a person and not as the event source's default job identity. The reasons are the same in every system:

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
| Project tool and code host on GitHub | GitHub App (below) | — |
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

References can appear in a profile's `auth`, an agent file's `auth` or `mcp-servers` headers, and a hook's `env`. mw collects them per agent file, so each stage's job gets only the secrets its own file (after inheritance) refers to. References resolve in the secret store of the event adapter, because that is where stage jobs run and read them. Credentials for every other system (project tool API keys, agent keys, identity keys) live there too.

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
| Claude Managed Agents | None | The agent jobs sign in with GitHub OIDC through workload identity federation ([below](#claude-managed-agents)). No Anthropic key is stored in the repository or in CI. |
| Cursor | `MW_CURSOR_API_KEY` | Use a Cursor service account API key so runs are billed to the team pool and are not tied to a person who may leave. |
| claude-code-action | `MW_ANTHROPIC_API_KEY` or `MW_CLAUDE_CODE_OAUTH_TOKEN` | Use a workspace-scoped API key with a spend limit. |
| Claude cloud tasks | `MW_CLAUDE_ROUTINE_TOKEN` (+ variable `MW_CLAUDE_ROUTINE_ID`) | The token is per routine and has no read access, which is good: a leaked token can only fire that one routine, up to its rate limit. |

`mw doctor` validates each key with a harmless authenticated read where the vendor has one, and reports the identity behind it (for example the Cursor service account name).

## Claude Managed Agents

`claude-managed` stages reach the Claude API with [workload identity federation](https://platform.claude.com/docs/en/manage-claude/workload-identity-federation), so the factory stores no Anthropic key. The agent job runs in the GitHub environment `mw-agents`, has `permissions: id-token: write`, and exchanges its GitHub OIDC token (audience `https://api.anthropic.com`) for a short-lived Claude API access token. The rule's subject names the repository and the environment, so only the factory's agent jobs can sign in. Neither token is printed or written to a step output.

`_factory.md` names the ids. None of them is a secret:

```yaml
identities:
  anthropic:
    environment: mw-agents            # the GitHub environment of the agent jobs (default)
    federation-rule: fdrl_...         # the federation rule id
    organization: 00000000-...        # the organization UUID
    workspace: wrkspc_...             # only for a rule that spans several workspaces
    service-account: svac_...         # only for a rule that targets several service accounts
```

`mw apply` creates the GitHub environment and sets the Actions variables `ANTHROPIC_FEDERATION_RULE_ID` and `ANTHROPIC_ORGANIZATION_ID` (and `ANTHROPIC_WORKSPACE_ID`, `ANTHROPIC_SERVICE_ACCOUNT_ID` when given) from these keys. A key the file leaves out is a `manual` step: the variable must already exist.

The issuer and the rule are created by a person in the Claude Console, under Settings > Workload identity. `mw plan` prints both, with the repository and environment filled in, when the variables are missing, and `mw doctor` prints them when the ids are not configured:

1. Add the issuer `github-actions` with the issuer URL `https://token.actions.githubusercontent.com` and JWKS discovery.
2. Create a service account in the workspace the factory uses.
3. Add a rule for that issuer: subject prefix `repo:<owner>/<repo>:environment:mw-agents`, audience `https://api.anthropic.com`, claim `repository_owner` equal to `<owner>`, target the service account, scope `workspace:developer`.
4. Copy the rule id (`fdrl_...`) and the organization id (Settings > Organization) into `identities.anthropic`, then run `mw apply`.

mw does not create the issuer or the rule through the Admin API, because that needs an admin key, and an admin key is never stored in the repository or CI.

## Local authentication (the person running mw)

mw needs credentials for each system in the factory for `plan`, `apply`, `status`, and `doctor`. Each adapter defines a resolution order. The pattern is the same everywhere: an environment variable first, then a token mw stored in the OS keychain (via the `keyring` crate) from `mw auth login <system>`, then the vendor's own CLI if it is installed. No vendor CLI is required.

| System | Resolution order |
| --- | --- |
| GitHub | `GH_TOKEN` or `GITHUB_TOKEN`; keychain from `mw auth login github` (OAuth device flow with millwright's client id); `gh auth token` if `gh` is installed |
| Cursor, Anthropic | Only needed for `doctor` checks: `MW_CURSOR_API_KEY`, `MW_ANTHROPIC_API_KEY` in the environment |
| Claude Managed Agents | For `plan`, `apply`, and `doctor`: `ANTHROPIC_API_KEY`; `ANTHROPIC_AUTH_TOKEN`; a federation rule (`ANTHROPIC_FEDERATION_RULE_ID`, `ANTHROPIC_ORGANIZATION_ID`) with `ANTHROPIC_IDENTITY_TOKEN_FILE` or `ANTHROPIC_IDENTITY_TOKEN`; the `ant` CLI login. A local key stays on the laptop. |
| Linear (later) | `LINEAR_API_KEY`; keychain |

`mw doctor` shows, per system, which credential it found, which permissions are missing, and why each is needed.

## Threats this design addresses

| Threat | Mitigation |
| --- | --- |
| Secret pasted into an agent file or `_factory.md` | Literal values rejected where a reference is expected; token-shape scan across frontmatter and prompt bodies. |
| Identity key leaks from a job | Key is in exactly the jobs that obtain credentials; credentials are short-lived and narrowed; no identity can change job definitions, secrets, or administration. |
| Agent obtains an identity key | Agents never receive keys or the credential-minting environment. They receive at most a narrowed credential, or none (Cursor uses its own GitHub integration). |
| Stale key after a person leaves | Keys belong to the factory identity, not a person; rotation is one command. |
| A personal token tied to one person | Not used anywhere in the factory. The Copilot adapter (needs a user token) is deferred past v0.1 for this reason. |

## GitHub adapter: the factory GitHub App

This section applies to the first-release GitHub adapters (`github-issues`, `github`, `github-actions`). They share one GitHub App, configured under `identities.github` with `kind: github-app`. The app is either created for the factory (default) or a [shared org-wide app](#shared-org-wide-app). A reduced [token-only mode](#token-only-mode) needs no app.

### Why a GitHub App

1. **Chaining.** Events caused by the workflow's `GITHUB_TOKEN` do not start new workflow runs (except `workflow_dispatch` and `repository_dispatch`; see [GitHub's docs](https://docs.github.com/en/actions/concepts/security/github_token)). millwright advances a task by changing its stage label, and that label change must start the next stage's workflow. A GitHub App installation token does trigger workflows.
2. **Attribution.** Writes show as `acme-web-factory[bot]`, not `github-actions[bot]` and not a person.
3. **Least privilege.** Installation tokens are short-lived (one hour), can be narrowed per request to a subset of the app's permissions and to one repository, and never belong to a person. A personal access token has none of these properties.
4. **Bot gates.** claude-code-action refuses bot actors unless listed in `allowed_bots`. A dedicated app gives mw one exact name to list.

The app has **no webhook** (`hook_attributes.active: false`).

Teams that cannot create or install an app can use [token-only mode](#token-only-mode), with the losses listed there.

### Permissions

| Permission | Level | Needed when |
| --- | --- | --- |
| `metadata` | read | Always (GitHub requires it). |
| `issues` | write | `project-tool: github-issues`: stage labels, state comment, handoffs. |
| `pull_requests` | write | Any stage is pull-request-scoped or opens pull requests. |
| `contents` | write | A stage creates branches (Cursor `branch.control`) or mw opens pull requests from pushed branches. Otherwise `read`. |
| `actions` | read | A stage uses the `ci-logs` context or the `ci-green` check. |
| `checks` | read | `ci-green` check, or `check_suite` triggers. |
| `actions` | write | Only in the factory repository layout with `events.forward: true`, and only on the home repository: forwarding jobs in the targets dispatch `mw-signal.yml` there. The token minted for forwarding holds nothing else. |
| `organization_projects` | write | Only with `stage-marker: project-field` or a `set-status` hook. |
| `workflows` | — | **Never.** A push with a factory-app token that touches `.github/workflows/` fails, which is the intent. This covers only tokens mw mints (mw itself, claude-code-action). Agents that push with their own vendor integration (Cursor, Claude cloud tasks) are not bound by it; see [0007](0007-security.md#workflow-files-and-vendor-identities). |
| `secrets`, `administration` | — | **Never.** Secrets are written by the person running `mw apply`, with their own credentials. |

At run time each stage mints a token with only what that stage needs. The plan stage gets `issues: write` and `contents: read`; the code stage gets `contents: write` too; the review stage gets `pull_requests: write` and `contents: read`. The app holds the union; each token holds a subset.

The token of the outputs step holds only what the declared output kinds need, plus `metadata: read`. `comment` and `add-labels` need `issues: write`. `open-pr` needs `contents: write` and `pull_requests: write`. `review` needs `pull_requests: write`. The adapter code maps the needs to a permission set (`outputs_permissions`). It refuses any other scope, such as `administration`, `workflows`, `secrets`, or `actions`. It mints the token for one repository (`mint_outputs_token`) and compares the permissions that GitHub reports with the request. It fails with an error when the token holds more than the request. The outputs step builds its grant from the permissions in the minted token, so a write that the token cannot make is rejected before the request. The test fake of GitHub also enforces the grant on each request, so a write outside the grant fails at the code host with `403`, and a read of another repository fails with `404`.

### Creating the app: manifest flow

Built in slice 20: `mw app create` runs this flow, and `mw plan` and `mw apply` report a missing app as a blocked step that names `mw app create`; they do not create it. The static page is `site/app/index.html`. `mw` embeds a copy at `crates/millwright-adapters/assets/app/index.html`, because a published crate cannot read a file outside its directory; a test keeps the two byte-identical. Publishing `site/` to GitHub Pages and a recorded run against a real GitHub App are not part of this slice, because they need a real app. The tests use a fake of GitHub that checks the JWT that mw signs with the key it was given.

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

Headless (no local browser, for example over SSH): `mw app create --headless`, or automatic when mw finds no browser. The manifest must reach GitHub as a form `POST`, which a plain link cannot do, so:

1. mw prints one URL to open in a browser on any machine. It points to a static page in the millwright repository's GitHub Pages site, and carries the manifest, the owner, and the `state` value in the URL fragment (after `#`). Browsers never send the fragment to the server, so the page's host never sees the manifest. The page's script builds the form and submits it to GitHub.
2. The manifest's `redirect_url` is the same static page, which shows the `code` and `state` GitHub returned, with a copy button.
3. The person pastes the code (or the whole URL) back into mw. mw checks `state` and continues at step 4 above.

The page has no backend and stores nothing. For machines that cannot reach the Pages site, `--html <path>` writes the same page as a local file to open in any browser. The code is single-use and expires one hour after GitHub issues it.

Using an existing app: `identities.github.existing` skips creation. `apply` checks that the app id variable and key secret exist, that a JWT signed with the key is accepted, that the app is installed on the repository, and that its permissions cover the computed set. Missing permissions are shown as a planned change the person makes in the app settings.

### Shared org-wide app

One app per factory is the default. mw also supports one factory app shared by many repositories in an organization, which reduces app sprawl and puts the app under a platform team's control.

- An organization owner creates it once with `mw app create --shared --org acme`. Its permissions are the set the platform team allows factories to use (by default, every permission in the table above), because GitHub sets permissions per app, not per installation. The key goes into an organization secret shared with selected repositories only.
- A factory uses it with `existing` plus `shared: true` in `identities.github`. mw records it as `referenced`: it never changes its permissions, never rotates or deletes its key, and never writes its secrets. `mw plan` shows a missing permission or a missing installation on one of the factory's repositories as a `manual` step for the app's owner.
- Least privilege still holds per job: every token is minted for one repository and only the permissions that job needs.
- The trade-off: one key can mint tokens for every repository the app is installed on. A leaked key affects all of them, so rotation is the platform team's job and `mw doctor` reports the key's age. A per-factory app keeps the blast radius to one factory.
- The platform team can govern every factory on the shared app with an org policy, which acts as a floor that factories can only tighten ([0008](0008-guardrails.md#the-policy-is-a-floor)).
- Bot gates name the shared bot (for example `acme-factory[bot]` in `allowed_bots`). Writes from every factory in the organization show as that one bot; the state comment and pull request bodies name the factory.

### Key rotation

`mw app rotate-key` opens the app settings page to generate a new key (GitHub has no API for app private key creation), accepts the downloaded PEM path or stdin, verifies it by signing a JWT, writes the new secret, then reminds the person to delete the old key in the browser. The command checks that no workflow run is in progress first, or warns.

### Actions secrets

`mw secrets set NAME` fetches the repository (or org) public key, encrypts the value with a libsodium sealed box as GitHub requires ([encrypting secrets for the REST API](https://docs.github.com/en/rest/guides/encrypting-secrets-for-the-rest-api)), and uploads it. mw uses the `dryoc` crate (a pure-Rust port of libsodium), which avoids a C libsodium dependency. The RustCrypto `crypto_box` crate was tried first, but its `crypto_secretbox` lock entry trips the gitleaks `generic-api-key` rule, and it pins `curve25519-dalek` 4, which has an open advisory. A unit test opens a message that libsodium's `crypto_box_seal` sealed (made with PyNaCl for a fixed key), so the two agree. In jobs, `mw run` masks each value with `::add-mask::`, and each generated job's `env` lists exactly the secrets its stage references (no `secrets: inherit`).

Org-scoped secrets: writing them needs an organization admin. mw sets repository access on the org secret to "selected repositories" including only this repository, never "all repositories", unless `scope: org-all` is written explicitly in the secret reference ([0002](0002-agent-files.md#secret-references)), which fails lint `MW-S014`.

### Local GitHub authentication

`mw auth login github` uses the [OAuth device flow](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/authorizing-oauth-apps#device-flow) with millwright's own OAuth app, registered by liatrio-labs with device flow enabled. Its client id is public and built into `mw`; there is no client secret in the binary and no server. `gh` is not required.

1. mw requests a device code, prints the verification URL and the user code, and opens the browser if it can. This works over SSH too: the person opens the URL on any machine.
2. mw polls until the person approves, then stores the token in the OS keychain. With no keychain available, mw says so and tells the person to set `GH_TOKEN` instead; it never writes the token to a plain file.
3. `mw auth status` shows the account and scopes. `mw auth logout` removes the token from the keychain and prints the settings page where the person can revoke it.

mw asks for the scopes the person's commands need and asks again, with the reason, when a later command needs more. Organizations that restrict third-party OAuth apps must approve millwright's app once, or use `GH_TOKEN`. `MW_GITHUB_CLIENT_ID` overrides the built-in client id for organizations that register their own OAuth app.

Scopes for the person: `repo` (or fine-grained: contents, issues, pull requests, administration read, secrets write, variables write on the repository), `workflow` only if `apply --pr` pushes generated workflow files, `read:org` for org checks, `admin:org` only for org-scoped secrets.

### Token-only mode

`identities.github: { kind: actions-token }` runs the factory without a GitHub App. Every job uses the workflow's own `GITHUB_TOKEN`, with per-job `permissions:` set by mw. Stages are chained with `workflow_dispatch`, which is one of the two events a `GITHUB_TOKEN` write can still start ([GitHub's docs](https://docs.github.com/en/actions/concepts/security/github_token)). Use it to try millwright, or where an organization does not allow new apps.

What changes:

- The finishing job of each stage calls `workflow_dispatch` on the next stage's workflow (with `actions: write`), instead of relying on a label change to start it. Labels are still set, but only for display. Reconcile re-triggers stages the same way.
- A person's actions still start jobs as usual: applying the intake label, moving a stage label, `/mw` commands.

What it loses, compared with an app:

| Loss | Why | Effect |
| --- | --- | --- |
| CI on factory pull requests | Pull requests opened or pushed with `GITHUB_TOKEN` do not start `pull_request` workflows. | Required checks do not run until a person pushes to the branch or closes and reopens the pull request. `ci-green` checks and the `ci-logs` context are rejected (`MW0416`). |
| A distinct identity | Every write shows as `github-actions[bot]`, the same as any other workflow in the repository. | Reviewers cannot tell factory writes from other automation. claude-code-action needs `github-actions[bot]` in `allowed_bots`. |
| Strong task-record authorship | Any workflow in the repository can write as `github-actions[bot]`. | mw also checks that the run that wrote a task record is an `mw-*` workflow run (through the run id stored in the record), and ignores the record otherwise. This is weaker than an app identity only the factory holds. |
| Projects | `GITHUB_TOKEN` cannot access organization Projects. | `stage-marker: project-field` and `set-status` hooks are rejected (`MW0416`). |
| Several repositories | A job's `GITHUB_TOKEN` is limited to its own repository. | The factory repository layout is rejected (`MW0416`). |
| Settings | Opening pull requests with `GITHUB_TOKEN` needs the repository setting "Allow GitHub Actions to create and approve pull requests". | `mw doctor` fails when an agent opens pull requests and the setting is off. `mw plan` lists it as a `manual` change, and `mw apply` prints it as a manual step and does not change the setting. |

Built in slice 32, except the dispatch itself, which the stage runner makes. `mw validate` rejects the unsupported cases with `MW0416`. The generator writes each job with its own `permissions:` (`actions: write` only on the jobs that dispatch, and `actions: read` on every job, because the check of the run that wrote a task record reads the run) and `GH_TOKEN` set to `GITHUB_TOKEN`, and the stage workflows take an `item` input. A task record counts only if its `written_by_run` names a run of a workflow whose path starts with `.github/workflows/mw-`; the adapter reads the run with `GET /repos/{owner}/{repo}/actions/runs/{id}` and treats a record from any other run as absent. `mw plan` reads `GET /repos/{owner}/{repo}/actions/permissions/workflow` only in this mode and only when an agent has the `open-pr` output.

What it keeps: per-job least privilege (each job's `permissions:` block), short-lived tokens (they expire when the job ends), safe outputs, limits, approvals, and the no-workflows rule (`GITHUB_TOKEN` cannot be given the `workflows` permission). Moving to an app later is `mw apply` after changing `kind`; the plan shows the app creation and the regenerated jobs.


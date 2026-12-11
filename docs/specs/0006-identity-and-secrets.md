# 0006: Identity and secrets

- Status: Draft
- Applies to: v0.1

The first part of this spec is neutral: why the factory needs its own identities, how secrets are referenced, and how the person running `fact` authenticates. The [GitHub adapter section](#github-adapter-the-factory-github-app) describes the factory GitHub App used by the first-release adapters.

## Factory identities

The factory acts in each system it writes to (project tool, code host, event source) as a dedicated bot identity, not as a person and not as the event source's default job identity. The reasons are the same in every system:

1. **Chaining.** A write by the factory must be able to start the next step. Some systems deliberately do not start jobs for writes by their default job identity (GitHub's `GITHUB_TOKEN` is the known case).
2. **Attribution.** Comments, stage changes, and pull requests from the factory show as the factory. Reviewers can tell factory work from human work, and audit logs name the factory.
3. **Least privilege.** Credentials are short-lived where the system allows, narrowed per stage, and never belong to a person who may leave.
4. **Bot gates.** Tools that refuse bot actors unless they are listed (claude-code-action's `allowed_bots`) need one exact name to list.

Each adapter declares the identity kind it needs, how to create it (API, or a `manual` step), how to narrow its credentials per stage, and which permissions each stage needs. Adapters on the same vendor share one identity (the GitHub adapters share one GitHub App). The identity has no inbound endpoint: nothing receives events on fact's behalf. It exists only to obtain credentials inside the team's own jobs. This keeps the no-control-plane rule.

Rules that apply to every identity:

- fact computes the identity's permissions from the factory, not from a fixed template.
- At run time each stage obtains credentials with only what that stage needs, where the system can narrow them.
- No identity ever gets permission to change the event source's job definitions (on GitHub, `workflows`), to manage secrets, or to administer the system. The person running `fact apply` does those writes with their own credentials.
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
api-key: { secret: FACT_CURSOR_API_KEY }               # secret in the event adapter's store
api-key: { secret: FACT_CURSOR_API_KEY, scope: org }   # explicit scope, if the store has scopes
app_id:  { variable: FACT_APP_ID }                     # non-secret variable in the same store
api-key: { env: CURSOR_API_KEY }                     # local development only
```

References can appear in a profile's `auth`, an agent file's `auth` or `mcp-servers` headers, and a hook's `env`. fact collects them per agent file, so each stage's job gets only the secrets its own file (after inheritance) refers to. References resolve in the secret store of the event adapter, because that is where stage jobs run and read them. Credentials for every other system (project tool API keys, agent keys, identity keys) live there too.

How references are used:

| Phase | What fact does with a reference |
| --- | --- |
| `validate` | Checks the name format and that it is a reference, not a literal. Scans for token-shaped literals anywhere. |
| `plan` | Lists secret names through the store's API (names only; stores do not return values) and marks each `exists` or `missing`. |
| `apply` | Writes only the secrets fact itself produces (identity keys). Blocks on missing user secrets with the exact `fact secrets set` command. |
| Job generation | Each stage job receives exactly the secrets that stage references. No "inherit all", no job-wide dumps. |
| `fact run` | Reads values from the environment the job provided. Masks each value in the event source's log before any output. Never logs them, never passes them to agents unless the stage config says so (MCP headers). |

`fact secrets set NAME` reads the value from a hidden prompt or stdin and writes it to the event adapter's store through the adapter. The value is held in a zeroizing buffer and never written to disk.

### Provider credentials

| Adapter | Secret | Recommendation |
| --- | --- | --- |
| Claude Managed Agents | None | The agent jobs sign in with GitHub OIDC through workload identity federation ([below](#claude-managed-agents)). No Anthropic key is stored in the repository or in CI. |
| Cursor | `FACT_CURSOR_API_KEY` | Use a Cursor service account API key so runs are billed to the team pool and are not tied to a person who may leave. |
| claude-code-action | `FACT_ANTHROPIC_API_KEY` or `FACT_CLAUDE_CODE_OAUTH_TOKEN` | Use a workspace-scoped API key with a spend limit. |
| Claude cloud tasks | `FACT_CLAUDE_ROUTINE_TOKEN` (+ variable `FACT_CLAUDE_ROUTINE_ID`) | The token is per routine and has no read access, which is good: a leaked token can only fire that one routine, up to its rate limit. |

`fact doctor` validates each key with a harmless authenticated read where the vendor has one, and reports the identity behind it (for example the Cursor service account name).

## Claude Managed Agents

`claude-managed` stages reach the Claude API with [workload identity federation](https://platform.claude.com/docs/en/manage-claude/workload-identity-federation), so the factory stores no Anthropic key. The agent job runs in the GitHub environment `fact-agents`, has `permissions: id-token: write`, and exchanges its GitHub OIDC token (audience `https://api.anthropic.com`) for a short-lived Claude API access token. The rule's subject names the repository and the environment, so only the factory's agent jobs can sign in. Neither token is printed or written to a step output.

`_factory.md` names the ids. None of them is a secret:

```yaml
identities:
  anthropic:
    environment: fact-agents            # the GitHub environment of the agent jobs (default)
    federation-rule: fdrl_...         # the federation rule id
    organization: 00000000-...        # the organization UUID
    workspace: wrkspc_...             # only for a rule that spans several workspaces
    service-account: svac_...         # only for a rule that targets several service accounts
```

`fact apply` creates the GitHub environment and sets the Actions variables `ANTHROPIC_FEDERATION_RULE_ID` and `ANTHROPIC_ORGANIZATION_ID` (and `ANTHROPIC_WORKSPACE_ID`, `ANTHROPIC_SERVICE_ACCOUNT_ID` when given) from these keys. A key the file leaves out is a `manual` step: the variable must already exist.

The issuer and the rule are created by a person in the Claude Console, under Settings > Workload identity. `fact plan` prints both, with the repository and environment filled in, when the variables are missing, and `fact doctor` prints them when the ids are not configured:

1. Add the issuer `github-actions` with the issuer URL `https://token.actions.githubusercontent.com` and JWKS discovery.
2. Create a service account in the workspace the factory uses.
3. Add a rule for that issuer: subject prefix `repo:<owner>/<repo>:environment:fact-agents`, audience `https://api.anthropic.com`, claim `repository_owner` equal to `<owner>`, target the service account, scope `workspace:developer`.
4. Copy the rule id (`fdrl_...`) and the organization id (Settings > Organization) into `identities.anthropic`, then run `fact apply`.

fact does not create the issuer or the rule through the Admin API, because that needs an admin key, and an admin key is never stored in the repository or CI.

## Local authentication (the person running fact)

fact needs credentials for each system in the factory for `plan`, `apply`, `status`, and `doctor`. Each adapter defines a resolution order. The pattern is the same everywhere: an environment variable first, then a token fact stored in the OS keychain (via the `keyring` crate) from `fact auth login <system>`, then the vendor's own CLI if it is installed. No vendor CLI is required.

| System | Resolution order |
| --- | --- |
| GitHub | `GH_TOKEN` or `GITHUB_TOKEN`; keychain from `fact auth login github` (OAuth device flow with fact's client id); `gh auth token` if `gh` is installed |
| Cursor, Anthropic | Only needed for `doctor` checks: `FACT_CURSOR_API_KEY`, `FACT_ANTHROPIC_API_KEY` in the environment |
| Claude Managed Agents | For `plan`, `apply`, and `doctor`: `ANTHROPIC_API_KEY`; `ANTHROPIC_AUTH_TOKEN`; a federation rule (`ANTHROPIC_FEDERATION_RULE_ID`, `ANTHROPIC_ORGANIZATION_ID`) with `ANTHROPIC_IDENTITY_TOKEN_FILE` or `ANTHROPIC_IDENTITY_TOKEN`; the `ant` CLI login. A local key stays on the laptop. |
| Linear (later) | `LINEAR_API_KEY`; keychain |

`fact doctor` shows, per system, which credential it found, which permissions are missing, and why each is needed.

## Threats this design addresses

| Threat | Mitigation |
| --- | --- |
| Secret pasted into an agent file or `_factory.md` | Literal values rejected where a reference is expected; token-shape scan across frontmatter and prompt bodies. |
| Identity key leaks from a job | Key is in exactly the jobs that obtain credentials; credentials are short-lived and narrowed; no identity can change job definitions, secrets, or administration. |
| Agent obtains an identity key | Agents never receive keys or the credential-minting environment. They receive at most a narrowed credential, or none (Cursor uses its own GitHub integration). |
| Stale key after a person leaves | Keys belong to the factory identity, not a person; rotation is one command. |
| A personal token tied to one person | Not used anywhere in the factory. The Copilot adapter (needs a user token) is deferred past v0.1 for this reason. |

## GitHub adapter: the factory GitHub App

This section applies to the first-release GitHub adapters (`github-issues`, `github`, `github-actions`). By default (`identities.github.mode: liatrio`, or omitted), every factory uses the Liatrio-hosted public GitHub App `fact` paired with a stateless OIDC token broker (`https://broker.fact.liatr.io`), storing **no GitHub App private key or secret in the repository**. Full design, threat model, and self-hosting instructions live in [0010: GitHub Identity Broker](0010-github-identity-broker.md). A reduced [token-only mode](#token-only-mode) needs no app.

### Why a GitHub App + OIDC broker

1. **Chaining.** Events caused by the workflow's `GITHUB_TOKEN` do not start new workflow runs (except `workflow_dispatch` and `repository_dispatch`; see [GitHub's docs](https://docs.github.com/en/actions/concepts/security/github_token)). fact advances a task by changing its stage label, and that label change must start the next stage's workflow. A GitHub App installation token does trigger workflows.
2. **Attribution.** Writes show as `fact[bot]` (or `<app>[bot]` for a self-hosted broker), not `github-actions[bot]` and not a person.
3. **Zero private keys in repositories.** The app's private key is held on the Vercel broker as a sensitive environment variable (`FACT_GITHUB_APP_PRIVATE_KEY`), read only at runtime and never stored in user repositories. Generated workflows hold `permissions: { attestations: read, contents: read, id-token: write }`, run in the `fact-agents` environment (configured by `fact apply` to deploy from the default branch only), and call `fact run token` (or `fact run token --read-only` in `agent` jobs) to exchange their GitHub Actions OIDC JWT for a 1-hour installation token scoped to that single repository.
4. **Bot gates.** claude-code-action refuses bot actors unless listed in `allowed_bots`. The app gives fact one exact name to list (`fact[bot]`).

The app has **no webhook** (`hook_attributes.active: false`).

Teams that cannot install an app can use [token-only mode](#token-only-mode), with the losses listed there. Teams that prefer to hold the GitHub App key in their own Vercel account can self-host `crates/fact-broker` using `infra/broker/README.md` and set `identities.github.broker-url` and `identities.github.app` ([0010](0010-github-identity-broker.md#deployment-and-self-hosted-setup)).

### Setup

1. Install the `fact` GitHub App on your repository at `https://github.com/apps/fact/installations/new`. `fact init`, `fact plan`, and `fact doctor` check whether the app is installed and print the install URL if it is not.
2. Run `fact apply`. It creates (or reconciles) the `fact-agents` GitHub environment with a custom deployment branch policy allowing only the repository's default branch, and writes workflows that call `fact run token`.

### Permissions

| Permission | Level | Needed when |
| --- | --- | --- |
| `metadata` | read | Always (GitHub requires it). |
| `issues` | write | `project-tool: github-issues`: stage labels, state comment, handoffs. |
| `pull_requests` | write | Any stage is pull-request-scoped or opens pull requests. |
| `contents` | write | A stage creates branches or fact opens pull requests from pushed branches. Otherwise `read`. |
| `checks` | read | `ci-green` check, or `check_suite` triggers. |
| `workflows` | — | **Never.** A push with a factory-app token that touches `.github/workflows/` fails, which is the intent. This covers only tokens fact mints (fact itself, claude-code-action). Agents that push with their own vendor integration (Cursor, Claude cloud tasks) are not bound by it; see [0007](0007-security.md#workflow-files-and-vendor-identities). |
| `secrets`, `administration` | — | **Never.** Secrets are written by the person running `fact apply`, with their own credentials. |

In `agent` jobs, `fact run token --read-only` requests a read-only installation token (`contents: read`, `issues: read`, `pull_requests: read`, `checks: read`, `metadata: read`). In `prepare`, `finish`, `signal`, `forward`, and `reconcile` jobs, `fact run token` requests the repository-scoped installation token and writes it to a `0600` file (`FACT_TOKEN_FILE=${{ runner.temp }}/fact-token`) after emitting `::add-mask::`; no token ever passes through a step output (`$GITHUB_OUTPUT`). The outputs step validates every write against the declared `outputs` grant (`Grant::from_permissions`) before making any API call.

### Actions secrets

`fact secrets set NAME` fetches the repository (or org) public key, encrypts the value with a libsodium sealed box as GitHub requires ([encrypting secrets for the REST API](https://docs.github.com/en/rest/guides/encrypting-secrets-for-the-rest-api)), and uploads it. fact uses the `dryoc` crate (a pure-Rust port of libsodium), which avoids a C libsodium dependency. The RustCrypto `crypto_box` crate was tried first, but its `crypto_secretbox` lock entry trips the gitleaks `generic-api-key` rule, and it pins `curve25519-dalek` 4, which has an open advisory. A unit test opens a message that libsodium's `crypto_box_seal` sealed (made with PyNaCl for a fixed key), so the two agree. In jobs, `fact run` masks each value with `::add-mask::`, and each generated job's `env` lists exactly the secrets its stage references (no `secrets: inherit`).

Org-scoped secrets: writing them needs an organization admin. fact sets repository access on the org secret to "selected repositories" including only this repository, never "all repositories", unless `scope: org-all` is written explicitly in the secret reference ([0002](0002-agent-files.md#secret-references)), which fails lint `MW-S014`.

### Local GitHub authentication

`fact auth login github` uses the [OAuth device flow](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/authorizing-oauth-apps#device-flow) with fact's own OAuth app, registered by liatrio-labs with device flow enabled. Its client id is public and built into `fact`; there is no client secret in the binary and no server. `gh` is not required.

1. fact requests a device code, prints the verification URL and the user code, and opens the browser if it can. This works over SSH too: the person opens the URL on any machine.
2. fact polls until the person approves, then stores the token in the OS keychain. With no keychain available, fact says so and tells the person to set `GH_TOKEN` instead; it never writes the token to a plain file.
3. `fact auth status` shows the account and scopes. `fact auth logout` removes the token from the keychain and prints the settings page where the person can revoke it.

fact asks for the scopes the person's commands need and asks again, with the reason, when a later command needs more. Organizations that restrict third-party OAuth apps must approve fact's app once, or use `GH_TOKEN`. `FACT_GITHUB_CLIENT_ID` overrides the built-in client id for organizations that register their own OAuth app.

Scopes for the person: `repo` (or fine-grained: contents, issues, pull requests, administration read, secrets write, variables write on the repository), `workflow` only if `apply --pr` pushes generated workflow files, `read:org` for org checks, `admin:org` only for org-scoped secrets.

### Token-only mode

`identities.github: { kind: actions-token }` runs the factory without a GitHub App. Every job uses the workflow's own `GITHUB_TOKEN`, with per-job `permissions:` set by fact. Stages are chained with `workflow_dispatch`, which is one of the two events a `GITHUB_TOKEN` write can still start ([GitHub's docs](https://docs.github.com/en/actions/concepts/security/github_token)). Use it to try fact, or where an organization does not allow new apps.

What changes:

- The finishing job of each stage calls `workflow_dispatch` on the next stage's workflow (with `actions: write`), instead of relying on a label change to start it. Labels are still set, but only for display. Reconcile re-triggers stages the same way.
- A person's actions still start jobs as usual: applying the intake label, moving a stage label, `/fact` commands.

What it loses, compared with an app:

| Loss | Why | Effect |
| --- | --- | --- |
| CI on factory pull requests | Pull requests opened or pushed with `GITHUB_TOKEN` do not start `pull_request` workflows. | Required checks do not run until a person pushes to the branch or closes and reopens the pull request. `ci-green` checks and the `ci-logs` context are rejected (`MW0416`). |
| A distinct identity | Every write shows as `github-actions[bot]`, the same as any other workflow in the repository. | Reviewers cannot tell factory writes from other automation. claude-code-action needs `github-actions[bot]` in `allowed_bots`. |
| Strong task-record authorship | Any workflow in the repository can write as `github-actions[bot]`. | fact also checks that the run that wrote a task record is an `fact-*` workflow run (through the run id stored in the record), and ignores the record otherwise. This is weaker than an app identity only the factory holds. |
| Projects | `GITHUB_TOKEN` cannot access organization Projects. | `stage-marker: project-field` and `set-status` hooks are rejected (`MW0416`). |
| Several repositories | A job's `GITHUB_TOKEN` is limited to its own repository. | The factory repository layout is rejected (`MW0416`). |
| Settings | Opening pull requests with `GITHUB_TOKEN` needs the repository setting "Allow GitHub Actions to create and approve pull requests". | `fact doctor` fails when an agent opens pull requests and the setting is off. `fact plan` lists it as a `manual` change, and `fact apply` prints it as a manual step and does not change the setting. |

Built in slice 32, except the dispatch itself, which the stage runner makes. `fact validate` rejects the unsupported cases with `MW0416`. The generator writes each job with its own `permissions:` (`actions: write` only on the jobs that dispatch, and `actions: read` on every job, because the check of the run that wrote a task record reads the run) and `GH_TOKEN` set to `GITHUB_TOKEN`, and the stage workflows take an `item` input. A task record counts only if its `written_by_run` names a run of a workflow whose path starts with `.github/workflows/fact-`; the adapter reads the run with `GET /repos/{owner}/{repo}/actions/runs/{id}` and treats a record from any other run as absent. `fact plan` reads `GET /repos/{owner}/{repo}/actions/permissions/workflow` only in this mode and only when an agent has the `open-pr` output.

What it keeps: per-job least privilege (each job's `permissions:` block), short-lived tokens (they expire when the job ends), safe outputs, limits, approvals, and the no-workflows rule (`GITHUB_TOKEN` cannot be given the `workflows` permission). Moving to an app later is `fact apply` after changing `kind`; the plan shows the app creation and the regenerated jobs.


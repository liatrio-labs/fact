# 0010: GitHub Identity Broker

- Status: Accepted (2026-12-09; updated 2026-12-10 for Vercel)
- Applies to: v0.1

This spec defines millwright's default GitHub identity: one Liatrio-owned public GitHub App (`millwright`) paired with an OpenID Connect (OIDC) token broker (`millwright-broker`). It records the architecture, the decision record, the broker's security rules, the threat model, and the deployment steps for Liatrio and self-hosted operators.

## Overview

1. **One public GitHub App (`millwright`)**, owned by Liatrio. Users install it on selected repositories (`https://github.com/apps/millwright/installations/new`). It has no webhook. Its repository permissions are:
   - `contents`: read and write
   - `pull_requests`: read and write
   - `issues`: read and write
   - `checks`: read
   - `actions`: read
   - `metadata`: read (required by GitHub)
   It never holds `workflows`, `secrets`, or `administration`.
2. **An OIDC token broker (`millwright-broker`)**, modeled on [Octo STS](https://github.com/octo-sts/app) and deployed as Vercel Functions on Vercel's Rust runtime (`crates/millwright-broker/`). The broker reads the GitHub App private key from the Vercel sensitive environment variable `MW_GITHUB_APP_PRIVATE_KEY` at runtime and writes each mint attempt as an append-only JSON object in a private Vercel Blob store.
3. **Zero secrets in repositories or organizations.** Generated GitHub Actions workflows run in the `mw-agents` environment with `permissions: id-token: write`. A step calls `mw run token`, which sends the job's GitHub Actions OIDC token to `https://broker.millwright.liatr.io/token` and receives a 1-hour installation token scoped to that single repository and that workflow's permissions.
4. **Configuration, not separate code paths.** The broker URL, OIDC audience, app slug, and environment name live under `identities.github` in `_factory.md` with Liatrio-hosted defaults:

```yaml
identities:
  github:
    mode: liatrio                                   # default; only broker mode supported now
    app: millwright                                 # GitHub App slug
    broker-url: https://broker.millwright.liatr.io  # OIDC token broker URL
    audience: https://broker.millwright.liatr.io    # OIDC aud claim (defaults to broker-url)
    environment: mw-agents                          # GitHub environment (default branch only)
```

When `identities.github` is omitted, `mw` uses these defaults.

## Decision record (2026-12-09)

### Problem

A per-repository GitHub App creates unnecessary setup work for every team (Casey, 2026-12-09). Each repository had to run a manifest flow, install its own app, and store and rotate a private key secret.

Millwright still needs a GitHub App rather than relying only on `GITHUB_TOKEN`. Enterprise policies often block `GITHUB_TOKEN` from opening pull requests. A person cannot approve their own pull request, so a bot-opened pull request keeps human review intact. Factory writes also need a distinct bot identity (`millwright[bot]`) for attribution, audit trails, and workflow chaining.

### Options considered

| Option | Summary | Trade-offs |
| --- | --- | --- |
| Per-factory GitHub App (old default) | Each repo creates its own app via manifest flow and stores `MW_APP_PRIVATE_KEY` as a repo secret. | High setup friction, app sprawl, private key stored in repo secrets and rotated by hand. |
| Shared org app with key in org secrets | One org-owned app; private key stored in org Actions secrets shared with selected repos. | Requires org-admin setup, secret distribution, and key rotation; leaking the secret exposes every repo on the app. |
| One Liatrio-hosted public app + OIDC broker | One public `millwright` app installed on selected repos; broker exchanges GitHub OIDC tokens for 1-hour least-privilege installation tokens. | One-click install, zero secrets in repos or orgs. Requires operating the broker and protecting its signing key. |
| Self-hosted broker + org-owned app | An organization deploys the same broker and its own GitHub App, pointing `broker-url`, `audience`, and `app` at its deployment. | Full key custody and network control; extra operational work for the organization. |

Prior art considered: Renovate, CodeRabbit, and Copilot use a vendor-hosted public GitHub App; `claude-code-action` uses an OIDC token exchange; [Octo STS](https://github.com/octo-sts/app) is an open-source OIDC-to-GitHub-App broker.

Millwright runs its own broker rather than stock Octo STS because stock Octo STS takes a caller-supplied `scope` (`owner/repo`) and reads per-repo `.sts.yaml` trust policies. Millwright's broker rejects all caller-supplied repository selectors, derives the repository solely from `repository_id`, verifies the repository's default branch from GitHub, enforces millwright's workflow-to-permission table with no per-repo policy files, and rejects `pull_request_target` and fork contexts directly.

### Decision

1. **Liatrio-hosted app plus broker (`mode: liatrio`) is the default and the only supported broker mode now.**
2. **Self-hosted remains possible with no redesign** because `broker-url`, `audience`, and `app` are configuration values, not separate code paths.
3. **Old per-repo app and private-key-in-secret paths are removed completely.** `mw app create`, `mw app show`, `mw app rotate-key`, the manifest flow, `MW_APP_ID`, and `MW_APP_PRIVATE_KEY` are deleted from the CLI.

### Decision change (2026-12-10): Move from GCP to Vercel

On 2026-12-10, Casey replaced the Google Cloud Platform (GCP) deployment plan (Cloud Run, Cloud KMS, Cloud Logging, Dockerfile, and OpenTofu) with Vercel Functions, a Vercel sensitive environment variable, and Vercel Blob.

Operating a two-endpoint stateless broker on GCP required a dedicated GCP project, container builds, an Artifact Registry repository, a Cloud KMS key ring and import job, a Cloud Logging sink, and five OpenTofu files. Liatrio already operates Vercel. Moving the broker to Vercel eliminates every GCP dependency and reduces deployment configuration to one `vercel.json` file (`crates/millwright-broker/vercel.json`), four environment variables, and a private Vercel Blob store.

Vercel's first-party Rust runtime (`@vercel/rust`, `vercel_runtime` v2) is stable and builds `crates/millwright-broker/api/healthz.rs` and `crates/millwright-broker/api/token.rs` directly from the Cargo workspace. All broker policy logic, JWT verification, and security tests remain in Rust with no language rewrite.

This change trades hardware-isolated Cloud KMS signing for simpler operations. The GitHub App private key lives in `MW_GITHUB_APP_PRIVATE_KEY` as a Vercel sensitive environment variable, read only at runtime and never logged. Anyone with access to the Vercel project's environment variables or deployment pipeline can read or use the key. Casey accepted this risk on 2026-12-10. All Cloud Run, Cloud KMS, Google Cloud Storage (GCS), Dockerfile, and GCP OpenTofu paths have been removed with no fallback.

### How the broker knows a workflow is millwright's

1. **Question.** Checking `job_workflow_ref` against a local path (`.github/workflows/mw-*.yml`) on the default branch proves only that the job ran from that path on the default branch. It does not prove millwright generated the file.
2. **Option A: central reusable workflows in `liatrio-labs/millwright` at release tags.** Thin caller workflows in each user repo invoke `liatrio-labs/millwright/.github/workflows/<name>.yml@vX.Y.Z`, and the broker pins `job_workflow_ref` to those release tags.
   - *Pros:* GitHub signs `job_workflow_ref` so the workflow identity is unforgeable; upgrades happen by bumping one tag.
   - *Cons:* runtime dependency on a central repository, less ability to hand-edit generated workflows, and a factory is no longer fully visible in its own repository.
3. **Option B: full generated workflows in each repo with a local path check.** `mw apply` writes the full workflow files into `.github/workflows/mw-*.yml`, and the broker verifies `job_workflow_ref` is one of those paths in the same repo on its default branch inside environment `mw-agents`.
4. **Decision (2026-12-09).** Casey chose **Option B** to keep full workflows visible and editable in each repository.
5. **Accepted residual risk and mitigations.** Anyone who can push to the default branch can edit a millwright workflow and obtain a broker token for that repository. Mitigations: branch protection on the default branch, per-job least privilege, an append-only mint audit log, and the rule that a bot approval never satisfies branch protection alone (a human approves the merge).
6. **Revisit trigger.** If broker tokens ever need to be trusted beyond the repository's own default-branch writers, reconsider Option A.

## Broker security rules

Every rule below is a hard requirement enforced by `millwright-broker` and covered by automated reject tests:

1. **No caller-selected repository.** The broker derives the target repository solely from the verified OIDC claim `repository_id`. Requests do not take a repository or scope parameter; any request carrying `repo`, `repository`, `repository_id`, `scope`, or `owner` in the query string or body is rejected (`400`). The installation token is minted with `repository_ids: [repository_id]` only.
2. **Match on IDs, not names.** The broker resolves `GET /repositories/{repository_id}` from GitHub and verifies both `repository.id == repository_id` and `repository.owner.id == repository_owner_id`, and checks that the app installation belongs to that owner ID. Renamed or transferred repositories cannot impersonate another repo.
3. **Verify JWT, `aud`, `iss`, and timestamps.** `iss` is pinned to `https://token.actions.githubusercontent.com`. `aud` must equal `MW_BROKER_AUDIENCE` (`https://broker.millwright.liatr.io`). Signatures are verified (`RS256`) against GitHub's JSON Web Key Set (JWKS) at `https://token.actions.githubusercontent.com/.well-known/jwks`. `exp`, `nbf`, and `iat` are checked with bounded clock skew.
4. **Local millwright workflow on the default branch in `mw-agents`.** `job_workflow_ref` must match `<canonical_owner>/<canonical_repo>/.github/workflows/<allowlisted_file>@refs/heads/<default_branch>`, where `<canonical_owner>/<canonical_repo>` and `<default_branch>` come from GitHub's `GET /repositories/{repository_id}`. The OIDC `ref` claim must equal `refs/heads/<default_branch>`, and the `environment` claim must equal `mw-agents`. `mw apply` configures the `mw-agents` GitHub environment with a custom deployment branch policy allowing only the default branch.
5. **Reject `pull_request_target` and forks.** Any token with `event_name == "pull_request_target"` is rejected. Any fork or pull-request ref context (`ref` starting with `refs/pull/`, non-empty `head_ref`, or `head_repository_id != repository_id`) is rejected.
6. **Least privilege per workflow and append-only audit log.** Each allowlisted workflow maps to its own minimal permission set (below). A job may optionally request `{"read_only": true}` to narrow its token to read-only within its workflow's scopes, never to widen it. Every mint attempt (granted or rejected) writes one append-only JSON object to private Vercel Blob containing `event`, `timestamp`, `outcome`, `reason`, `repository_id`, `repository_owner_id`, `job_workflow_ref`, `run_id`, `environment`, `installation_id`, and `permissions` — never the minted token, OIDC JWT, or app private key.
7. **No cross-repo tokens.** Every minted token is scoped to the single `repository_id` in the OIDC token. If cross-repo access is ever added later, the policy authorizing it must live on the target repository's default branch.
8. **Human merge approval.** A bot approval from `millwright[bot]` must never satisfy branch protection alone. Configure branch protection so a human reviewer approves every merge.

### Workflow-to-permissions map

| Workflow file | Permissions granted |
| --- | --- |
| `mw-signal.yml` | `issues: write`, `pull_requests: read`, `checks: read`, `actions: read` |
| `mw-reconcile.yml` | `issues: write`, `pull_requests: read`, `checks: read`, `actions: read` |
| `mw-stage-triage.yml` | `issues: write` |
| `mw-stage-planner.yml` | `issues: write`, `contents: read` |
| `mw-stage-reviewer.yml` | `issues: write`, `pull_requests: write`, `contents: read`, `checks: read`, `actions: read` |
| `mw-stage-coder.yml` | `issues: write`, `contents: write`, `pull_requests: write`, `checks: read`, `actions: read` |

Any other workflow path is rejected. With `{"read_only": true}`, the broker intersects `{contents: read, issues: read, pull_requests: read, checks: read, actions: read}` with the workflow's scopes (so `mw-stage-triage.yml` read-only receives only `issues: read`). The broker never grants `workflows`, `secrets`, or `administration`.

## Audit log storage, access, and retention

The broker writes each mint attempt to a private Vercel Blob store under `audit/YYYY/MM/DD/<unix_secs>-<16-hex-rand>.json`.

- **Access:** The store must be configured with `private` access. The broker sends `x-vercel-blob-access: private` on every `PUT`. Audit objects are readable only by Vercel project operators with Blob store access or holders of `BLOB_READ_WRITE_TOKEN`. Never connect a public Blob store.
- **Immutability:** The broker sends `x-allow-overwrite: 0` and `x-add-random-suffix: 0` with an 8-byte cryptographic random suffix per record, so concurrent invocations cannot overwrite prior records. The broker holds no delete or overwrite code paths.
- **Secret hygiene:** `AuditEvent` has no fields for the minted installation token, OIDC JWT, `MW_GITHUB_APP_PRIVATE_KEY`, or `BLOB_READ_WRITE_TOKEN`. Automated tests assert none of those values appear in the Blob request body or in `Debug` output.
- **Retention:** Keep audit objects for at least 365 days. Vercel Blob does not expire objects automatically, so operators prune date prefixes (`audit/YYYY/MM/DD/`) older than 365 days on a scheduled cleanup cadence if storage costs require it.

## Threat model

**Primary risk: confused deputy.** The broker's signing key belongs to a single GitHub App installed across many repositories. If an attacker tricks the broker into minting a token for another repository, or with broader permissions than their workflow requires, one compromised repo could reach others.

| Control | Threat blocked |
| --- | --- |
| Repo from `repository_id` only; reject caller repo params | Repo-B job asking for a token scoped to Repo-A. |
| Match on `repository_id` and `repository_owner_id` | Repository rename or account squat redirecting a name-based check to a different repo. |
| Pin `iss`, require `aud == MW_BROKER_AUDIENCE`, verify JWKS, check `exp`/`nbf`/`iat` | Forged JWTs, replayed tokens from other audiences, or expired tokens. |
| Require `job_workflow_ref` on default branch + `environment: mw-agents` (default branch only) | Feature-branch or non-millwright workflows minting factory tokens. |
| Reject `pull_request_target` and fork contexts | Untrusted fork PR code minting a token in the base repository's context. |
| Per-workflow least privilege (+ `read_only` narrowing for agent jobs) | Triage, planner, signal, or reviewer jobs pushing commits; agent runs writing to the repo directly. |
| Private append-only Vercel Blob audit log (`x-allow-overwrite: 0`, zero secrets) | Silent abuse or log tampering; gives incident response the exact repo ID, workflow ref, run ID, and permissions for every mint. |
| Single-repo tokens only (target-repo default-branch policy if cross-repo added later) | Lateral movement across repositories sharing the same app installation. |
| Human approval required in branch protection | Bot-opened and bot-approved PR merging without human review. |

### Residual risks

- **Vercel project access to the private key (accepted 2026-12-10).** `MW_GITHUB_APP_PRIVATE_KEY` is stored as a Vercel sensitive environment variable rather than in a Hardware Security Module (HSM) or Cloud KMS. Anyone with admin access to the Vercel project's environment variables or permission to deploy arbitrary code to the project can extract or use the private key to sign tokens for every repository that installed the app. Casey accepted this risk on 2026-12-10. Mitigations: mark `MW_GITHUB_APP_PRIVATE_KEY` as a Sensitive Environment Variable in Vercel (write-only in the UI and API after save), restrict Vercel project membership to the smallest set of Liatrio operators, require GitHub branch protection on `liatrio-labs/millwright`, and rotate the GitHub App private key immediately if an operator leaves or exposure is suspected.
- **Vercel Blob audit store integrity.** `BLOB_READ_WRITE_TOKEN` has write access to the Blob store, and Vercel project admins can delete objects in the dashboard. A compromised Vercel project admin could both extract the signing key and delete Blob records. Mitigations: restrict Vercel project membership, keep the Blob store private, and export or archive `audit/YYYY/MM/DD/` prefixes to an independent store if compliance requires external immutability.
- **Default-branch writers.** Anyone with push access to a repository's default branch can edit `.github/workflows/mw-*.yml` and mint a broker token scoped to that repository as `millwright[bot]`. Mitigations: require pull requests and human reviews on the default branch, cover `.github/workflows/` and `.millwright/agents/` with `CODEOWNERS`, and never let a bot approval satisfy branch protection alone.
- **Broker availability.** Every factory job in `liatrio` mode exchanges an OIDC token with the broker. Mitigations: the broker runs as stateless Vercel Functions on Fluid compute with `/healthz` checks and in-memory JWKS caching; organizations with strict availability or network requirements can self-host.

## Protocol

### `GET /healthz`

Returns `200 OK` with `{"status":"ok"}`.

### `POST /token`

- Header: `Authorization: Bearer <github_actions_oidc_jwt>`
- Body (optional): `{}` or `{"read_only": true}`
- Query parameters: none permitted (any query parameter returns `400`).
- Success (`200 OK`):

```json
{
  "token": "ghs_...",
  "expires_at": "2026-12-10T17:30:00Z",
  "permissions": {
    "contents": "write",
    "issues": "write",
    "pull_requests": "write"
  }
}
```

- Errors: `400` (malformed request or caller-supplied query/body parameter), `401` (invalid/expired/wrong-audience OIDC JWT), `403` (policy violation: wrong environment, non-default branch, `pull_request_target`, fork context, non-allowlisted workflow, owner mismatch, or app not installed), `405` (wrong HTTP method), `502` (upstream GitHub or signing error).

## Deployment and self-hosted setup

Liatrio operates the default broker at `https://broker.millwright.liatr.io`. Any organization that wants its own private GitHub App or Vercel account follows the same six steps (see `infra/broker/README.md` for step-by-step operator instructions):

1. **Register the GitHub App.** Create a GitHub App (`millwright` for Liatrio, or an org-private app for self-hosting) with no webhook, repository permissions `contents: write`, `pull_requests: write`, `issues: write`, `checks: read`, `actions: read`, and `metadata: read`. Record the numeric App ID and generate one RSA private key PEM.
2. **Create the Vercel project and private Blob store.** Import `liatrio-labs/millwright` in Vercel with Root Directory set to `crates/millwright-broker` (leaving "Include source files outside of the Root Directory in the Build Step" enabled so Cargo resolves the workspace). Create a **private** Vercel Blob store and connect it to the project; Vercel injects `BLOB_READ_WRITE_TOKEN` automatically.
3. **Set environment variables on Production.** Add `MW_GITHUB_APP_ID` (numeric App ID), `MW_GITHUB_APP_PRIVATE_KEY` (marked Sensitive, containing the full PEM), and `MW_BROKER_AUDIENCE` (`https://broker.millwright.liatr.io`, or the self-hosted URL). Verify `BLOB_READ_WRITE_TOKEN` is attached from the connected private Blob store. Delete the local PEM file immediately after saving the variable.
4. **Deploy.** Trigger a Production deployment in Vercel. Vercel reads `crates/millwright-broker/vercel.json`, builds `api/healthz.rs` and `api/token.rs` with the Rust runtime, and rewrites `/healthz` and `/token` to those functions.
5. **Attach the custom domain.** Add `broker.millwright.liatr.io` (or your self-hosted domain) to the Vercel project, configure DNS as Vercel instructs, and verify `GET https://broker.millwright.liatr.io/healthz` returns `200 OK` with `{"status":"ok"}`.
6. **Install the GitHub App.** Install the app on target repositories. Self-hosted factories point `_factory.md` at their deployment and run `mw apply`:

```yaml
identities:
  github:
    mode: liatrio
    app: acme-millwright
    broker-url: https://broker.internal.acme.com
    audience: https://broker.internal.acme.com
```

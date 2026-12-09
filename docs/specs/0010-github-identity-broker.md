# 0010: GitHub Identity Broker

- Status: Accepted (2026-12-09)
- Applies to: v0.1

This spec defines millwright's default GitHub identity: one Liatrio-owned public GitHub App (`millwright`) paired with an OIDC token broker (`millwright-broker`). It records the architecture, the decision record, the broker's security rules, the threat model, and how an organization can self-host the same broker later without a redesign.

## Overview

1. **One public GitHub App (`millwright`)**, owned by Liatrio. Users install it on the repositories they select (`https://github.com/apps/millwright/installations/new`). It has no webhook. Its repository permissions are:
   - `contents`: read and write
   - `pull_requests`: read and write
   - `issues`: read and write
   - `checks`: read
   - `actions`: read
   - `metadata`: read (required by GitHub)
   It never holds `workflows`, `secrets`, or `administration`.
2. **An OIDC token broker (`millwright-broker`)**, modeled on [Octo STS](https://github.com/octo-sts/app) and deployed on Google Cloud Run with the app private key in Google Cloud KMS (`ASYMMETRIC_SIGN`, `RSA_SIGN_PKCS1_2048_SHA256`). The private key never leaves KMS.
3. **Zero secrets in repositories or organizations.** Generated GitHub Actions workflows run in the `mw-agents` environment with `permissions: id-token: write`. A step calls `mw run token`, which sends the job's GitHub Actions OIDC token to the broker and receives a 1-hour installation token scoped to that repository only and to that workflow's permissions only.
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

A per-repository GitHub App is bad developer experience (Casey, 2026-12-09): every team has to run a manifest flow, install a new app, and store and rotate a private key secret.

Millwright still needs a GitHub App rather than relying only on `GITHUB_TOKEN`:

- Enterprise policy often blocks `GITHUB_TOKEN` from creating pull requests.
- A person cannot approve their own pull request, so a bot-opened pull request keeps human review clean.
- Factory writes need a distinct bot identity (`millwright[bot]`) for attribution, audit trails, and workflow chaining.

### Options considered

| Option | Summary | Trade-offs |
| --- | --- | --- |
| Per-factory GitHub App (old default) | Each repo creates its own app via manifest flow and stores `MW_APP_PRIVATE_KEY` as a repo secret. | High setup friction, app sprawl, private key stored in repo secrets and rotated by hand. |
| Shared org app with key in org secrets | One org-owned app; private key stored in org Actions secrets shared with selected repos. | Still requires org-admin setup, secret distribution, and key rotation; leaking the secret exposes every repo on the app. |
| One Liatrio-hosted public app + OIDC broker | One public `millwright` app installed on selected repos; broker exchanges GitHub OIDC tokens for 1-hour least-privilege installation tokens. | One-click install, zero secrets in repos or orgs, key stays in Cloud KMS. Requires trusting and operating the broker. |
| Self-hosted broker + org-owned app | An organization deploys the same broker container and its own GitHub App, pointing `broker-url`, `audience`, and `app` at its deployment. | Full key custody and static egress for IP allowlists; extra ops burden for the org. |

Prior art considered: Renovate, CodeRabbit, and Copilot use a vendor-hosted public GitHub App; `claude-code-action` uses an OIDC token exchange; [Octo STS](https://github.com/octo-sts/app) is an open-source OIDC-to-GitHub-App broker on Cloud Run and GCP Cloud KMS.

Why millwright runs its own broker modeled on Octo STS rather than stock Octo STS: stock Octo STS takes a caller-supplied `scope` (`owner/repo`) and reads per-repo `.sts.yaml` trust policies. Millwright's broker enforces zero caller-supplied repo selection (deriving the repo strictly from `repository_id`), checks the repository's default branch dynamically, enforces millwright's workflow-to-permission table with no per-repo policy boilerplate, and rejects `pull_request_target` and fork contexts directly.

### Decision

1. **Liatrio-hosted app plus broker (`mode: liatrio`) is the default and the only supported broker mode now.**
2. **Self-hosted remains possible with no redesign** because `broker-url`, `audience`, and `app` are configuration values, not separate code paths.
3. **Old per-repo app and private-key-in-secret paths are removed completely.** `mw app create`, `mw app show`, `mw app rotate-key`, the manifest flow, `MW_APP_ID`, and `MW_APP_PRIVATE_KEY` are deleted.

### How the broker knows a workflow is millwright's

1. **Question.** Checking `job_workflow_ref` against a local path (`.github/workflows/mw-*.yml`) on the default branch proves only that the job ran from that path on the default branch. It does not prove millwright generated the file.
2. **Option A: central reusable workflows in `liatrio-labs/millwright` at release tags.** Thin caller workflows in each user repo invoke `liatrio-labs/millwright/.github/workflows/<name>.yml@vX.Y.Z`, and the broker pins `job_workflow_ref` to those release tags.
   - *Pros:* GitHub signs `job_workflow_ref` so the workflow identity is unforgeable; upgrades happen by bumping one tag.
   - *Cons:* runtime dependency on a central repository, less ability to hand-edit generated workflows, and a factory is no longer fully visible in its own repository.
3. **Option B: full generated workflows in each repo with a local path check.** `mw apply` writes the full workflow files into `.github/workflows/mw-*.yml`, and the broker verifies `job_workflow_ref` is one of those paths in the same repo on its default branch inside environment `mw-agents`.
4. **Decision (2026-12-09).** Casey chose **Option B** to keep full workflows visible and editable in each repository.
5. **Accepted residual risk and mitigations.** Anyone who can push to the default branch can edit a millwright workflow and obtain a broker token for that repository. Mitigations: branch protection on the default branch, per-job least privilege, a structured mint audit log, and the rule that a bot approval never satisfies branch protection alone (a human approves the merge).
6. **Revisit trigger.** If broker tokens ever need to be trusted beyond the repository's own default-branch writers, reconsider Option A.

## Broker security rules

Every rule below is a hard requirement enforced by `millwright-broker` and covered by automated reject tests:

1. **No caller-selected repository.** The broker derives the target repository solely from the verified OIDC claim `repository_id`. Requests do not take a repository or scope parameter; any request carrying `repo`, `repository`, `repository_id`, `scope`, or `owner` in the query string or body is rejected (`400`). The installation token is minted with `repository_ids: [repository_id]` only.
2. **Match on IDs, not names.** The broker resolves `GET /repositories/{repository_id}` from GitHub and verifies both `repository.id == repository_id` and `repository.owner.id == repository_owner_id`, and checks that the app installation belongs to that owner ID. Renamed or transferred repositories cannot impersonate another repo.
3. **Verify JWT, `aud`, `iss`, and timestamps.** `iss` is pinned to `https://token.actions.githubusercontent.com`. `aud` must equal the broker URL. Signatures are verified (`RS256`) against GitHub's JWKS (`https://token.actions.githubusercontent.com/.well-known/jwks`). `exp`, `nbf`, and `iat` are checked with bounded clock skew.
4. **Local millwright workflow on the default branch in `mw-agents`.** `job_workflow_ref` must match `<canonical_owner>/<canonical_repo>/.github/workflows/<allowlisted_file>@refs/heads/<default_branch>`, where `<canonical_owner>/<canonical_repo>` and `<default_branch>` come from GitHub's `GET /repositories/{repository_id}`. The OIDC `ref` claim must equal `refs/heads/<default_branch>`, and the `environment` claim must equal `mw-agents`. `mw apply` configures the `mw-agents` GitHub environment with a custom deployment branch policy allowing only the default branch.
5. **Reject `pull_request_target` and forks.** Any token with `event_name == "pull_request_target"` is rejected. Any fork or pull-request ref context (`ref` starting with `refs/pull/`, non-empty `head_ref`, or `head_repository_id != repository_id`) is rejected.
6. **Least privilege per workflow and mint audit log.** Each allowlisted workflow maps to its own minimal permission set (below). A job may optionally request `{"read_only": true}` to narrow its token to read-only within its workflow's scopes, never to widen it. Every mint attempt (granted or rejected) writes a structured JSON audit log entry containing `repository_id`, `repository_owner_id`, `job_workflow_ref`, `run_id`, `environment`, `permissions`, `installation_id`, and `outcome` — never the minted token or OIDC JWT.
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

## Threat model

**Primary risk: confused deputy.** The broker's Cloud KMS signing key belongs to a single GitHub App installed across many repositories. If an attacker could trick the broker into minting a token for another repository, or with broader permissions than their workflow requires, one compromised repo could reach others.

| Control | Threat blocked |
| --- | --- |
| Repo from `repository_id` only; reject caller repo params | Repo-B job asking for a token scoped to Repo-A. |
| Match on `repository_id` and `repository_owner_id` | Repository rename or account squat redirecting a name-based check to a different repo. |
| Pin `iss`, require `aud == broker_url`, verify JWKS, check `exp`/`nbf`/`iat` | Forged JWTs, replayed tokens from other audiences (e.g. cloud providers), or expired tokens. |
| Require `job_workflow_ref` on default branch + `environment: mw-agents` (default branch only) | Feature-branch or non-millwright workflows minting factory tokens. |
| Reject `pull_request_target` and fork contexts | Untrusted fork PR code minting a token in the base repository's context. |
| Per-workflow least privilege (+ `read_only` narrowing for agent jobs) | Triage, planner, signal, or reviewer jobs pushing commits; agent runs writing to the repo directly. |
| Structured mint audit log (never logging tokens) | Silent abuse; gives incident response the exact repo ID, workflow ref, run ID, and permissions for every mint. |
| Single-repo tokens only (target-repo default-branch policy if cross-repo added later) | Lateral movement across repositories sharing the same app installation. |
| Human approval required in branch protection | Bot-opened and bot-approved PR merging without human review. |

### Residual risks

- **Default-branch writers.** Anyone with push access to a repository's default branch can edit `.github/workflows/mw-*.yml` and mint a broker token scoped to that repository as `millwright[bot]`. Mitigation: require pull requests and human reviews on the default branch, cover `.github/workflows/` and `.millwright/agents/` with `CODEOWNERS`, and never let a bot approval satisfy branch protection alone.
- **Broker availability.** Every factory job in `liatrio` mode exchanges an OIDC token with the broker. Mitigation: the broker is stateless on Cloud Run with automatic scaling, `/healthz` probes, and in-memory JWKS caching; organizations with strict availability or network requirements can self-host.
- **Key custody.** The GitHub App private key controls all installations of the app. Mitigation: the key is stored as an `import_only` asymmetric signing key in Google Cloud KMS (`RSA_SIGN_PKCS1_2048_SHA256`), never leaves KMS, is accessible only to the broker service account (`roles/cloudkms.signerVerifier`), and every sign call is logged by Cloud Audit Logs.

## Protocol

### `GET /healthz`

Returns `200 OK` with `{"status":"ok"}`.

### `POST /token`

- Header: `Authorization: Bearer <github_actions_oidc_jwt>`
- Body (optional): `{}` or `{"read_only": true}`
- Query parameters: none permitted (any repo/scope query parameter returns `400`).
- Success (`200 OK`):

```json
{
  "token": "ghs_...",
  "expires_at": "2026-12-09T17:30:00Z",
  "permissions": {
    "contents": "write",
    "issues": "write",
    "pull_requests": "write"
  }
}
```

- Errors: `400` (malformed request or caller-supplied repo parameter), `401` (invalid/expired/wrong-audience OIDC JWT), `403` (policy violation: wrong environment, non-default branch, `pull_request_target`, fork context, non-allowlisted workflow, owner mismatch, or app not installed), `502` (upstream GitHub or KMS error).

## Self-hosted mode (future option)

Organizations that enforce GitHub IP allowlists, need internal key custody, or want a private GitHub App can deploy their own broker with no changes to `mw`:

1. Register a private GitHub App in the organization with the same permissions (`contents`, `pull_requests`, `issues` read/write; `checks`, `actions` read; no webhook) and install it on selected repositories.
2. Deploy the `millwright-broker` container (`infra/broker/Dockerfile`) using the OpenTofu module in `infra/broker/` (GCP Cloud Run + Cloud KMS key + Cloud Logging audit sink).
3. Point each factory's `_factory.md` at the self-hosted deployment by changing three config values:

```yaml
identities:
  github:
    mode: liatrio
    app: acme-millwright
    broker-url: https://mw-broker.internal.acme.com
    audience: https://mw-broker.internal.acme.com
```

Then run `mw apply` to regenerate workflows with the new broker URL and audience.

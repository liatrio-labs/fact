# `fact-broker` deployment (Vercel)

This document gives the steps to deploy `fact-broker` on Vercel Functions with the Rust runtime (`crates/fact-broker/`).

The broker serves `GET /healthz` and `POST /token`. It signs GitHub App JSON Web Tokens (JWTs) with a private key stored in a Vercel sensitive environment variable. It writes each mint attempt to a private Vercel Blob store as an append-only JSON object.

## Prerequisites

- A GitHub organization account with permission to create a GitHub App.
- A Vercel team account with permission to create projects, Blob stores, and custom domains.
- DNS control for `broker.fact.liatr.io` (or your self-hosted domain).

## 1. Register the GitHub App

1. Open GitHub Settings, then Developer settings, then GitHub Apps, then click New GitHub App.
2. Set the GitHub App name to `fact` (or your organization app name for self-hosting).
3. Set Homepage URL to `https://github.com/liatrio-labs/fact`.
4. Uncheck Active under Webhook.
5. Set Repository permissions as follows:
   - `Actions`: Read-only
   - `Checks`: Read-only
   - `Contents`: Read and write
   - `Issues`: Read and write
   - `Metadata`: Read-only
   - `Pull requests`: Read and write
6. Leave all other permissions set to No access.
7. Set Where can this GitHub App be installed? to Any account (or Only on this account for self-hosting).
8. Click Create GitHub App.
9. Record the numeric App ID from the app settings page.
10. Click Generate a private key to download the `.pem` file.

## 2. Create the Vercel project

1. Open the Vercel dashboard and click Add New, then Project.
2. Import the `liatrio-labs/fact` repository.
3. Set Root Directory to `crates/fact-broker`.
4. Keep Include source files outside of the Root Directory in the Build Step enabled.
5. Leave Framework Preset set to Other so Vercel uses `crates/fact-broker/vercel.json` and the `api/*.rs` Rust functions.
6. Do not deploy before you connect the Blob store and set the environment variables.

## 3. Create and connect the private Vercel Blob store

1. Open the Storage tab in the Vercel project.
2. Click Create Database, then select Blob.
3. Name the store `fact-broker-audit`.
4. Select Private access. Do not select Public access.
5. Connect the store to the Production environment of the project.
6. Confirm that Vercel created `BLOB_READ_WRITE_TOKEN` in the project environment variables.

## 4. Set the environment variables

Open Settings, then Environment Variables in the Vercel project. Add these variables to Production:

| Name | Value | Sensitive |
| --- | --- | --- |
| `FACT_GITHUB_APP_ID` | Numeric GitHub App ID from step 1 | No |
| `FACT_GITHUB_APP_PRIVATE_KEY` | Full contents of the downloaded `.pem` file | Yes |
| `FACT_BROKER_AUDIENCE` | `https://broker.fact.liatr.io` (or your self-hosted URL) | No |
| `BLOB_READ_WRITE_TOKEN` | Auto-injected by the connected private Blob store in step 3 | Yes |

1. Mark `FACT_GITHUB_APP_PRIVATE_KEY` as a Sensitive Environment Variable before you save it.
2. Delete the local `.pem` file from your workstation immediately after you save the variable.
3. Restrict Vercel project membership to the minimum set of operators because project admins with environment-variable or deployment access can read or use `FACT_GITHUB_APP_PRIVATE_KEY`.

Optional override variables (omit these for standard deployments):

- `FACT_ALLOWED_ENVIRONMENT` (default: `fact-agents`)
- `FACT_GITHUB_API_URL` (default: `https://api.github.com`)
- `FACT_OIDC_ISSUER` (default: `https://token.actions.githubusercontent.com`)
- `FACT_OIDC_JWKS_URL` (default: `https://token.actions.githubusercontent.com/.well-known/jwks`)
- `FACT_BLOB_API_URL` (default: `https://vercel.com/api/blob`)

## 5. Deploy the broker

1. Trigger a Production deployment in Vercel (or push to `main` after linking the repository).
2. Wait for Vercel to compile `api/healthz.rs` and `api/token.rs` and finish the deployment.

## 6. Add the custom domain

1. Open Settings, then Domains in the Vercel project.
2. Add `broker.fact.liatr.io` (or your self-hosted domain).
3. Create the DNS record that Vercel shows and wait for TLS provisioning to complete.
4. Verify the health endpoint:

```sh
curl -fsS https://broker.fact.liatr.io/healthz
```

The command must return `{"status":"ok"}`.

## 7. Install the GitHub App

1. Open the GitHub App installation page (`https://github.com/apps/fact/installations/new` for Liatrio's hosted app).
2. Select the target organization or account and choose Only select repositories.
3. Pick the repositories that run fact factories and click Install.
4. For a self-hosted broker, set `identities.github.app`, `identities.github.broker-url`, and `identities.github.audience` in `_factory.md`, then run `fact apply`.

## Audit log access and retention

- Each `POST /token` request (granted or rejected) writes one JSON object under `audit/YYYY/MM/DD/<unix_secs>-<16-hex-rand>.json`.
- The broker sends `x-vercel-blob-access: private` and `x-allow-overwrite: 0` on every write.
- Audit objects contain no minted tokens, no OIDC JWTs, and no private keys.
- Retain audit objects for at least 365 days. Prune date prefixes older than 365 days on a manual or scheduled operator cadence because Vercel Blob does not expire objects automatically.

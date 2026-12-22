# 0011: Open Factory Spec (OFS) Interoperability

- Status: Accepted (2026-12-10)
- Applies to: v0.1

Teams evaluating software factories ask whether fact configs will lock them into one tool. On 2026-12-10, Warp published the Open Factory Spec (OFS) v0.1 under the MIT license. Our decision is to keep fact's native Markdown format as the source of truth, ship a one-way exporter (`fact export ofs`), and skip import.

## Overview

1. **Native format stays unchanged.** `.fact/agents/` remains the only format `fact validate`, `fact plan`, `fact apply`, and `fact run` read. No native keys change, and `fact` does not import OFS directories.
2. **One-way export via `fact export ofs`.** The command translates a validated fact factory into an OFS v0.1 directory (`factory.yaml`, `workers/`, `stages/`, and `automations/`).
3. **Fact-only settings move into `x-fact` extensions.** OFS v0.1 rejects unknown keys (`additionalProperties: false`) but permits any key prefixed with `x-` (`patternProperties: { "^x-": {} }`). Identity, OIDC broker config, limits, safe outputs, hooks, and risk acceptances serialize under `x-fact` without violating the OFS schemas.
4. **Pinned schema validation in CI.** The OFS v0.1 JSON Schemas from commit `a2e08ab586c0c962b19a74cec89781c8bd6f88fa` are vendored under `schema/ofs/0.1/`. Continuous Integration (CI) validates exported output for the dogfood factory and every valid fixture against those schemas.

## What OFS is

Warp published OFS v0.1 on 2026-12-10 at [warpdotdev/open-factory-spec](https://github.com/warpdotdev/open-factory-spec) ([announcement](https://www.warp.dev/blog/introducing-the-open-factory-spec-an-open-specification-for-software-factories)). The specification defines a repository-native directory layout for declaring a software factory:

- `factory.yaml` declares `schemaVersion: "0.1"`, factory metadata, `codeForges`, `repositories`, `secrets` (names only), `mcpServers`, `workerDefaults`, `scorerDefaults`, and an optional multi-stage `blueprint` graph.
- `workers/<name>/worker.md` pairs YAML frontmatter with a system prompt body. Every factory must define at least one worker, and exactly one worker must set `workerRole: foreman`.
- `stages/<name>.md` holds stage prompt bodies referenced by `blueprint.stages.<name>.prompt.file`.
- `automations/<name>/automation.md` defines event-driven or cron-scheduled triggers targeting either a worker or a blueprint stage.
- `runners/<name>.yaml`, `webhooks/<name>.yaml`, `scorers/<slug>/scorer.md`, and `benchmarks/` cover execution sandboxes, inbound webhooks, rubric evaluators, and benchmark suites.

OFS models workflow routing through a foreman worker that reads natural-language `when` conditions on `blueprint` edges and pauses at human `gates`. It does not model repository provisioning, bot identities, token brokers, write isolation, or hard spend limits.

## Decision record (2026-12-10)

### Problem

Customers want confidence that factory definitions written today remain portable if an industry standard emerges. At the same time, fact's core value rests on strict safety guarantees: agents run with read-only credentials, a separate step applies only allowlisted `outputs`, every run carries hard limits, and `fact plan`/`fact apply` track resource ownership. Switching our native format to an immature external spec would weaken those guarantees to chase a moving target.

### Options considered

| Option | Summary | Trade-offs |
| --- | --- | --- |
| Adopt OFS natively | Replace `.fact/agents/` with `factory.yaml`, `workers/`, and `automations/`. | Drops strict validation for fact's safety primitives by burying them in untyped `x-fact` blobs; ties `fact` to a one-day-old, Warp-controlled schema. |
| One-way export translator (`fact export ofs`) | Keep `.fact/agents/` as the native format; translate validated factories to OFS v0.1 on demand. | Gives teams immediate OFS portability with zero changes to the native format or safety model; avoids maintaining an import parser for an unstable spec. |
| Ignore OFS | Ship no OFS support and wait for the ecosystem to settle. | Leaves customers with no escape hatch and misses an easy way to test how fact maps onto OFS as it evolves. |

### Decision

Casey approved **Option 2** on 2026-12-10: keep fact's native format, add `fact export ofs`, and do not build an importer.

Four facts drive this choice:

1. **OFS is one day old with single-vendor control.** Warp published the repository on 2026-12-10 with no version tag and no neutral governance body. Building our core parser on an untagged single-vendor draft invites breaking churn.
2. **Warp's own schemas already diverge.** The open specification mandates `schemaVersion: "0.1"`, whereas Warp's hosted factory product uses `v1alpha1`. Until the author aligns its own runtime with the spec, the wire format is not settled.
3. **OFS lacks fact's safety and operations model.** OFS has no native representation for GitHub App identity or OpenID Connect (OIDC) token brokers, `plan`/`apply` with ownership markers, hard timeout/turn/budget limits, read-only agent runs with allowlisted `outputs`, or org policy guardrails.
4. **Export is cheap and reversible.** A pure translator in `fact-config` takes a few hundred lines of code, adds zero crate dependencies, and proves compatibility against vendored JSON Schemas on every pull request.

### Revisit triggers

Reopen this decision if any of the following occur:

1. OFS publishes a tagged release and establishes a multi-vendor governance model.
2. A second independent runtime, built outside Warp, implements OFS end to end.
3. Customers ask for native OFS support or `fact import ofs`.

## Field-by-field mapping

`fact export ofs` reads a validated fact factory (after inheritance and graph inference) and writes a deterministic OFS v0.1 tree.

The exporter checks stage names and worker paths before creating or modifying the output directory. For example, `start` and `stage-start` both need `stages/stage-start.md`. A factory with both `foreman` and `fact-foreman` would overwrite the generated worker. Either conflict names both agents and exits with code 1, even with `--force`. Rename one agent and update its triggers. A later filesystem error can leave a partial directory. The command prints a success summary only after all files are written.

### Native mappings

| Fact field | OFS v0.1 target | Notes |
| --- | --- | --- |
| `_factory.md` `name` | `factory.yaml` `name` | Defaults to `fact-factory` when omitted. |
| `_factory.md` Markdown body | `factory.yaml` `description` | Omitted when empty. |
| `repository.provider` | `factory.yaml` `codeForges` | Emits `["github"]`. |
| `repository.repo` / `repository.repos` / `--repo` | `factory.yaml` `repositories` | Split into `{ owner, name }` pairs, deduplicated. |
| Referenced `{ secret: NAME }` across agents | `factory.yaml` `secrets` and `workers/<id>/worker.md` `secrets` | Names only; secret values never appear. |
| `provider` + `model` + `auth` | `factory.yaml` `workerDefaults.harness` and `workers/<id>/worker.md` `harness` | Maps `claude-managed` and `claude-code-action` to harness `type: claude-code`; preserves `cursor` and other providers. Auth secret maps to `harness.auth = { source: secret, secretName }`. |
| Agent file `<id>.md` | `workers/<id>/worker.md` + `stages/<stage>.md` | Reserved names (`start`, `end`, `foreman`) become `stage-<id>` in stage keys, routes, loop bounds and automation targets. The generated worker uses `foreman` unless an agent has that name, in which case it uses `fact-foreman`. |
| Agent `description` | `workers/<id>/worker.md` `description` and `blueprint.stages.<stage>.description` | Preserved verbatim. |
| Agent Markdown prompt body | `stages/<stage>.md` | Referenced via `blueprint.stages.<stage>.prompt.file`. |
| `trigger: intake` | `blueprint.start.to` + `automations/intake/automation.md` | Targets the intake stage on GitHub `issue_labeled` with `project-tool.intake.label`. |
| `trigger: <from>.<outcome>` | `blueprint.stages.<from>.to` | Single `done` edge emits a string target; multiple or conditional edges emit ordered `{ stage, when }` transitions with an explicit path to `end`. |
| `trigger: { schedule \| command \| event }` | `automations/stage-<stage>/automation.md` | Targets `stage: <stage>` with no per-run overrides, matching OFS rules. |
| `approval.before` / `approval.after` | `blueprint.stages.<stage>.gates.before` / `.after` | Translated into OFS human gates with `prompt` and `outputs`. |
| `mcp-servers` | `workers/<id>/worker.md` `mcpServers` | List keyed by `name` becomes a map. `{ secret: NAME }` and `{ variable: NAME }` in headers or env render as `${NAME}`. |

### Extension-mapped fields (`x-fact`)

OFS allows arbitrary `x-*` keys on every schema object. `fact export ofs` preserves fact-specific settings under `x-fact` so no configuration metadata is silently dropped:

| Fact concept | Location in OFS output | Fields preserved |
| --- | --- | --- |
| GitHub identity & OIDC broker | `factory.yaml` `x-fact.identities.github` | `mode`, `app`, `brokerUrl`, `audience`, `environment` |
| Anthropic workload identity | `factory.yaml` `x-fact.identities.anthropic` | `environment`, `federationRule`, `organization`, `workspace`, `serviceAccount` |
| Factory limits | `factory.yaml` `x-fact.limits` | `maxItemsInFlight`, `maxRunsPerItem`, `maxRunsPerDay`, `budgetPerDayCents` |
| Project tool wiring | `factory.yaml` `x-fact.projectTool` | `intakeLabel`, `labelPrefix`, `stageMarker` |
| Event source wiring | `factory.yaml` `x-fact.events` | `runner`, `reconcileEveryMinutes`, `forwards` |
| Minimum GitHub App permissions | `factory.yaml` `x-fact.appPermissions` | Derived `scope: level` map |
| Security risk acceptances | `factory.yaml` `x-fact.security.accepted` | `rule`, `agent`, `reason`, `expires` |
| Safe-write allowlists (`outputs`) | `workers/<id>/worker.md` and `blueprint.stages.<stage>` `x-fact.outputs` | `kind`, `max`, `labels`, `draft`, `branch`, `staged` |
| Per-agent limits | `workers/<id>/worker.md` `x-fact.limits` | `timeoutMinutes`, `maxTurns`, `budgetCents`, `cooldownSeconds` |
| Agent metadata & tools | `workers/<id>/worker.md` `x-fact` | `provider`, `intent`, `tools`, `context`, `adapter` |
| Stage hooks | `blueprint.stages.<stage>.x-fact.hooks` | `before` and `after` hook lists |
| Exact approval policy | `blueprint.stages.<stage>.gates.<phase>.x-fact` | `waitFor`, `approvers`, `minRole`, `approveLabel`, `rejectLabel` |
| Loop bounds (`max-loops`) | `blueprint.stages.<stage>.x-fact.maxLoops` | Exact integer loop caps per outgoing edge |

### Semantics lost on generic OFS runtimes

Extension keys preserve data, not enforcement. A generic OFS runtime ignores `x-fact` keys and therefore does not enforce these seven fact guarantees (also recorded in `factory.yaml` under `x-fact.lostSemantics`):

1. **Plan/apply lifecycle and ownership.** `fact.lock`, drift detection, and ownership markers have no OFS equivalent.
2. **Safe-write separation.** Fact runs agents with read-only tokens and applies `outputs` in a separate finish job. OFS does not enforce write isolation.
3. **OIDC broker enforcement.** Per-workflow least-privilege tokens from `fact-broker` ([0010](0010-github-identity-broker.md)) are specific to fact.
4. **Hard runtime limits.** Timeouts, turn caps, dollar budgets, cooldowns, and daily factory caps are metadata only in OFS.
5. **Org policy guardrails.** `policy.md`, `MW-S*` security lint rules, and lethal-trifecta checks do not run in OFS.
6. **Deterministic loop bounds.** `max-loops` becomes natural-language prose in `blueprint` edge `when` clauses instead of a hard counter.
7. **Untrusted prompt templating.** `{{ item | untrusted }}` and `{{ handoffs.* | untrusted }}` are copied verbatim into `stages/<name>.md` and are not interpreted by OFS.

## Schema pinning and CI

The OFS v0.1 JSON Schemas are vendored verbatim in `schema/ofs/0.1/` with `schema/ofs/0.1/SOURCE.md` recording:

- Repository: `https://github.com/warpdotdev/open-factory-spec`
- Schema version: `0.1`
- Source commit: `a2e08ab586c0c962b19a74cec89781c8bd6f88fa`
- License: MIT

CI runs `ofs-export` on every pull request. It executes `fact-config`'s `ofs_export` suite (validating the dogfood factory and every valid factory fixture against the vendored JSON Schemas and cross-file invariants from `SPEC.md`), runs `fact-cli`'s `export` tests, and exports `.fact/agents/` with the compiled `fact` binary.

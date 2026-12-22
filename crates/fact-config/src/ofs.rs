//! One-way export from a fact factory directory to the Open Factory Spec (OFS) v0.1
//! (`docs/specs/0011-open-factory-spec.md`).
//!
//! Pure function: takes the validated [`SourceFile`]s and [`Resolved`] factory, and returns
//! the deterministic set of OFS files (`factory.yaml`, `workers/`, `stages/`, `automations/`).
//! Fact-only concepts (identity, broker, limits, safe outputs, hooks, policy) are placed
//! under `x-fact` extension keys as OFS v0.1 allows (`patternProperties: { "^x-": {} }`).

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::factory::FACTORY_FILE;
use crate::frontmatter;
use crate::graph::{Edge, Graph};
use crate::identity::IdentityKind;
use crate::inherit::{EffectiveAgent, Plain, Setting, Value as InheritValue};
use crate::layers::{Resolved, SourceFile};
use crate::node::Node;
use crate::parse;
use crate::plan::{AgentShape, FactoryShape, GateShape, StageMarker};

/// Pinned Open Factory Spec schema version targeted by this exporter.
pub const OFS_SCHEMA_VERSION: &str = "0.1";

/// Exact commit in `warpdotdev/open-factory-spec` whose schemas are vendored in `schema/ofs/0.1/`.
pub const OFS_SOURCE_COMMIT: &str = "a2e08ab586c0c962b19a74cec89781c8bd6f88fa";

/// Upstream repository of the vendored OFS schemas.
pub const OFS_SOURCE_REPO: &str = "https://github.com/warpdotdev/open-factory-spec";

/// Options for [`export`].
#[derive(Debug, Default, Clone)]
pub struct ExportOptions {
    /// Optional `owner/name` repository override (for example from `--repo`).
    pub repo: Option<String>,
}

/// One generated file in an OFS directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportedFile {
    /// Path relative to the OFS root directory, using `/` separators.
    pub path: String,
    /// UTF-8 file contents.
    pub content: String,
}

/// Summary of what the export produced and which fact fields were mapped to extensions
/// or lose runtime enforcement in generic OFS runtimes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportSummary {
    /// Factory name written to `factory.yaml`.
    pub factory_name: String,
    /// OFS `schemaVersion` written to `factory.yaml`.
    pub ofs_schema_version: &'static str,
    /// Upstream commit SHA of the pinned OFS schemas.
    pub ofs_source_commit: &'static str,
    /// Number of worker files written (including the synthetic foreman).
    pub workers: usize,
    /// Number of blueprint stage prompt files written.
    pub stages: usize,
    /// Number of automation files written.
    pub automations: usize,
    /// Relative paths of every generated file, sorted.
    pub files: Vec<String>,
    /// Fact concepts preserved under `x-fact` extension keys.
    pub extension_mapped: Vec<String>,
    /// Fact runtime guarantees that generic OFS runtimes do not enforce.
    pub lost_semantics: Vec<String>,
}

/// The complete result of exporting a fact factory to OFS v0.1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfsExport {
    /// All generated files, sorted by relative path.
    pub files: Vec<ExportedFile>,
    /// Export summary.
    pub summary: ExportSummary,
}

/// Errors returned by [`export`].
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    /// The factory directory has validation errors and did not resolve cleanly.
    #[error("factory has validation errors and cannot be exported")]
    InvalidFactory,
    /// The resolved factory has no agents.
    #[error("factory has no agents to export")]
    EmptyFactory,
    /// Agent names cause a collision between exported prompts or workers.
    #[error(
        "agents `{first}` and `{second}` conflict at `{path}`. Rename one agent and update its triggers"
    )]
    NameCollision {
        first: String,
        second: String,
        path: String,
    },
    /// YAML serialization failed.
    #[error("failed to serialize YAML for `{path}`: {message}")]
    Yaml {
        /// Relative path of the file that failed to serialize.
        path: String,
        /// Serializer error message.
        message: String,
    },
}

/// Exports a validated fact factory into an OFS v0.1 file tree.
pub fn export(
    files: &[SourceFile],
    resolved: &Resolved,
    options: &ExportOptions,
) -> Result<OfsExport, ExportError> {
    if resolved.report.errors() > 0 {
        return Err(ExportError::InvalidFactory);
    }
    let (Some(shape), Some(graph)) = (resolved.shape.as_ref(), resolved.graph.as_ref()) else {
        return Err(ExportError::InvalidFactory);
    };
    if shape.agents.is_empty() {
        return Err(ExportError::EmptyFactory);
    }

    let bodies = extract_bodies(files);
    let factory_repo = extract_factory_repo(files);
    let effective_by_id: BTreeMap<&str, &EffectiveAgent> = resolved
        .agents
        .iter()
        .map(|agent| (agent.id.as_str(), agent))
        .collect();

    let factory_name = shape
        .name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "fact-factory".to_owned());

    let stage_names: BTreeMap<&str, String> = shape
        .agents
        .iter()
        .map(|agent| (agent.id.as_str(), ofs_stage_name(&agent.id)))
        .collect();
    let foreman_name = validate_export_names(&stage_names)?;

    let default_harness = pick_default_harness(&shape.agents);
    let lost_semantics = lost_semantics_list();
    let mut extension_mapped: BTreeSet<String> = BTreeSet::new();

    let repositories =
        collect_repositories(shape, factory_repo.as_deref(), options.repo.as_deref());
    let factory_doc = build_factory_yaml(
        &factory_name,
        bodies.get(FACTORY_FILE).map(String::as_str),
        shape,
        graph,
        resolved,
        &effective_by_id,
        &repositories,
        &default_harness,
        foreman_name,
        &stage_names,
        &lost_semantics,
        &mut extension_mapped,
    );

    let mut out_files: Vec<ExportedFile> = Vec::new();
    out_files.push(ExportedFile {
        path: "factory.yaml".to_owned(),
        content: to_yaml("factory.yaml", &factory_doc)?,
    });
    out_files.push(build_foreman_file(foreman_name, &factory_name)?);

    for agent in &shape.agents {
        let effective = effective_by_id.get(agent.id.as_str()).copied();
        let stage_name = stage_names
            .get(agent.id.as_str())
            .map_or(agent.id.as_str(), String::as_str);

        let worker_path = format!("workers/{}/worker.md", agent.id);
        let worker_fm =
            build_worker_frontmatter(agent, effective, &default_harness, &mut extension_mapped);
        let worker_body = build_worker_body(agent);
        out_files.push(ExportedFile {
            path: worker_path.clone(),
            content: render_markdown(&worker_path, &worker_fm, &worker_body)?,
        });

        let prompt_body = bodies
            .get(file_name(&agent.source))
            .map_or("", String::as_str);
        out_files.push(ExportedFile {
            path: format!("stages/{stage_name}.md"),
            content: normalize_body(prompt_body, &agent.id),
        });
    }

    let automations = build_automations(shape, graph, &stage_names, &mut extension_mapped)?;
    let automation_count = automations.len();
    out_files.extend(automations);

    out_files.sort_by(|a, b| a.path.cmp(&b.path));
    let file_paths: Vec<String> = out_files.iter().map(|file| file.path.clone()).collect();

    Ok(OfsExport {
        files: out_files,
        summary: ExportSummary {
            factory_name,
            ofs_schema_version: OFS_SCHEMA_VERSION,
            ofs_source_commit: OFS_SOURCE_COMMIT,
            workers: shape.agents.len() + 1,
            stages: shape.agents.len(),
            automations: automation_count,
            files: file_paths,
            extension_mapped: extension_mapped.into_iter().collect(),
            lost_semantics,
        },
    })
}

fn build_foreman_file(foreman_name: &str, factory_name: &str) -> Result<ExportedFile, ExportError> {
    let foreman_path = format!("workers/{foreman_name}/worker.md");
    let foreman_fm = json!({
        "description": "Orchestrates the fact stages exported into the blueprint.",
        "workerRole": "foreman",
        "x-fact": {
            "synthetic": true,
            "role": "blueprint-orchestrator"
        }
    });
    let foreman_body = format!(
        "You are the foreman for the `{factory_name}` factory.\n\n\
         Drive the stages declared in `factory.yaml`'s `blueprint` in order and route each stage's \
         outcome to the next stage.\n"
    );
    Ok(ExportedFile {
        path: foreman_path.clone(),
        content: render_markdown(&foreman_path, &foreman_fm, &foreman_body)?,
    })
}

#[derive(Debug, Clone)]
struct DefaultHarness {
    harness_type: String,
    model: String,
}

fn pick_default_harness(agents: &[AgentShape]) -> DefaultHarness {
    let harness_type = agents.first().map_or_else(
        || "claude-code".to_owned(),
        |agent| map_provider_to_harness(&agent.provider),
    );
    let model = agents
        .iter()
        .find(|agent| !agent.model.trim().is_empty())
        .map(|agent| agent.model.trim().to_owned())
        .unwrap_or_default();
    DefaultHarness {
        harness_type,
        model,
    }
}

fn map_provider_to_harness(provider: &str) -> String {
    match provider.trim() {
        "" | "claude-managed" | "claude-code-action" => "claude-code".to_owned(),
        other => other.to_owned(),
    }
}

fn infer_worker_role(id: &str) -> &'static str {
    match id {
        "triage" => "triage",
        "planner" | "plan" | "spec" => "spec",
        "coder" | "builder" | "implement" | "implementer" => "implement",
        "reviewer" | "review" => "review",
        "verifier" | "verify" | "tester" => "verify",
        _ => "custom",
    }
}

fn ofs_stage_name(id: &str) -> String {
    match id {
        "start" | "end" | "foreman" => format!("stage-{id}"),
        other => other.to_owned(),
    }
}

/// Stage keys also determine prompt and automation paths. Worker paths use the original
/// agent ids, so the generated foreman needs a separate reservation.
fn validate_export_names(
    stage_names: &BTreeMap<&str, String>,
) -> Result<&'static str, ExportError> {
    let mut owners = BTreeMap::new();
    for (&id, stage) in stage_names {
        if let Some(first) = owners.insert(stage, id) {
            return Err(ExportError::NameCollision {
                first: first.to_owned(),
                second: id.to_owned(),
                path: format!("stages/{stage}.md"),
            });
        }
    }
    if !stage_names.contains_key("foreman") {
        return Ok("foreman");
    }
    if stage_names.contains_key("fact-foreman") {
        return Err(ExportError::NameCollision {
            first: "foreman".to_owned(),
            second: "fact-foreman".to_owned(),
            path: "workers/fact-foreman/worker.md".to_owned(),
        });
    }
    Ok("fact-foreman")
}

fn collect_repositories(
    shape: &FactoryShape,
    factory_repo: Option<&str>,
    override_repo: Option<&str>,
) -> Vec<(String, String)> {
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut out = Vec::new();
    let mut push_slug = |slug: &str| {
        if let Some((owner, name)) = slug.trim().split_once('/') {
            let owner = owner.trim();
            let name = name.trim();
            if !owner.is_empty() && !name.is_empty() {
                let pair = (owner.to_owned(), name.to_owned());
                if seen.insert(pair.clone()) {
                    out.push(pair);
                }
            }
        }
    };

    if !shape.repos.is_empty() {
        for repo in &shape.repos {
            push_slug(repo);
        }
    } else if let Some(repo) = override_repo {
        push_slug(repo);
    } else if let Some(repo) = factory_repo {
        push_slug(repo);
    }
    out
}

#[expect(
    clippy::too_many_arguments,
    reason = "pure builder assembling the factory.yaml document from resolved parts"
)]
fn build_factory_yaml(
    factory_name: &str,
    factory_body: Option<&str>,
    shape: &FactoryShape,
    graph: &Graph,
    resolved: &Resolved,
    effective_by_id: &BTreeMap<&str, &EffectiveAgent>,
    repositories: &[(String, String)],
    default_harness: &DefaultHarness,
    foreman_name: &str,
    stage_names: &BTreeMap<&str, String>,
    lost_semantics: &[String],
    extension_mapped: &mut BTreeSet<String>,
) -> Value {
    let mut root = Map::new();
    root.insert(
        "schemaVersion".to_owned(),
        Value::String(OFS_SCHEMA_VERSION.to_owned()),
    );
    root.insert("name".to_owned(), Value::String(factory_name.to_owned()));

    if let Some(body) = factory_body.map(str::trim).filter(|text| !text.is_empty()) {
        root.insert("description".to_owned(), Value::String(body.to_owned()));
    }

    root.insert("codeForges".to_owned(), json!(["github"]));

    let repos_json: Vec<Value> = repositories
        .iter()
        .map(|(owner, name)| json!({ "owner": owner, "name": name }))
        .collect();
    root.insert("repositories".to_owned(), Value::Array(repos_json));

    if !shape.secrets.is_empty() {
        let secret_names: BTreeSet<&str> = shape
            .secrets
            .iter()
            .map(|need| need.name.as_str())
            .collect();
        root.insert(
            "secrets".to_owned(),
            Value::Array(
                secret_names
                    .into_iter()
                    .map(|name| Value::String(name.to_owned()))
                    .collect(),
            ),
        );
    }

    root.insert(
        "workerDefaults".to_owned(),
        json!({
            "harness": {
                "type": default_harness.harness_type,
                "model": default_harness.model,
            }
        }),
    );

    let blueprint = build_blueprint(
        shape,
        graph,
        effective_by_id,
        foreman_name,
        stage_names,
        extension_mapped,
    );
    root.insert("blueprint".to_owned(), blueprint);

    let x_fact = build_factory_extension(shape, resolved, lost_semantics, extension_mapped);
    root.insert("x-fact".to_owned(), x_fact);

    Value::Object(root)
}

fn build_factory_extension(
    shape: &FactoryShape,
    resolved: &Resolved,
    lost_semantics: &[String],
    extension_mapped: &mut BTreeSet<String>,
) -> Value {
    let mut ext = Map::new();
    ext.insert(
        "sourceFormat".to_owned(),
        Value::String("fact/v1".to_owned()),
    );
    ext.insert(
        "ofsSchemaVersion".to_owned(),
        Value::String(OFS_SCHEMA_VERSION.to_owned()),
    );
    ext.insert(
        "ofsSourceCommit".to_owned(),
        Value::String(OFS_SOURCE_COMMIT.to_owned()),
    );

    ext.insert(
        "identities".to_owned(),
        build_identities_extension(shape, extension_mapped),
    );

    // Factory-wide limits.
    let mut limits = Map::new();
    if let Some(v) = shape.max_items_in_flight {
        limits.insert("maxItemsInFlight".to_owned(), json!(v));
    }
    if let Some(v) = shape.max_runs_per_item {
        limits.insert("maxRunsPerItem".to_owned(), json!(v));
    }
    if let Some(v) = shape.max_runs_per_day {
        limits.insert("maxRunsPerDay".to_owned(), json!(v));
    }
    if let Some(amount) = shape.budget_per_day {
        limits.insert("budgetPerDayCents".to_owned(), json!(amount.cents()));
    }
    if !limits.is_empty() {
        ext.insert("limits".to_owned(), Value::Object(limits));
        extension_mapped.insert("factory.limits (max-items-in-flight, max-runs-per-item, max-runs-per-day, budget-per-day)".to_owned());
    }

    // Project tool settings.
    let stage_marker = match shape.stage_marker {
        StageMarker::Label => "label",
        StageMarker::ProjectField => "project-field",
    };
    ext.insert(
        "projectTool".to_owned(),
        json!({
            "intakeLabel": shape.intake_label,
            "labelPrefix": shape.label_prefix,
            "stageMarker": stage_marker,
        }),
    );
    extension_mapped.insert("project-tool (intake-label, label-prefix, stage-marker)".to_owned());

    // Events settings.
    let mut events = Map::new();
    events.insert("runner".to_owned(), json!(shape.runner));
    if let Some(minutes) = shape.reconcile_every_minutes {
        events.insert("reconcileEveryMinutes".to_owned(), json!(minutes));
    }
    events.insert("forwards".to_owned(), json!(shape.forwards));
    ext.insert("events".to_owned(), Value::Object(events));
    extension_mapped.insert("events (runner, reconcile-every, forward)".to_owned());

    // Derived minimum app permissions.
    if !shape.app_permissions.is_empty() {
        ext.insert("appPermissions".to_owned(), json!(shape.app_permissions));
        extension_mapped.insert("derived appPermissions".to_owned());
    }

    // Security risk acceptances.
    if !resolved.accepted.is_empty() {
        let accepted: Vec<Value> = resolved
            .accepted
            .iter()
            .map(|item| {
                json!({
                    "rule": item.rule,
                    "agent": item.agent,
                    "reason": item.reason,
                    "expires": item.expires.to_string(),
                })
            })
            .collect();
        ext.insert("security".to_owned(), json!({ "accepted": accepted }));
        extension_mapped.insert("security.accept (risk acceptances)".to_owned());
    }

    ext.insert("lostSemantics".to_owned(), json!(lost_semantics));
    Value::Object(ext)
}

fn build_identities_extension(
    shape: &FactoryShape,
    extension_mapped: &mut BTreeSet<String>,
) -> Value {
    let gh_mode = match shape.identity.kind {
        IdentityKind::Liatrio => "liatrio",
        IdentityKind::ActionsToken => "actions-token",
    };
    let mut identities = Map::new();
    identities.insert(
        "github".to_owned(),
        json!({
            "mode": gh_mode,
            "app": shape.identity.app,
            "brokerUrl": shape.identity.broker_url,
            "audience": shape.identity.audience,
            "environment": shape.identity.environment,
        }),
    );
    extension_mapped
        .insert("identities.github (app, broker-url, audience, environment)".to_owned());

    if shape.uses_managed_agents()
        || shape.anthropic.federation_rule.is_some()
        || shape.anthropic.organization.is_some()
    {
        let mut anth = Map::new();
        anth.insert(
            "environment".to_owned(),
            Value::String(shape.anthropic.environment.clone()),
        );
        if let Some(rule) = &shape.anthropic.federation_rule {
            anth.insert("federationRule".to_owned(), Value::String(rule.clone()));
        }
        if let Some(org) = &shape.anthropic.organization {
            anth.insert("organization".to_owned(), Value::String(org.clone()));
        }
        if let Some(ws) = &shape.anthropic.workspace {
            anth.insert("workspace".to_owned(), Value::String(ws.clone()));
        }
        if let Some(sa) = &shape.anthropic.service_account {
            anth.insert("serviceAccount".to_owned(), Value::String(sa.clone()));
        }
        identities.insert("anthropic".to_owned(), Value::Object(anth));
        extension_mapped.insert("identities.anthropic (workload identity federation)".to_owned());
    }

    Value::Object(identities)
}

fn build_blueprint(
    shape: &FactoryShape,
    graph: &Graph,
    effective_by_id: &BTreeMap<&str, &EffectiveAgent>,
    foreman_name: &str,
    stage_names: &BTreeMap<&str, String>,
    extension_mapped: &mut BTreeSet<String>,
) -> Value {
    let intake_id = graph
        .vertices
        .iter()
        .find(|vertex| vertex.intake)
        .map(|vertex| vertex.id.as_str())
        .or_else(|| shape.agents.first().map(|agent| agent.id.as_str()))
        .unwrap_or("stage");
    let start_stage = stage_names.get(intake_id).map_or(intake_id, String::as_str);

    let mut stages_map = Map::new();
    for agent in &shape.agents {
        let stage_name = stage_names
            .get(agent.id.as_str())
            .map_or(agent.id.as_str(), String::as_str);
        let effective = effective_by_id.get(agent.id.as_str()).copied();

        let mut stage_obj = Map::new();
        stage_obj.insert("worker".to_owned(), Value::String(agent.id.clone()));
        if !agent.description.trim().is_empty() {
            stage_obj.insert(
                "description".to_owned(),
                Value::String(agent.description.trim().to_owned()),
            );
        }
        stage_obj.insert(
            "prompt".to_owned(),
            json!({ "file": format!("stages/{stage_name}.md") }),
        );

        let gates = build_stage_gates(agent, extension_mapped);
        if !gates.is_empty() {
            stage_obj.insert("gates".to_owned(), Value::Object(gates));
        }

        let outgoing: Vec<&Edge> = graph
            .valid_edges()
            .filter(|edge| edge.from == agent.id)
            .collect();
        let to_value = build_stage_to(&outgoing, stage_names);
        stage_obj.insert("to".to_owned(), to_value);

        let mut stage_ext = Map::new();
        let loop_bounds: BTreeMap<String, u64> = outgoing
            .iter()
            .filter_map(|edge| {
                let max = edge.max_loops?;
                let target = stage_names
                    .get(edge.to.as_str())
                    .map_or(edge.to.as_str(), String::as_str);
                Some((format!("{}->{target}", edge.outcome), max))
            })
            .collect();
        if !loop_bounds.is_empty() {
            stage_ext.insert("maxLoops".to_owned(), json!(loop_bounds));
            extension_mapped.insert("trigger.max-loops".to_owned());
        }
        if !agent.writes.is_empty() {
            stage_ext.insert("outputs".to_owned(), serialize_writes(agent));
            extension_mapped.insert("agent.outputs (safe-write allowlists)".to_owned());
        }
        if let Some(hooks) = effective.and_then(|eff| eff.get("hooks")) {
            stage_ext.insert("hooks".to_owned(), setting_to_json(hooks));
            extension_mapped.insert("agent.hooks (before/after)".to_owned());
        }
        if !stage_ext.is_empty() {
            stage_obj.insert("x-fact".to_owned(), Value::Object(stage_ext));
        }

        stages_map.insert(stage_name.to_owned(), Value::Object(stage_obj));
    }

    json!({
        "worker": foreman_name,
        "start": { "to": start_stage },
        "stages": Value::Object(stages_map),
    })
}

fn build_stage_gates(
    agent: &AgentShape,
    extension_mapped: &mut BTreeSet<String>,
) -> Map<String, Value> {
    let mut gates = Map::new();
    if let Some(before) = &agent.gate_before {
        gates.insert("before".to_owned(), gate_to_ofs("before", before));
        extension_mapped
            .insert("agent.approval (wait-for, approvers, min-role, signal)".to_owned());
    }
    if let Some(after) = &agent.gate_after {
        gates.insert("after".to_owned(), gate_to_ofs("after", after));
        extension_mapped
            .insert("agent.approval (wait-for, approvers, min-role, signal)".to_owned());
    }
    gates
}

fn gate_to_ofs(phase: &str, gate: &GateShape) -> Value {
    let approvers_text = if gate.approvers.is_empty() {
        format!("a reviewer with at least `{}` permission", gate.min_role)
    } else {
        gate.approvers.join(", ")
    };
    let (prompt, outputs) = match gate.wait_for.as_str() {
        "pr-merged" => (
            format!("Wait for {approvers_text} to merge the pull request ({phase} gate)."),
            "merged",
        ),
        "pr-approval" => (
            format!("Request pull request review from {approvers_text} ({phase} gate)."),
            "approved | changes-requested | rejected",
        ),
        "signal" => (
            format!(
                "Wait for {approvers_text} to apply label `{}` or `{}` ({phase} gate).",
                gate.approve_label, gate.reject_label
            ),
            "approved | rejected",
        ),
        _ => (
            format!(
                "Wait for {approvers_text} to approve via `/fact approve` or reject via `/fact reject` ({phase} gate)."
            ),
            "approved | rejected",
        ),
    };

    json!({
        "prompt": prompt,
        "outputs": outputs,
        "x-fact": {
            "phase": phase,
            "waitFor": gate.wait_for,
            "approvers": gate.approvers,
            "minRole": gate.min_role,
            "approveLabel": gate.approve_label,
            "rejectLabel": gate.reject_label,
        }
    })
}

fn build_stage_to(outgoing: &[&Edge], stage_names: &BTreeMap<&str, String>) -> Value {
    if outgoing.is_empty() {
        return Value::String("end".to_owned());
    }
    if outgoing.len() == 1 && outgoing[0].outcome == "done" {
        let target = stage_names
            .get(outgoing[0].to.as_str())
            .map_or(outgoing[0].to.as_str(), String::as_str);
        return Value::String(target.to_owned());
    }

    let mut edges: Vec<Value> = Vec::new();
    let mut has_done_edge = false;
    for edge in outgoing {
        if edge.outcome == "done" {
            has_done_edge = true;
        }
        let target = stage_names
            .get(edge.to.as_str())
            .map_or(edge.to.as_str(), String::as_str);
        let when = match edge.max_loops {
            Some(max) => format!(
                "Stage ends with outcome `{}` (up to {max} loops)",
                edge.outcome
            ),
            None => format!("Stage ends with outcome `{}`", edge.outcome),
        };
        edges.push(json!({
            "stage": target,
            "when": when,
        }));
    }
    if !has_done_edge {
        edges.push(json!({
            "stage": "end",
            "when": "Stage finishes with outcome `done`",
        }));
    }
    Value::Array(edges)
}

fn build_worker_frontmatter(
    agent: &AgentShape,
    effective: Option<&EffectiveAgent>,
    default_harness: &DefaultHarness,
    extension_mapped: &mut BTreeSet<String>,
) -> Value {
    let mut fm = Map::new();
    if !agent.description.trim().is_empty() {
        fm.insert(
            "description".to_owned(),
            Value::String(agent.description.trim().to_owned()),
        );
    }
    fm.insert(
        "workerRole".to_owned(),
        Value::String(infer_worker_role(&agent.id).to_owned()),
    );

    // Emit sparse harness override when provider, model, or auth differs from defaults.
    let harness_type = map_provider_to_harness(&agent.provider);
    let mut harness = Map::new();
    if harness_type != default_harness.harness_type {
        harness.insert("type".to_owned(), Value::String(harness_type));
    }
    if !agent.model.trim().is_empty() && agent.model.trim() != default_harness.model {
        harness.insert(
            "model".to_owned(),
            Value::String(agent.model.trim().to_owned()),
        );
    }
    if let Some((_, secret_name)) = agent.credentials.first()
        && !secret_name.trim().is_empty()
    {
        harness.insert(
            "auth".to_owned(),
            json!({
                "source": "secret",
                "secretName": secret_name,
            }),
        );
    }
    if !harness.is_empty() {
        fm.insert("harness".to_owned(), Value::Object(harness));
    }

    if !agent.secrets.is_empty() {
        fm.insert("secrets".to_owned(), json!(agent.secrets));
    }

    if let Some(mcp_setting) = effective.and_then(|eff| eff.get("mcp-servers")) {
        let mcp = map_mcp_servers(mcp_setting);
        if !mcp.is_empty() {
            fm.insert("mcpServers".to_owned(), Value::Object(mcp));
        }
    }

    // Fact-only agent settings under x-fact.
    let mut ext = Map::new();
    if !agent.provider.is_empty() {
        ext.insert("provider".to_owned(), Value::String(agent.provider.clone()));
    }
    if !agent.intent.trim().is_empty() {
        ext.insert(
            "intent".to_owned(),
            Value::String(agent.intent.trim().to_owned()),
        );
        extension_mapped.insert("agent.intent".to_owned());
    }
    if !agent.tools.is_empty() {
        ext.insert("tools".to_owned(), json!(agent.tools));
        extension_mapped.insert("agent.tools".to_owned());
    }
    if let Some(context) = effective.and_then(|eff| eff.get("context")) {
        ext.insert("context".to_owned(), setting_to_json(context));
        extension_mapped.insert("agent.context".to_owned());
    }
    if !agent.writes.is_empty() {
        ext.insert("outputs".to_owned(), serialize_writes(agent));
        extension_mapped.insert("agent.outputs (safe-write allowlists)".to_owned());
    }

    let mut limits = Map::new();
    limits.insert("timeoutMinutes".to_owned(), json!(agent.timeout_minutes));
    if let Some(turns) = agent.max_turns {
        limits.insert("maxTurns".to_owned(), json!(turns));
    }
    if let Some(cents) = agent.budget_cents {
        limits.insert("budgetCents".to_owned(), json!(cents));
    }
    limits.insert("cooldownSeconds".to_owned(), json!(agent.cooldown_seconds));
    ext.insert("limits".to_owned(), Value::Object(limits));
    extension_mapped.insert("agent.limits (timeout, max-turns, budget, cooldown)".to_owned());

    if let Some(adapter) = effective.and_then(|eff| eff.get("adapter")) {
        ext.insert("adapter".to_owned(), setting_to_json(adapter));
        extension_mapped.insert("agent.adapter".to_owned());
    }

    if !ext.is_empty() {
        fm.insert("x-fact".to_owned(), Value::Object(ext));
    }

    Value::Object(fm)
}

fn build_worker_body(agent: &AgentShape) -> String {
    let mut lines = Vec::new();
    if !agent.description.trim().is_empty() {
        lines.push(agent.description.trim().to_owned());
    }
    if !agent.intent.trim().is_empty() {
        lines.push(agent.intent.trim().to_owned());
    }
    if lines.is_empty() {
        format!("Worker for fact stage `{}`.\n", agent.id)
    } else {
        format!("{}\n", lines.join("\n\n"))
    }
}

fn build_automations(
    shape: &FactoryShape,
    graph: &Graph,
    stage_names: &BTreeMap<&str, String>,
    extension_mapped: &mut BTreeSet<String>,
) -> Result<Vec<ExportedFile>, ExportError> {
    let mut out = Vec::new();

    if let Some(intake) = graph.vertices.iter().find(|vertex| vertex.intake) {
        let stage_name = stage_names
            .get(intake.id.as_str())
            .map_or(intake.id.as_str(), String::as_str);
        let path = "automations/intake/automation.md".to_owned();
        let fm = json!({
            "displayName": format!("Intake ({})", shape.intake_label),
            "stage": stage_name,
            "triggers": [
                {
                    "provider": "github",
                    "event": "issue_labeled",
                    "filter": {
                        "label": shape.intake_label,
                    }
                }
            ],
            "x-fact": {
                "trigger": "intake",
                "intakeLabel": shape.intake_label,
            }
        });
        let body = format!(
            "Start the factory at stage `{stage_name}` when a GitHub issue receives the `{}` label.\n",
            shape.intake_label
        );
        out.push(ExportedFile {
            path: path.clone(),
            content: render_markdown(&path, &fm, &body)?,
        });
    }

    for vertex in &graph.vertices {
        if vertex.starts.is_empty() {
            continue;
        }
        let stage_name = stage_names
            .get(vertex.id.as_str())
            .map_or(vertex.id.as_str(), String::as_str);
        let mut triggers = Vec::new();
        for start in &vertex.starts {
            if let Some(cron) = start.strip_prefix("schedule ") {
                triggers.push(json!({
                    "provider": "schedule",
                    "event": "cron_fired",
                    "schedule": {
                        "cron": cron.trim(),
                    }
                }));
            } else if let Some(cmd) = start.strip_prefix("command ") {
                triggers.push(json!({
                    "provider": "github",
                    "event": "issue_comment_created",
                    "filter": {
                        "command": cmd.trim(),
                    }
                }));
                extension_mapped.insert("trigger.command".to_owned());
            } else if let Some(event) = start.strip_prefix("event ") {
                triggers.push(json!({
                    "provider": "github",
                    "event": event.trim(),
                }));
            }
        }
        if triggers.is_empty() {
            continue;
        }
        let slug = format!("stage-{stage_name}");
        let path = format!("automations/{slug}/automation.md");
        let fm = json!({
            "displayName": format!("Triggers for {stage_name}"),
            "stage": stage_name,
            "triggers": triggers,
        });
        let body = format!(
            "Dispatch blueprint stage `{stage_name}` for triggers: {}.\n",
            vertex.starts.join(", ")
        );
        out.push(ExportedFile {
            path: path.clone(),
            content: render_markdown(&path, &fm, &body)?,
        });
    }

    Ok(out)
}

fn serialize_writes(agent: &AgentShape) -> Value {
    let items: Vec<Value> = agent
        .writes
        .iter()
        .map(|write| {
            let mut obj = Map::new();
            obj.insert("kind".to_owned(), Value::String(write.kind.clone()));
            obj.insert("max".to_owned(), Value::String(write.max.clone()));
            if !write.labels.is_empty() {
                obj.insert("labels".to_owned(), json!(write.labels));
            }
            if write.kind == "open-pr" {
                obj.insert("draft".to_owned(), Value::Bool(write.draft));
                if !write.branch.is_empty() {
                    obj.insert("branch".to_owned(), Value::String(write.branch.clone()));
                }
            }
            if write.staged {
                obj.insert("staged".to_owned(), Value::Bool(true));
            }
            Value::Object(obj)
        })
        .collect();
    Value::Array(items)
}

fn map_mcp_servers(setting: &Setting) -> Map<String, Value> {
    let mut servers = Map::new();
    let InheritValue::Plain(Plain::List(items)) = &setting.value else {
        return servers;
    };
    for item in items {
        let Plain::Map(pairs) = item else { continue };
        let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v);
        let Some(Plain::Text(name)) = get("name") else {
            continue;
        };
        if name.trim().is_empty() {
            continue;
        }
        let mut entry = Map::new();
        if let Some(Plain::Text(url)) = get("url") {
            entry.insert("url".to_owned(), Value::String(url.clone()));
            if let Some(Plain::Map(headers)) = get("headers") {
                let mut hdrs = Map::new();
                for (hk, hv) in headers {
                    hdrs.insert(hk.clone(), Value::String(plain_ref_to_env_string(hv)));
                }
                if !hdrs.is_empty() {
                    entry.insert("headers".to_owned(), Value::Object(hdrs));
                }
            }
        } else if let Some(Plain::Text(cmd)) = get("command") {
            entry.insert("command".to_owned(), Value::String(cmd.clone()));
            if let Some(Plain::List(args)) = get("args") {
                let list: Vec<Value> = args
                    .iter()
                    .map(|a| Value::String(plain_ref_to_env_string(a)))
                    .collect();
                entry.insert("args".to_owned(), Value::Array(list));
            }
            if let Some(Plain::Map(env)) = get("env") {
                let mut env_map = Map::new();
                for (ek, ev) in env {
                    env_map.insert(ek.clone(), Value::String(plain_ref_to_env_string(ev)));
                }
                if !env_map.is_empty() {
                    entry.insert("env".to_owned(), Value::Object(env_map));
                }
            }
        }
        if !entry.is_empty() {
            servers.insert(name.clone(), Value::Object(entry));
        }
    }
    servers
}

fn plain_ref_to_env_string(plain: &Plain) -> String {
    match plain {
        Plain::Text(text) | Plain::Number(text) => text.clone(),
        Plain::Bool(flag) => flag.to_string(),
        Plain::Map(pairs) => {
            if let Some((_, Plain::Text(name))) =
                pairs.iter().find(|(k, _)| k == "secret" || k == "variable")
            {
                format!("${{{name}}}")
            } else {
                plain.to_string()
            }
        }
        other => other.to_string(),
    }
}

fn setting_to_json(setting: &Setting) -> Value {
    match &setting.value {
        InheritValue::Map(inner) => {
            let mut map = Map::new();
            for child in inner {
                map.insert(child.key.clone(), setting_to_json(child));
            }
            Value::Object(map)
        }
        InheritValue::Plain(plain) => plain_to_json(plain),
    }
}

fn plain_to_json(plain: &Plain) -> Value {
    match plain {
        Plain::Null => Value::Null,
        Plain::Bool(flag) => Value::Bool(*flag),
        Plain::Number(text) => text
            .parse::<i64>()
            .map(Value::from)
            .or_else(|_| text.parse::<f64>().map(Value::from))
            .unwrap_or_else(|_| Value::String(text.clone())),
        Plain::Text(text) => Value::String(text.clone()),
        Plain::List(items) => Value::Array(items.iter().map(plain_to_json).collect()),
        Plain::Map(pairs) => {
            let mut map = Map::new();
            for (k, v) in pairs {
                map.insert(k.clone(), plain_to_json(v));
            }
            Value::Object(map)
        }
    }
}

fn extract_bodies(files: &[SourceFile]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for file in files {
        if let Ok(split) = frontmatter::split(&file.text) {
            map.insert(file_name(&file.path).to_owned(), split.body.to_owned());
        }
    }
    map
}

fn extract_factory_repo(files: &[SourceFile]) -> Option<String> {
    let file = files
        .iter()
        .find(|file| file_name(&file.path) == FACTORY_FILE)?;
    let split = frontmatter::split(&file.text).ok()?;
    let entries = parse::parse_entries(split.frontmatter).ok()?;
    let repo_section = entries
        .iter()
        .find(|entry| entry.key.value == "repository")?;
    let Node::Map(inner) = &repo_section.value.value else {
        return None;
    };
    inner.iter().find_map(|entry| match &entry.value.value {
        Node::Text(text) if entry.key.value == "repo" => Some(text.clone()),
        _ => None,
    })
}

fn normalize_body(body: &str, id: &str) -> String {
    let trimmed = body.trim_matches('\n');
    if trimmed.is_empty() {
        format!("Run stage `{id}`.\n")
    } else {
        format!("{trimmed}\n")
    }
}

fn render_markdown(path: &str, frontmatter: &Value, body: &str) -> Result<String, ExportError> {
    let yaml = to_yaml(path, frontmatter)?;
    Ok(format!("---\n{yaml}---\n{body}"))
}

fn to_yaml(path: &str, value: &Value) -> Result<String, ExportError> {
    let mut rendered = serde_saphyr::to_string(value).map_err(|error| ExportError::Yaml {
        path: path.to_owned(),
        message: error.to_string(),
    })?;
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    Ok(rendered)
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn lost_semantics_list() -> Vec<String> {
    vec![
        "plan-apply-ownership (fact.lock, drift detection, resource ownership markers)"
            .to_owned(),
        "safe-outputs-separation (read-only agent job + separate finish job enforcing outputs allowlists)"
            .to_owned(),
        "oidc-broker-enforcement (per-workflow least-privilege GitHub App tokens via fact-broker)"
            .to_owned(),
        "hard-limits-enforcement (timeout, max-turns, dollar budget, cooldown, daily factory caps)"
            .to_owned(),
        "org-policy-guardrails (policy.md, MW-S* security lint, lethal trifecta checks)".to_owned(),
        "deterministic-loop-bounds (max-loops enforced in code rather than foreman prose)"
            .to_owned(),
        "template-untrusted-wrapping ({{ item | untrusted }} and {{ handoffs.* | untrusted }} syntax)"
            .to_owned(),
    ]
}

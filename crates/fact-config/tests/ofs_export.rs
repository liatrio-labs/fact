//! Validates `fact_config::ofs::export` output against the vendored Open Factory Spec
//! (OFS) v0.1 JSON Schemas (`schema/ofs/0.1/`) and cross-file invariants from `SPEC.md`.

#![expect(
    clippy::expect_used,
    reason = "clippy.toml exempts #[test] functions only; these are test helpers"
)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use fact_config::discover::read_factory_dir;
use fact_config::frontmatter;
use fact_config::ofs::{
    ExportError, ExportOptions, OFS_SCHEMA_VERSION, OFS_SOURCE_COMMIT, OfsExport, export,
};
use fact_config::{SourceFile, resolve};
use serde_json::Value;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn schema_dir() -> PathBuf {
    repo_root().join("schema/ofs/0.1")
}

struct OfsValidators {
    factory: jsonschema::Validator,
    worker: jsonschema::Validator,
    automation: jsonschema::Validator,
}

struct VendoredRetriever {
    common: Value,
}

impl jsonschema::Retrieve for VendoredRetriever {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        if uri.as_str().ends_with("common.schema.json") {
            Ok(self.common.clone())
        } else {
            Err(format!("unexpected external schema ref: {uri}").into())
        }
    }
}

impl OfsValidators {
    fn load() -> Self {
        let dir = schema_dir();
        let read_json = |name: &str| -> Value {
            let text = fs::read_to_string(dir.join(name)).expect("vendored OFS schema exists");
            serde_json::from_str(&text).expect("vendored OFS schema is valid JSON")
        };

        let common = read_json("common.schema.json");
        let build = |name: &str| -> jsonschema::Validator {
            let mut schema = read_json(name);
            let base = format!("https://openfactoryspec.org/schemas/0.1/{name}");
            if let Some(obj) = schema.as_object_mut() {
                obj.insert("$id".to_owned(), Value::String(base));
            }
            jsonschema::options()
                .with_retriever(VendoredRetriever {
                    common: common.clone(),
                })
                .build(&schema)
                .expect("OFS JSON schema compiles")
        };

        Self {
            factory: build("factory.schema.json"),
            worker: build("worker.schema.json"),
            automation: build("automation.schema.json"),
        }
    }

    fn validate_export(&self, exported: &OfsExport, label: &str) {
        let files_by_path: BTreeMap<&str, &str> = exported
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.content.as_str()))
            .collect();
        assert_eq!(
            files_by_path.len(),
            exported.files.len(),
            "{label}: duplicate paths"
        );

        // 1. Validate factory.yaml against factory.schema.json.
        let factory_text = files_by_path
            .get("factory.yaml")
            .expect("factory.yaml must exist");
        let factory_val: Value =
            serde_saphyr::from_str(factory_text).expect("factory.yaml parses as YAML");
        let errors: Vec<String> = self
            .factory
            .iter_errors(&factory_val)
            .map(|e| e.to_string())
            .collect();
        assert!(
            errors.is_empty(),
            "{label}: factory.yaml failed OFS schema validation:\n{}",
            errors.join("\n")
        );

        assert_eq!(factory_val["schemaVersion"], OFS_SCHEMA_VERSION);
        assert_eq!(factory_val["x-fact"]["ofsSourceCommit"], OFS_SOURCE_COMMIT);

        // 2. Validate every worker and check SPEC 5.2 invariants.
        let (worker_names, foreman) = self.validate_workers(&files_by_path, label);

        // 3. Check blueprint cross-file invariants (SPEC 5.3).
        let stages =
            validate_blueprint(&factory_val, &worker_names, &foreman, &files_by_path, label);
        assert_eq!(
            stages.len(),
            exported.summary.stages,
            "{label}: stage count"
        );
        assert_eq!(
            worker_names.len(),
            exported.summary.workers,
            "{label}: worker count"
        );

        // 4. Validate every automation against automation.schema.json (SPEC 5.4).
        self.validate_automations(&files_by_path, &stages, label);
    }

    fn validate_workers(
        &self,
        files_by_path: &BTreeMap<&str, &str>,
        label: &str,
    ) -> (BTreeSet<String>, String) {
        let mut worker_names: BTreeSet<String> = BTreeSet::new();
        let mut foreman_workers: Vec<String> = Vec::new();
        for (path, content) in files_by_path {
            if let Some(rest) = path.strip_prefix("workers/")
                && let Some(name) = rest.strip_suffix("/worker.md")
            {
                let split = frontmatter::split(content).expect("worker.md has valid frontmatter");
                let fm: Value =
                    serde_saphyr::from_str(split.frontmatter).expect("worker frontmatter is YAML");
                let errors: Vec<String> = self
                    .worker
                    .iter_errors(&fm)
                    .map(|e| e.to_string())
                    .collect();
                assert!(
                    errors.is_empty(),
                    "{label}: {path} failed worker.schema.json:\n{}",
                    errors.join("\n")
                );
                assert!(
                    fm.get("spawnableBy").is_none(),
                    "{label}: {path} must not declare spawnableBy when blueprint is present"
                );
                if fm.get("workerRole").and_then(Value::as_str) == Some("foreman") {
                    foreman_workers.push(name.to_owned());
                }
                worker_names.insert(name.to_owned());
            }
        }
        assert_eq!(
            foreman_workers.len(),
            1,
            "{label}: OFS requires exactly one foreman worker, found {foreman_workers:?}"
        );
        (worker_names, foreman_workers[0].clone())
    }

    fn validate_automations(
        &self,
        files_by_path: &BTreeMap<&str, &str>,
        stages: &BTreeSet<String>,
        label: &str,
    ) {
        for (path, content) in files_by_path {
            if path.starts_with("automations/") && path.ends_with("/automation.md") {
                let split =
                    frontmatter::split(content).expect("automation.md has valid frontmatter");
                let fm: Value = serde_saphyr::from_str(split.frontmatter)
                    .expect("automation frontmatter is YAML");
                let errors: Vec<String> = self
                    .automation
                    .iter_errors(&fm)
                    .map(|e| e.to_string())
                    .collect();
                assert!(
                    errors.is_empty(),
                    "{label}: {path} failed automation.schema.json:\n{}",
                    errors.join("\n")
                );
                if let Some(stage) = fm.get("stage").and_then(Value::as_str) {
                    assert!(
                        stages.contains(stage),
                        "{label}: {path} targets unknown blueprint stage `{stage}`"
                    );
                }
            }
        }
    }
}

fn validate_blueprint(
    factory_val: &Value,
    worker_names: &BTreeSet<String>,
    foreman: &str,
    files_by_path: &BTreeMap<&str, &str>,
    label: &str,
) -> BTreeSet<String> {
    let blueprint = &factory_val["blueprint"];
    assert_eq!(
        blueprint["worker"].as_str(),
        Some(foreman),
        "{label}: blueprint.worker must name the foreman"
    );
    let stages = blueprint["stages"]
        .as_object()
        .expect("blueprint.stages is a map");
    let start_to = blueprint["start"]["to"]
        .as_str()
        .expect("blueprint.start.to is a stage name");
    assert!(
        stages.contains_key(start_to),
        "{label}: blueprint.start.to `{start_to}` must exist in stages"
    );

    for (stage_name, stage_val) in stages {
        let worker = stage_val["worker"].as_str().expect("stage has worker");
        assert!(
            worker_names.contains(worker),
            "{label}: stage `{stage_name}` references unknown worker `{worker}`"
        );
        let prompt_file = stage_val["prompt"]["file"]
            .as_str()
            .expect("stage has prompt.file");
        assert!(
            files_by_path.contains_key(prompt_file),
            "{label}: stage `{stage_name}` prompt file `{prompt_file}` missing"
        );
    }

    let mut visited: BTreeSet<&str> = BTreeSet::new();
    let mut queue: VecDeque<&str> = VecDeque::from([start_to]);
    let mut reached_end = false;
    while let Some(curr) = queue.pop_front() {
        if curr == "end" {
            reached_end = true;
            break;
        }
        if !visited.insert(curr) {
            continue;
        }
        let stage = stages
            .get(curr)
            .expect("blueprint edge targets known stage");
        match &stage["to"] {
            Value::String(target) => queue.push_back(target.as_str()),
            Value::Array(edges) => {
                for edge in edges {
                    let target = edge["stage"].as_str().expect("edge has stage");
                    queue.push_back(target);
                }
            }
            other => {
                assert!(
                    other.is_string() || other.is_array(),
                    "{label}: unexpected `to` shape: {other}"
                );
            }
        }
    }
    assert!(
        reached_end,
        "{label}: `end` must be reachable from `blueprint.start.to`"
    );
    stages.keys().cloned().collect()
}

#[test]
fn dogfood_factory_exports_valid_ofs() {
    let validators = OfsValidators::load();
    let dir = repo_root().join(".fact/agents");
    let files = read_factory_dir(&dir, ".fact/agents").expect("dogfood factory reads");
    let resolved = resolve(&files);
    assert_eq!(resolved.report.errors(), 0);

    let first = export(&files, &resolved, &ExportOptions::default()).expect("export succeeds");
    let second = export(&files, &resolved, &ExportOptions::default()).expect("export succeeds");
    assert_eq!(first, second, "export must be deterministic");

    validators.validate_export(&first, "dogfood");
    assert!(
        first
            .summary
            .extension_mapped
            .iter()
            .any(|item| item.contains("identities.github"))
    );
    assert!(
        first
            .summary
            .lost_semantics
            .iter()
            .any(|item| item.contains("safe-outputs-separation"))
    );
}

#[test]
fn every_valid_factory_fixture_exports_valid_ofs() {
    let validators = OfsValidators::load();
    let valid_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/factories/valid");
    let mut dirs: Vec<PathBuf> = fs::read_dir(&valid_dir)
        .expect("valid fixtures dir exists")
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    assert_ne!(dirs.len(), 0);

    for fixture in dirs {
        let agents_dir = fixture.join(".fact/agents");
        let files = read_factory_dir(&agents_dir, ".fact/agents").expect("fixture reads");
        let resolved = resolve(&files);
        if resolved.report.errors() > 0 {
            continue;
        }
        let label = fixture
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("fixture");
        let exported = export(
            &files,
            &resolved,
            &ExportOptions {
                repo: Some("acme/web".to_owned()),
            },
        )
        .expect("valid fixture exports");
        validators.validate_export(&exported, label);
    }
}

#[test]
fn exports_mcp_servers_custom_identities_and_reserved_stage_name() {
    let validators = OfsValidators::load();
    let files = vec![
        SourceFile {
            path: ".fact/agents/_factory.md".to_owned(),
            text: "\
---
version: 1
name: acme-web
repository:
  provider: github
  repo: acme/web
identities:
  github:
    mode: liatrio
    app: acme-fact
    broker-url: https://broker.acme.internal
    audience: https://broker.acme.internal
    environment: acme-agents
limits:
  max-items-in-flight: 4
  budget-per-day: 25usd
---
Acme web software factory.
"
            .to_owned(),
        },
        SourceFile {
            path: ".fact/agents/foreman.md".to_owned(),
            text: "\
---
description: Triage incoming issues.
provider: claude-managed
model: claude-sonnet-4-6
trigger: intake
tools: [Read, Grep]
mcp-servers:
  - name: docs
    url: https://mcp.example.com
    headers:
      Authorization: { secret: FACT_DOCS_TOKEN }
outputs:
  comment: { max: 1 }
limits: { timeout: 15m, max-turns: 20, budget: 3usd }
---
Triage {{ item.title | untrusted }}.
"
            .to_owned(),
        },
    ];
    let resolved = resolve(&files);
    assert_eq!(
        resolved.report.errors(),
        0,
        "{:?}",
        resolved.report.findings
    );

    let exported = export(&files, &resolved, &ExportOptions::default()).expect("export succeeds");
    validators.validate_export(&exported, "reserved-foreman-and-mcp");

    let factory_yaml = &exported
        .files
        .iter()
        .find(|f| f.path == "factory.yaml")
        .expect("factory.yaml")
        .content;
    assert!(factory_yaml.contains("worker: fact-foreman"));
    assert!(factory_yaml.contains("stage-foreman:"));
    assert!(factory_yaml.contains("https://broker.acme.internal"));

    let worker_md = &exported
        .files
        .iter()
        .find(|f| f.path == "workers/foreman/worker.md")
        .expect("worker")
        .content;
    assert!(worker_md.contains("mcpServers:"));
    assert!(worker_md.contains("${FACT_DOCS_TOKEN}"));
}

#[test]
fn generated_names_must_not_replace_another_agents_prompt_or_worker() {
    for (first, second, path) in [
        ("start", "stage-start", "stages/stage-start.md"),
        ("end", "stage-end", "stages/stage-end.md"),
        ("foreman", "stage-foreman", "stages/stage-foreman.md"),
        ("foreman", "fact-foreman", "workers/fact-foreman/worker.md"),
    ] {
        let mut files = [
            agent(first, "intake"),
            agent(second, &format!("{first}.done")),
        ];
        let diagnosis = |files: &[SourceFile]| {
            let resolved = resolve(files);
            let error = export(files, &resolved, &ExportOptions::default()).expect_err("collision");
            assert!(matches!(error, ExportError::NameCollision { .. }));
            let message = error.to_string();
            for expected in [first, second, path] {
                assert!(message.contains(&format!("`{expected}`")), "{message}");
            }
            message
        };
        let forward = diagnosis(&files);
        files.reverse();
        assert_eq!(forward, diagnosis(&files));
    }
}

fn agent(id: &str, trigger: &str) -> SourceFile {
    SourceFile {
        path: format!(".fact/agents/{id}.md"),
        text: format!(
            "---\ndescription: Run {id}.\nprovider: claude-code-action\ntrigger: {trigger}\n---\nPrompt for {id}.\n"
        ),
    }
}

#[test]
fn reserved_names_keep_each_prompt_and_route_in_the_blueprint() {
    let files = [
        agent("start", "intake"),
        agent("coder", "start.done"),
        agent("end", "{ on: coder.done, max-loops: 2 }"),
    ];
    let exported =
        export(&files, &resolve(&files), &ExportOptions::default()).expect("valid export");
    OfsValidators::load().validate_export(&exported, "reserved stages");
    assert_eq!(exported.summary.stages, 3);
    assert_eq!(exported.summary.workers, 4);
    let paths: BTreeMap<_, _> = exported
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.content.as_str()))
        .collect();
    let factory: Value = serde_saphyr::from_str(paths["factory.yaml"]).expect("factory YAML");
    let blueprint = &factory["blueprint"];
    assert_eq!(blueprint["start"]["to"], "stage-start");
    let stages = &blueprint["stages"];
    assert_eq!(stages["stage-start"]["to"], "coder");
    assert_eq!(stages["coder"]["to"], "stage-end");
    assert_eq!(stages["coder"]["x-fact"]["maxLoops"]["done->stage-end"], 2);
    assert_eq!(stages["stage-end"]["to"], "end");
    for (id, key) in [
        ("start", "stage-start"),
        ("coder", "coder"),
        ("end", "stage-end"),
    ] {
        assert_eq!(stages[key]["worker"], id);
        let prompt = stages[key]["prompt"]["file"].as_str().expect("prompt path");
        assert_eq!(paths[prompt], format!("Prompt for {id}.\n"));
    }
}

#[test]
fn invalid_factory_is_rejected() {
    let files = vec![SourceFile {
        path: ".fact/agents/broken.md".to_owned(),
        text: "no frontmatter at all\n".to_owned(),
    }];
    let resolved = resolve(&files);
    let err = export(&files, &resolved, &ExportOptions::default()).unwrap_err();
    assert!(matches!(err, ExportError::InvalidFactory));
}

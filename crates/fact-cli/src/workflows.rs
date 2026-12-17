//! The generated workflows, from the factory files: what `fact plan` compares with the working
//! tree and what `fact apply` writes.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use fact_adapters::actions::{self, Comparison, FactorySpec, FoundFile, Provider, Stage, Workflow};
use fact_adapters::issue_template::{self, IssueTemplate};
use fact_adapters::managed;
use fact_config::graph::Graph;
use fact_config::identity::IdentityKind;
use fact_config::lock::{self, PolicyLock};
use fact_config::plan::{AgentShape, FactoryShape, MANAGED_PROVIDER};
use fact_config::policy::RepoName;
use fact_diag::{Diagnostic, codes};

use crate::lockfile;
use crate::validate::Discovered;

const CLAUDE_CODE_ACTION: &str = "claude-code-action";

/// The lock that the files imply: where it goes and what it says.
pub(crate) struct LockText {
    /// The path from the repository root, with `/` between its parts.
    pub(crate) shown: String,
    pub(crate) text: String,
}

/// The workflows and the lock that the files imply, and how they compare with the working tree.
pub(crate) struct Local {
    pub(crate) root: PathBuf,
    pub(crate) workflows: Vec<Workflow>,
    /// The factory name that generated files carry in their ownership header.
    pub(crate) name: String,
    /// `fact-forward.yml` for each target repository, when the factory forwards events.
    pub(crate) forward: Option<Workflow>,
    /// `.github/ISSUE_TEMPLATE/fact-task.yml`, when the factory uses `cursor-automations`.
    pub(crate) issue_template: Option<IssueTemplate>,
    pub(crate) lock: Option<LockText>,
    pub(crate) comparison: Comparison,
    dir: PathBuf,
    directory: String,
}

impl Local {
    /// No workflows: for `--skip-local`.
    pub(crate) fn none() -> Self {
        Self {
            root: PathBuf::new(),
            workflows: Vec::new(),
            name: String::new(),
            forward: None,
            issue_template: None,
            lock: None,
            comparison: Comparison::default(),
            dir: PathBuf::new(),
            directory: String::new(),
        }
    }

    /// Computes the wanted `fact.lock` (including optional `[policy]`) and compares it
    /// with the lock on disk.
    ///
    /// # Errors
    ///
    /// Diagnostics when the existing `fact.lock` exists and cannot be read.
    pub(crate) fn attach_lock(
        &mut self,
        found: &Discovered,
        graph: &Graph,
        policy: Option<PolicyLock>,
    ) -> Result<(), Vec<Diagnostic>> {
        let lock = with_lock(
            &mut self.comparison,
            found,
            graph,
            &self.workflows,
            &self.dir,
            &self.directory,
            policy,
        )?;
        self.lock = Some(lock);
        Ok(())
    }
}

/// The repository root: the nearest directory above the factory directory that holds `.git`,
/// because GitHub reads workflows only from the top of a repository. Without one, the default
/// layout `<root>/.fact/agents` gives the root, and any other directory stands for itself.
pub(crate) fn root_of(dir: &Path) -> PathBuf {
    if let Some(root) = dir
        .ancestors()
        .skip(1)
        .find(|directory| directory.join(".git").exists())
    {
        return root.to_path_buf();
    }
    if dir.ends_with(".fact/agents")
        && let Some(root) = dir.parent().and_then(Path::parent)
    {
        return root.to_path_buf();
    }
    dir.to_path_buf()
}

/// The directory from the repository root, with `/` between its parts.
pub(crate) fn within(root: &Path, dir: &Path) -> String {
    dir.strip_prefix(root)
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .ok()
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| ".".to_owned())
}

/// The path of an agent file from the repository root.
fn source_of(directory: &str, agent: &AgentShape) -> String {
    let file = Path::new(&agent.source).file_name().map_or_else(
        || agent.source.clone(),
        |name| name.to_string_lossy().into_owned(),
    );
    if directory == "." {
        file
    } else {
        format!("{directory}/{file}")
    }
}

fn stage_of(shape: &FactoryShape, agent: &AgentShape, digest: String, source: String) -> Stage {
    Stage {
        id: agent.id.clone(),
        source,
        source_digest: digest,
        provider: match agent.provider.as_str() {
            CLAUDE_CODE_ACTION => Provider::ClaudeCodeAction,
            MANAGED_PROVIDER => Provider::ClaudeManaged,
            other => Provider::Other(other.to_owned()),
        },
        timeout_minutes: agent.timeout_minutes,
        secrets: agent.secrets.clone(),
        credentials: agent.credentials.clone(),
        prepare_secrets: agent.prepare_secrets.clone(),
        prepare_variables: agent.prepare_variables.clone(),
        finish_secrets: agent.finish_secrets.clone(),
        finish_variables: agent.finish_variables.clone(),
        label: (shape.stage_marker == fact_config::plan::StageMarker::Label)
            .then(|| format!("{}stage:{}", shape.label_prefix, agent.id)),
        prepare: agent.prepare.iter().map(|p| (*p).to_owned()).collect(),
        finish: agent.finish.iter().map(|p| (*p).to_owned()).collect(),
        agent: agent.agent.iter().map(|p| (*p).to_owned()).collect(),
    }
}

/// The optional federation variables that `identities.anthropic` asks for.
fn anthropic_variables(shape: &FactoryShape) -> Vec<String> {
    let mut names = Vec::new();
    if shape.anthropic.workspace.is_some() {
        names.push(managed::WORKSPACE_VARIABLE.to_owned());
    }
    if shape.anthropic.service_account.is_some() {
        names.push(managed::SERVICE_ACCOUNT_VARIABLE.to_owned());
    }
    names
}

/// Generates the workflows and compares them with the working tree, before attaching `fact.lock`.
///
/// # Errors
///
/// Diagnostics: a value that cannot be written (`MW0606`), a job with broader permissions than
/// its stage (`MW-S012`), or a workflow directory that cannot be read.
pub(crate) fn prepare(
    found: &Discovered,
    shape: &FactoryShape,
    repo: &RepoName,
) -> Result<Local, Vec<Diagnostic>> {
    let fallback_name = repo.name();
    let digests: Vec<(String, String)> = found
        .files
        .iter()
        .map(|file| (file.path.clone(), actions::text_digest(&file.text)))
        .collect();
    let digest_of = |path: &str| {
        digests
            .iter()
            .find(|(candidate, _)| candidate == path)
            .map(|(_, digest)| digest.clone())
            .unwrap_or_default()
    };
    let parts: Vec<(&str, &str)> = digests
        .iter()
        .map(|(path, digest)| (path.as_str(), digest.as_str()))
        .collect();
    let name = shape
        .name
        .clone()
        .unwrap_or_else(|| fallback_name.to_owned());
    let dir = fs::canonicalize(&found.dir).unwrap_or_else(|_| found.dir.clone());
    let root = root_of(&dir);
    let directory = within(&root, &dir);
    let agent_environment = if shape.identity.uses_broker() {
        shape.identity.environment.clone()
    } else {
        shape.anthropic.environment.clone()
    };
    let spec = FactorySpec {
        name: name.clone(),
        fact_version: env!("CARGO_PKG_VERSION").to_owned(),
        runner: shape.runner.clone(),
        reconcile_every_minutes: shape.reconcile_every_minutes,
        digest: actions::factory_digest(&parts),
        directory: directory.clone(),
        job_token: shape.identity.kind == IdentityKind::ActionsToken,
        agent_environment,
        broker_url: shape.identity.broker_url.clone(),
        broker_audience: shape.identity.audience.clone(),
        anthropic_variables: anthropic_variables(shape),
    };
    let stages: Vec<Stage> = shape
        .agents
        .iter()
        .map(|agent| {
            stage_of(
                shape,
                agent,
                digest_of(&agent.source),
                source_of(&directory, agent),
            )
        })
        .collect();
    let on_disk = read_files(&root).map_err(|error| {
        vec![
            Diagnostic::new(&codes::MW0003, "cannot read the generated workflows")
                .note(error.to_string()),
        ]
    })?;

    if shape.uses_cursor_automations() {
        return prepare_cursor_automations(
            root,
            dir,
            directory,
            name,
            &shape.intake_label,
            &on_disk,
        );
    }

    let workflows = actions::generate(&spec, &stages).map_err(|error| {
        vec![
            Diagnostic::new(
                &codes::MW0606,
                "a value cannot be written into a generated workflow",
            )
            .note(error.to_string()),
        ]
    })?;
    let forward = forward_of(shape, &spec, repo)?;
    check_excess_permissions(&workflows, &stages, spec.job_token)?;
    let comparison = actions::compare(&name, &workflows, &on_disk);
    Ok(Local {
        root,
        workflows,
        name,
        forward,
        issue_template: None,
        lock: None,
        comparison,
        dir,
        directory,
    })
}

fn check_excess_permissions(
    workflows: &[Workflow],
    stages: &[Stage],
    job_token: bool,
) -> Result<(), Vec<Diagnostic>> {
    let excess = actions::excess(workflows, stages, job_token);
    if excess.is_empty() {
        return Ok(());
    }
    Err(excess
        .iter()
        .map(|found| {
            Diagnostic::new(
                &codes::FACT_S012,
                "a generated job needs broader permissions than its stage",
            )
            .note(format!(
                "{} job {} has {}: {}, and the stage allows {}",
                found.workflow, found.job, found.scope, found.has, found.allowed
            ))
            .help("this is a bug in fact; report it with the factory files")
        })
        .collect())
}

fn prepare_cursor_automations(
    root: PathBuf,
    dir: PathBuf,
    directory: String,
    name: String,
    intake_label: &str,
    on_disk: &[FoundFile],
) -> Result<Local, Vec<Diagnostic>> {
    // Zero GitHub Actions workflows in cursor-automations mode; still compare against any
    // existing owned `fact-*.yml` files so migrating removes stale workflows cleanly.
    let mut comparison = actions::compare(&name, &[], on_disk);
    let template = issue_template::generate(&name, intake_label);
    let template_on_disk = read_issue_template(&root).map_err(|error| {
        vec![
            Diagnostic::new(
                &codes::MW0003,
                format!(
                    "cannot read {}",
                    issue_template::template_path(issue_template::DEFAULT_NAME)
                ),
            )
            .note(error.to_string()),
        ]
    })?;
    let template_cmp = issue_template::compare(&template, template_on_disk.as_deref());
    comparison.changes.extend(template_cmp.changes);
    comparison.unchanged.extend(template_cmp.unchanged);
    comparison.not_managed.extend(template_cmp.not_managed);
    comparison.observed.extend(template_cmp.observed);

    Ok(Local {
        root,
        workflows: Vec::new(),
        name,
        forward: None,
        issue_template: Some(template),
        lock: None,
        comparison,
        dir,
        directory,
    })
}

fn read_issue_template(root: &Path) -> io::Result<Option<String>> {
    let path = root.join(issue_template::template_path(issue_template::DEFAULT_NAME));
    match fs::read(&path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// `fact-forward.yml` for the targets, when the factory forwards their events.
fn forward_of(
    shape: &FactoryShape,
    spec: &FactorySpec,
    home: &RepoName,
) -> Result<Option<Workflow>, Vec<Diagnostic>> {
    if !shape.forwards {
        return Ok(None);
    }
    actions::generate_forward(spec, &home.to_string())
        .map(Some)
        .map_err(|error| {
            vec![
                Diagnostic::new(
                    &codes::MW0606,
                    "a value cannot be written into a generated workflow",
                )
                .note(error.to_string()),
            ]
        })
}

/// The `fact-*.yml` files under `.github/workflows`.
fn read_files(root: &Path) -> io::Result<Vec<FoundFile>> {
    let directory = root.join(actions::DIRECTORY);
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry?.path();
        let Some(name) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".yml"))
            .filter(|name| name.starts_with("fact-"))
            .map(str::to_owned)
        else {
            continue;
        };
        let text = String::from_utf8_lossy(&fs::read(&path)?).into_owned();
        files.push(FoundFile { name, text });
    }
    files.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(files)
}

/// The path of a workflow from the repository root.
pub(crate) fn workflow_path(name: &str) -> String {
    format!("{}/{name}.yml", actions::DIRECTORY)
}

/// Writes one file under the repository root, or removes it when `text` is `None`. Writing goes
/// through a temporary file, so a stopped apply never leaves half a file.
pub(crate) fn write(root: &Path, relative: &str, text: Option<&str>) -> io::Result<()> {
    let path = root.join(relative);
    match text {
        Some(text) => {
            if let Some(directory) = path.parent() {
                fs::create_dir_all(directory)?;
            }
            let temporary = root.join(format!("{relative}.fact-tmp"));
            fs::write(&temporary, text)?;
            fs::rename(&temporary, &path)
        }
        None => match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        },
    }
}

/// The lock that the files imply, and its change in the comparison: written when it is missing or
/// differs, unchanged when it is already the wanted text.
fn with_lock(
    comparison: &mut Comparison,
    found: &Discovered,
    graph: &Graph,
    workflows: &[Workflow],
    dir: &Path,
    directory: &str,
    policy: Option<PolicyLock>,
) -> Result<LockText, Vec<Diagnostic>> {
    let wanted = lockfile::wanted(&found.files, graph, workflows, policy);
    let text = wanted.render();
    let shown = if directory == "." {
        lock::FILE_NAME.to_owned()
    } else {
        format!("{directory}/{}", lock::FILE_NAME)
    };
    let disk = lockfile::read(dir).map_err(|error| {
        vec![
            Diagnostic::new(&codes::MW0003, format!("cannot read {shown}")).note(error.to_string()),
        ]
    })?;
    let address = lockfile::address(&shown);
    match lockfile::change(&shown, &wanted, &text, &disk) {
        Some(change) => comparison.changes.push(change),
        None => comparison.unchanged.push(address.clone()),
    }
    if let lockfile::OnDisk::Found { text: found, .. }
    | lockfile::OnDisk::Unreadable { text: found, .. } = &disk
    {
        comparison
            .observed
            .insert(address.to_string(), actions::text_digest(found));
    }
    Ok(LockText { shown, text })
}

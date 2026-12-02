//! The generated workflows, from the factory files: what `mw plan` compares with the working
//! tree and what `mw apply` writes.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use millwright_adapters::actions::{
    self, Comparison, FactorySpec, FoundFile, Provider, Stage, Workflow,
};
use millwright_config::plan::{AgentShape, FactoryShape};
use millwright_diag::{Diagnostic, codes};

use crate::validate::Discovered;

const CLAUDE_CODE_ACTION: &str = "claude-code-action";

/// The workflows that the files imply, and how they compare with the working tree.
pub(crate) struct Local {
    pub(crate) root: PathBuf,
    pub(crate) workflows: Vec<Workflow>,
    pub(crate) comparison: Comparison,
}

impl Local {
    /// No workflows: for `--skip-local`.
    pub(crate) fn none() -> Self {
        Self {
            root: PathBuf::new(),
            workflows: Vec::new(),
            comparison: Comparison::default(),
        }
    }
}

fn root_of(found: &Discovered) -> PathBuf {
    found
        .dir
        .parent()
        .and_then(Path::parent)
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn stage_of(shape: &FactoryShape, agent: &AgentShape, digest: String) -> Stage {
    Stage {
        id: agent.id.clone(),
        source: agent.source.clone(),
        source_digest: digest,
        provider: if agent.provider == CLAUDE_CODE_ACTION {
            Provider::ClaudeCodeAction
        } else {
            Provider::Other(agent.provider.clone())
        },
        timeout_minutes: agent.timeout_minutes,
        secrets: agent.secrets.clone(),
        label: (shape.stage_marker == millwright_config::plan::StageMarker::Label)
            .then(|| format!("{}stage:{}", shape.label_prefix, agent.id)),
        prepare: agent.prepare.iter().map(|p| (*p).to_owned()).collect(),
        finish: agent.finish.iter().map(|p| (*p).to_owned()).collect(),
    }
}

/// Generates the workflows and reads the ones in the working tree.
///
/// # Errors
///
/// Diagnostics: a value that cannot be written (`MW0606`), a job with broader permissions than
/// its stage (`MW-S012`), or a workflow directory that cannot be read.
pub(crate) fn read(
    found: &Discovered,
    shape: &FactoryShape,
    fallback_name: &str,
) -> Result<Local, Vec<Diagnostic>> {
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
    let spec = FactorySpec {
        name: name.clone(),
        mw_version: env!("CARGO_PKG_VERSION").to_owned(),
        runner: shape.runner.clone(),
        reconcile_every_minutes: shape.reconcile_every_minutes,
        digest: actions::factory_digest(&parts),
    };
    let stages: Vec<Stage> = shape
        .agents
        .iter()
        .map(|agent| stage_of(shape, agent, digest_of(&agent.source)))
        .collect();
    let workflows = actions::generate(&spec, &stages).map_err(|error| {
        vec![
            Diagnostic::new(
                &codes::MW0606,
                "a value cannot be written into a generated workflow",
            )
            .note(error.to_string()),
        ]
    })?;
    let excess = actions::excess(&workflows, &stages);
    if !excess.is_empty() {
        return Err(excess
            .iter()
            .map(|found| {
                Diagnostic::new(
                    &codes::MW_S012,
                    "a generated job needs broader permissions than its stage",
                )
                .note(format!(
                    "{} job {} has {}: {}, and the stage allows {}",
                    found.workflow, found.job, found.scope, found.has, found.allowed
                ))
                .help("this is a bug in mw; report it with the factory files")
            })
            .collect());
    }
    let root = root_of(found);
    let on_disk = read_files(&root).map_err(|error| {
        vec![
            Diagnostic::new(&codes::MW0003, "cannot read the generated workflows")
                .note(error.to_string()),
        ]
    })?;
    let comparison = actions::compare(&name, &workflows, &on_disk);
    Ok(Local {
        root,
        workflows,
        comparison,
    })
}

/// The `mw-*.yml` files under `.github/workflows`.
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
            .filter(|name| name.starts_with("mw-"))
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

/// Writes one workflow, or removes it when `text` is `None`. Writing goes through a temporary
/// file, so a stopped apply never leaves half a workflow.
pub(crate) fn write(root: &Path, name: &str, text: Option<&str>) -> io::Result<()> {
    let directory = root.join(actions::DIRECTORY);
    let path = directory.join(format!("{name}.yml"));
    match text {
        Some(text) => {
            fs::create_dir_all(&directory)?;
            let temporary = directory.join(format!("{name}.yml.mw-tmp"));
            fs::write(&temporary, text)?;
            fs::rename(&temporary, &path)
        }
        None => match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        },
    }
}

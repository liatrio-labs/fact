//! The workflow at intake is the definition that later jobs must still see.
use std::collections::BTreeMap;

use fact_config::Resolved;
use fact_config::inherit::{Plain, Setting, Value};
use fact_config::plan::FactoryShape;
use fact_config::policy::RepoName;
use fact_run::TaskRecord;
use serde::Serialize;

use crate::validate::Discovered;

// Lists (especially hook order) are significant. Maps, spans and file discovery order are not.
// Keep numeric text distinct from a quoted string without rounding large numbers through f64.
#[derive(Serialize)]
enum Canonical<'a> {
    Null,
    Bool(bool),
    Number(&'a str),
    Text(&'a str),
    List(Vec<Self>),
    Map(BTreeMap<&'a str, Self>),
}

impl<'a> Canonical<'a> {
    fn plain(value: &'a Plain) -> Self {
        match value {
            Plain::Null => Self::Null,
            Plain::Bool(b) => Self::Bool(*b),
            Plain::Number(n) => Self::Number(n),
            Plain::Text(text) => Self::Text(text),
            Plain::List(list) => Self::List(list.iter().map(Self::plain).collect()),
            Plain::Map(map) => Self::Map(
                map.iter()
                    .map(|(k, v)| (k.as_str(), Self::plain(v)))
                    .collect(),
            ),
        }
    }

    fn settings(settings: &'a [Setting]) -> Self {
        Self::Map(
            settings
                .iter()
                .map(|setting| {
                    let value = match &setting.value {
                        Value::Map(map) => Self::settings(map),
                        Value::Plain(value) => Self::plain(value),
                    };
                    (setting.key.as_str(), value)
                })
                .collect(),
        )
    }
}

pub(crate) fn digest(found: &Discovered, resolved: &Resolved) -> Result<String, String> {
    let invalid = || {
        "cannot identify the workflow in the factory directory. Restore its agent files and run fact validate".to_owned()
    };
    let graph = resolved.graph.as_ref().ok_or_else(invalid)?;
    let factory: BTreeMap<_, _> = resolved
        .factory_settings
        .iter()
        .map(|(k, v)| (k, Canonical::plain(v)))
        .collect();
    let mut agents = BTreeMap::new();
    for agent in &resolved.agents {
        let file = found
            .files
            .iter()
            .find(|f| f.path == agent.path)
            .ok_or_else(invalid)?;
        let prompt = fact_config::frontmatter::split(&file.text)
            .map_err(|_| invalid())?
            .body;
        agents.insert(&agent.id, (Canonical::settings(&agent.settings), prompt));
    }
    let text = serde_json::to_string(&("fact:workflow/v1", graph.canonical(), factory, agents))
        .map_err(|_| invalid())?;
    Ok(fact_adapters::actions::text_digest(&text))
}

pub(crate) fn check_identity(digest: &str, record: &TaskRecord) -> Result<(), &'static str> {
    match record.graph_digest.as_deref() {
        Some(saved) if saved == digest => Ok(()),
        None | Some("") => Err("missing workflow identity on the saved task. Start a fresh task"),
        Some(_) => Err(
            "workflow mismatch on the saved task. Restore the original definition or start a fresh task",
        ),
    }
}

pub(crate) fn destination(
    shape: &FactoryShape,
    digest: &str,
    home: &str,
    record: &TaskRecord,
) -> Result<RepoName, &'static str> {
    let repository = match record.target.as_deref() {
        None if shape.repos.is_empty() => Some(home),
        Some(saved) => shape.repos.iter().find(|repo| repo.eq_ignore_ascii_case(saved)).map(String::as_str),
        None => None,
    }.and_then(RepoName::parse)
        .ok_or("invalid destination on the saved task. Restore its repository in the factory or start a fresh task")?;
    check_identity(digest, record)?;
    Ok(repository)
}

#[cfg(test)]
pub(crate) fn for_tests(root: &std::path::Path) -> String {
    let default = root.join(".fact/agents");
    let dir = if default.is_dir() {
        default
    } else {
        root.to_owned()
    };
    let label = ".fact/agents".to_owned();
    let files = fact_config::discover::read_factory_dir(&dir, &label).expect("fixture files");
    let resolved = fact_config::resolve(&files);
    digest(&Discovered { label, dir, files }, &resolved).expect("fixture workflow")
}

pub(crate) fn awaits_target(shape: &FactoryShape, record: &TaskRecord) -> bool {
    !shape.repos.is_empty()
        && record.target.is_none()
        && record.status == fact_run::Status::Waiting
        && record.phase.is_none()
        && record.pause.is_none()
}

pub(crate) fn pause(record: &TaskRecord, reason: &str, now: u64) -> TaskRecord {
    let mut next = record.clone();
    next.status = fact_run::Status::Paused;
    next.pause = Some(fact_run::record::Pause {
        reason: reason.to_owned(),
        resume_role: "write".to_owned(),
    });
    next.log(
        &fact_run::time::format_utc(now),
        "pause (workflow mismatch)",
        "",
    );
    next
}

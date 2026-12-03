//! The target repositories of a factory repository
//! (`docs/specs/0002-agent-files.md`, "Factory repository layout").
//!
//! `repository.repos` lists the repositories that the factory drives. The repository that holds
//! the agent files is the home; with no `repos`, the factory works on the home alone.

use std::ops::Range;

use millwright_diag::{Diagnostic, codes};
use serde_saphyr::Spanned;

use crate::node::{Entry, Node};
use crate::parse::position;
use crate::plan::{DEFAULT_INTAKE_LABEL, DEFAULT_LABEL_PREFIX, text_in};
use crate::policy::RepoName;
use crate::shape;
use crate::source::Source;

/// The most target repositories that version 1 accepts.
pub const MAX_REPOS: usize = 20;

/// The targets that `repository.repos` lists, as written, without duplicates and without
/// entries that are not `owner/name`. Empty for a factory that works on its home alone.
#[must_use]
pub fn read(entries: &[Entry]) -> Vec<String> {
    let Some(items) = repos_of(entries) else {
        return Vec::new();
    };
    let mut seen: Vec<RepoName> = Vec::new();
    let mut targets = Vec::new();
    for item in items {
        let Node::Text(text) = &item.value else {
            continue;
        };
        let Some(name) = RepoName::parse(text) else {
            continue;
        };
        if !seen.contains(&name) {
            seen.push(name);
            targets.push(text.clone());
        }
    }
    targets
}

fn repository(entries: &[Entry]) -> &[Entry] {
    match entries.iter().find(|entry| entry.key.value == "repository") {
        Some(Entry {
            value:
                Spanned {
                    value: Node::Map(inner),
                    ..
                },
            ..
        }) => inner,
        _ => &[],
    }
}

fn repos_of(entries: &[Entry]) -> Option<&[Spanned<Node>]> {
    repository(entries)
        .iter()
        .find(|entry| entry.key.value == "repos")
        .and_then(|entry| match &entry.value.value {
            Node::List(items) => Some(items.as_slice()),
            _ => None,
        })
}

/// Checks `repository.repo` and `repository.repos` in `_factory.md`.
pub(crate) fn check(source: &Source, entries: &[Entry], findings: &mut Vec<Diagnostic>) {
    let inner = repository(entries);
    let repo = inner.iter().find(|entry| entry.key.value == "repo");
    let Some(repos) = inner.iter().find(|entry| entry.key.value == "repos") else {
        return;
    };
    if let Some(repo) = repo {
        findings.push(
            source
                .finding(
                    &codes::MW0424,
                    "`repository.repos` and `repository.repo` are both set",
                    shape::key_range(source, repos),
                )
                .note(format!(
                    "`repo` is at line {}",
                    repo.key.referenced.line()
                ))
                .help(
                    "use `repo` for a factory that works on the repository that holds it, or `repos` for a factory repository; not both",
                ),
        );
    }
    let Node::List(items) = &repos.value.value else {
        findings.push(shape::wrong_type(
            source,
            "repository.repos",
            shape::value_range(source, repos),
            "a list of `owner/name` repositories",
            repos.value.value.kind(),
        ));
        return;
    };
    if items.is_empty() {
        findings.push(
            source
                .finding(
                    &codes::MW0424,
                    "`repository.repos` is empty",
                    shape::value_range(source, repos),
                )
                .help("list at least one `owner/name` repository, or remove `repos`"),
        );
    }
    if items.len() > MAX_REPOS {
        findings.push(
            source
                .finding(
                    &codes::MW0424,
                    format!(
                        "`repository.repos` lists {} repositories; version 1 accepts at most {MAX_REPOS}",
                        items.len()
                    ),
                    shape::value_range(source, repos),
                )
                .help("split the factory in two, each with its own home repository"),
        );
    }
    check_items(source, items, findings);
    if items.len() > 1 {
        check_labels(source, entries, items, findings);
    }
}

/// GitHub accepts labels of up to 50 characters.
const LABEL_LIMIT: usize = 50;

/// With more than one target, each gets the label `<prefix>repo:<name>`. It must be a label
/// that the project tool accepts and it must not be the label that starts the pipeline.
fn check_labels(
    source: &Source,
    entries: &[Entry],
    items: &[Spanned<Node>],
    findings: &mut Vec<Diagnostic>,
) {
    let prefix = text_in(entries, &["project-tool", "labels", "prefix"])
        .unwrap_or_else(|| DEFAULT_LABEL_PREFIX.to_owned());
    let intake = text_in(entries, &["project-tool", "intake", "label"])
        .unwrap_or_else(|| DEFAULT_INTAKE_LABEL.to_owned());
    for item in items {
        let Node::Text(text) = &item.value else {
            continue;
        };
        let Some(name) = RepoName::parse(text) else {
            continue;
        };
        let label = format!("{prefix}repo:{}", name.name());
        let range = item_range(source, item);
        if label.chars().count() > LABEL_LIMIT {
            findings.push(
                source
                    .finding(
                        &codes::MW0424,
                        format!(
                            "the label `{label}` for `{text}` is {} characters; GitHub accepts at most {LABEL_LIMIT}",
                            label.chars().count()
                        ),
                        range,
                    )
                    .help(
                        "rename the repository, or shorten `project-tool.labels.prefix`",
                    ),
            );
        } else if label.eq_ignore_ascii_case(&intake) {
            findings.push(
                source
                    .finding(
                        &codes::MW0424,
                        format!(
                            "the intake label `{intake}` is also the label that marks `{text}` as a task's target"
                        ),
                        range,
                    )
                    .help(
                        "choose another `project-tool.intake.label`; one label cannot both start a task and choose its repository",
                    ),
            );
        }
    }
}

fn check_items(source: &Source, items: &[Spanned<Node>], findings: &mut Vec<Diagnostic>) {
    let mut seen: Vec<RepoName> = Vec::new();
    for item in items {
        let range = item_range(source, item);
        let Node::Text(text) = &item.value else {
            findings.push(shape::wrong_type(
                source,
                "a repository in `repository.repos`",
                range,
                "text such as `acme/web`",
                item.value.kind(),
            ));
            continue;
        };
        let Some(name) = RepoName::parse(text) else {
            findings.push(
                source
                    .finding(
                        &codes::MW0424,
                        format!("`{text}` is not a repository name"),
                        range,
                    )
                    .help(
                        "write each target as `owner/name`, with letters, digits, `_`, `.`, and `-`",
                    ),
            );
            continue;
        };
        if let Some(other) = seen
            .iter()
            .find(|other| other.name().eq_ignore_ascii_case(name.name()) && **other != name)
        {
            findings.push(
                source
                    .finding(
                        &codes::MW0424,
                        format!(
                            "`{text}` and `{other}` have the same repository name, so they would share one label"
                        ),
                        range,
                    )
                    .help(
                        "mw marks a task's target with `mw:repo:<name>`; list repositories whose names differ, or run two factories",
                    ),
            );
        } else if seen.contains(&name) {
            findings.push(
                source
                    .finding(
                        &codes::MW0424,
                        format!("`{text}` is listed twice in `repository.repos`"),
                        range,
                    )
                    .help("remove the second entry"),
            );
        } else {
            seen.push(name);
        }
    }
}

fn item_range(source: &Source, item: &Spanned<Node>) -> Range<usize> {
    source.value_range(position(&item.referenced))
}

#[cfg(test)]
mod tests {
    use crate::layers::{SourceFile, resolve};

    use super::*;

    fn resolved(repository: &str) -> crate::layers::Resolved {
        let factory =
            format!("---\nversion: 1\nname: acme\nrepository:\n{repository}\n---\nShared.\n");
        let agent = "---\ndescription: Do one job.\nprovider: claude-code-action\ntrigger: intake\n---\nGo.\n";
        resolve(&[
            SourceFile {
                path: ".millwright/agents/_factory.md".to_owned(),
                text: factory,
            },
            SourceFile {
                path: ".millwright/agents/worker.md".to_owned(),
                text: agent.to_owned(),
            },
        ])
    }

    fn summaries(repository: &str) -> Vec<String> {
        resolved(repository)
            .report
            .findings
            .iter()
            .map(|finding| finding.summary().to_owned())
            .collect()
    }

    #[test]
    fn a_list_of_repositories_is_a_valid_factory_repository() {
        let resolved = resolved("  repos: [acme/web, acme/api]");
        assert!(
            resolved.report.findings.is_empty(),
            "{:?}",
            resolved.report.findings
        );
        let shape = resolved.shape.expect("a shape");
        assert_eq!(shape.repos, ["acme/web", "acme/api"]);
    }

    #[test]
    fn a_factory_without_repos_has_no_targets() {
        let resolved = resolved("  provider: github");
        assert_eq!(resolved.shape.expect("a shape").repos, [] as [String; 0]);
    }

    #[test]
    fn each_mistake_in_repos_is_reported_once() {
        assert_eq!(
            summaries("  repo: acme/web\n  repos: [acme/api]"),
            ["`repository.repos` and `repository.repo` are both set"]
        );
        assert_eq!(summaries("  repos: []"), ["`repository.repos` is empty"]);
        assert_eq!(
            summaries("  repos: [acme/web, ACME/Web]"),
            ["`ACME/Web` is listed twice in `repository.repos`"]
        );
        assert_eq!(
            summaries("  repos: [web]"),
            ["`web` is not a repository name"]
        );
        assert_eq!(
            summaries("  repos: acme/web"),
            ["`repository.repos` must be a list of `owner/name` repositories"]
        );
    }

    #[test]
    fn more_than_twenty_targets_are_too_many() {
        let many: Vec<String> = (0..=MAX_REPOS).map(|n| format!("acme/r{n}")).collect();
        let found = summaries(&format!("  repos: [{}]", many.join(", ")));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("accepts at most 20"), "{found:?}");
    }
}

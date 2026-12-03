//! `millwright.lock` for the commands: what the lock should say for the files in the working
//! tree, how it compares with the one on disk, and whether the pinned actions still name the
//! commits they were pinned to.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use millwright_adapters::actions::{self, Pin, Workflow};
use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::block_on;
use millwright_adapters::plan::{Action, Address, Change, FieldChange, Reason};
use millwright_config::SourceFile;
use millwright_config::graph::Graph;
use millwright_config::lock::{self, ActionPin, Lock, LockError, PolicyLock, Setting};
use millwright_diag::{Diagnostic, codes};

/// The adapter id in the address of the lock.
pub(crate) const ADAPTER: &str = "millwright";
/// The kind in the address of the lock.
pub(crate) const KIND: &str = "lock";

/// The version of the REST API that the GitHub adapters ask for.
const ISSUES_API: &str = "rest-2022-11-28";

/// The lock that the files and the generated workflows call for.
#[must_use]
pub(crate) fn wanted(
    files: &[SourceFile],
    graph: &Graph,
    workflows: &[Workflow],
    policy: Option<PolicyLock>,
) -> Lock {
    let mut lock = Lock {
        mw_version: env!("CARGO_PKG_VERSION").to_owned(),
        files: digests(files),
        graph: actions::text_digest(&graph.canonical()),
        policy,
        ..Lock::default()
    };
    lock.adapters.insert(
        "github-issues".to_owned(),
        [("api".to_owned(), Setting::Text(ISSUES_API.to_owned()))].into(),
    );
    if !workflows.is_empty() {
        lock.adapters.insert(
            actions::ADAPTER.to_owned(),
            [("generator".to_owned(), Setting::Int(actions::GENERATOR))].into(),
        );
    }
    for pin in actions::used_pins(workflows) {
        lock.actions.insert(
            pin.action.to_owned(),
            ActionPin {
                reference: pin.tag.to_owned(),
                sha: pin.sha.to_owned(),
            },
        );
    }
    lock
}

/// The digest of each file, by its name in the factory directory.
#[must_use]
pub(crate) fn digests(files: &[SourceFile]) -> std::collections::BTreeMap<String, String> {
    files
        .iter()
        .map(|file| {
            let name = Path::new(&file.path).file_name().map_or_else(
                || file.path.clone(),
                |name| name.to_string_lossy().into_owned(),
            );
            (name, actions::text_digest(&file.text))
        })
        .collect()
}

/// The lock on disk.
#[derive(Debug)]
pub(crate) enum OnDisk {
    Missing,
    Found { lock: Lock, text: String },
    Unreadable { error: LockError, text: String },
}

/// Where the lock goes for a factory directory.
pub(crate) fn path_in(dir: &Path) -> PathBuf {
    dir.join(lock::FILE_NAME)
}

/// Reads the lock of a factory directory.
///
/// # Errors
///
/// The I/O error when the file exists and cannot be read.
pub(crate) fn read(dir: &Path) -> io::Result<OnDisk> {
    let bytes = match fs::read(path_in(dir)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(OnDisk::Missing),
        Err(error) => return Err(error),
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(match Lock::parse(&text) {
        Ok(lock) => OnDisk::Found { lock, text },
        Err(error) => OnDisk::Unreadable { error, text },
    })
}

/// The address of the lock, named by its path from the repository root.
#[must_use]
pub(crate) fn address(shown: &str) -> Address {
    Address::new(ADAPTER, KIND, shown)
}

/// The lock that the plan wants written, and the change that gets it there. `None` when the lock
/// on disk is already the wanted text.
#[must_use]
pub(crate) fn change(shown: &str, wanted: &Lock, text: &str, disk: &OnDisk) -> Option<Change> {
    let digest = actions::text_digest(text);
    let (action, fields, help) = match disk {
        OnDisk::Found { text: found, .. } if found == text => return None,
        OnDisk::Missing => (Action::Create, vec![field(None, &digest)], Vec::new()),
        OnDisk::Found { lock, text: found } => (
            Action::Update,
            vec![field(Some(&actions::text_digest(found)), &digest)],
            wanted.differences(lock).reasons(),
        ),
        OnDisk::Unreadable { error, text: found } => (
            Action::Update,
            vec![field(Some(&actions::text_digest(found)), &digest)],
            vec![format!("the lock cannot be read: {error}")],
        ),
    };
    Some(Change {
        address: address(shown),
        action,
        reason: Reason::Config,
        fields,
        why: Vec::new(),
        help,
    })
}

fn field(before: Option<&str>, after: &str) -> FieldChange {
    FieldChange {
        path: "file".to_owned(),
        before: before.map(str::to_owned),
        after: Some(after.to_owned()),
    }
}

/// The findings of `mw validate --locked`: the lock is missing, cannot be read, or differs from
/// the files or the graph. The version of `mw` and the actions are not compared here: they say
/// nothing about the files, and a newer `mw` is the business of `mw plan`.
#[must_use]
pub(crate) fn locked_findings(
    dir: &Path,
    shown: &str,
    files: &[SourceFile],
    graph: &Graph,
) -> Vec<Diagnostic> {
    let disk = match read(dir) {
        Ok(disk) => disk,
        Err(error) => {
            return vec![
                Diagnostic::new(&codes::MW0003, format!("cannot read {shown}"))
                    .note(error.to_string()),
            ];
        }
    };
    let found = match disk {
        OnDisk::Missing => {
            return vec![
                Diagnostic::new(&codes::MW0614, format!("{shown} does not exist"))
                    .help("run `mw apply` and commit the file"),
            ];
        }
        OnDisk::Unreadable { error, .. } => {
            return vec![
                Diagnostic::new(&codes::MW0616, format!("{shown} cannot be read"))
                    .note(error.to_string())
                    .help("run `mw apply` to write it again"),
            ];
        }
        OnDisk::Found { lock, .. } => lock,
    };
    let wanted = Lock {
        files: digests(files),
        graph: actions::text_digest(&graph.canonical()),
        ..found.clone()
    };
    let differences = wanted.differences(&found);
    if differences.is_empty() {
        return Vec::new();
    }
    let mut diagnostic =
        Diagnostic::new(&codes::MW0615, format!("{shown} does not match the files"));
    for reason in differences.reasons() {
        diagnostic = diagnostic.note(reason);
    }
    vec![diagnostic.help("run `mw apply` and commit the lock with the change")]
}

/// A warning for each pinned action whose tag now names another commit. A tag that GitHub cannot
/// resolve says nothing: this is a check, and it must not stop a plan that has no other problem.
#[must_use]
pub(crate) fn moved_tags(client: &GitHubClient, pins: &[Pin]) -> Vec<Diagnostic> {
    let mut found = Vec::new();
    for pin in pins {
        let Ok(Ok(sha)) = block_on(actions::resolve(client, pin.action, pin.tag)) else {
            continue;
        };
        if sha != pin.sha {
            found.push(
                Diagnostic::new(
                    &codes::MW0617,
                    format!("{}@{} now names another commit", pin.action, pin.tag),
                )
                .note(format!("pinned {}, the tag names {sha}", pin.sha))
                .help("the jobs keep the pinned commit; read what changed before moving the pin"),
            );
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use millwright_config::lock::FileDifference;
    use proptest::prelude::*;

    use super::*;

    fn files(texts: &[String]) -> Vec<SourceFile> {
        texts
            .iter()
            .enumerate()
            .map(|(index, text)| SourceFile {
                path: format!(".millwright/agents/agent{index}.md"),
                text: text.clone(),
            })
            .collect()
    }

    fn empty_graph() -> Graph {
        Graph {
            vertices: Vec::new(),
            edges: Vec::new(),
        }
    }

    proptest! {
        #[test]
        fn any_change_to_a_file_changes_its_digest_and_only_its_digest(
            texts in proptest::collection::vec(".{0,60}", 1..6),
            which in 0usize..6,
            edit in ".{1,10}",
        ) {
            let which = which % texts.len();
            let mut changed = texts.clone();
            changed[which].push_str(&edit);
            let before = wanted(&files(&texts), &empty_graph(), &[], None);
            let after = wanted(&files(&changed), &empty_graph(), &[], None);
            let differences = after.differences(&before);
            prop_assert_eq!(
                differences.files,
                vec![FileDifference::Changed(format!("agent{which}.md"))]
            );
        }

        #[test]
        fn the_same_files_never_differ(texts in proptest::collection::vec(".{0,60}", 0..6)) {
            let one = wanted(&files(&texts), &empty_graph(), &[], None);
            let two = wanted(&files(&texts), &empty_graph(), &[], None);
            prop_assert!(two.differences(&one).is_empty());
        }
    }
}

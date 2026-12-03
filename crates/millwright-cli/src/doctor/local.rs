//! The checks of `mw doctor` that read the working tree: whether `millwright.lock` and the
//! generated workflows are the ones that the factory files ask for.
//!
//! A factory that was never applied has neither, and that is not a fault, so each check says
//! `skip` and names the command that writes them.

use millwright_adapters::doctor::Check;
use millwright_adapters::plan::Action;
use millwright_config::policy::RepoName;
use millwright_config::{Resolved, lock};

use crate::validate::Discovered;
use crate::{lockfile, workflows};

/// The lock check and the generated-workflows check, in that order.
pub(super) fn checks(
    found: &Discovered,
    resolved: &Resolved,
    repo: Option<&RepoName>,
) -> Vec<Check> {
    let (Some(shape), Some(graph)) = (resolved.shape.as_ref(), resolved.graph.as_ref()) else {
        return Vec::new();
    };
    let Some(repo) = repo else {
        return vec![
            Check::skip(
                "lock",
                "millwright.lock not compared: the repository is not known",
            )
            .fix("pass --repo owner/name, or run mw in a checkout that has an `origin` remote"),
            Check::skip(
                "workflows",
                "generated workflows not compared: the repository is not known",
            ),
        ];
    };
    let local = match workflows::prepare(found, shape, repo) {
        Ok(local) => local,
        Err(diagnostics) => {
            let why = diagnostics
                .first()
                .map_or("unknown", |diagnostic| diagnostic.summary());
            return vec![
                Check::fail(
                    "workflows",
                    format!("the workflows cannot be generated: {why}"),
                )
                .fix("run `mw validate` and `mw plan` for the details"),
            ];
        }
    };
    vec![lock_check(found, graph, &local), workflows_check(&local)]
}

fn lock_check(
    found: &Discovered,
    graph: &millwright_config::graph::Graph,
    local: &workflows::Local,
) -> Check {
    let disk = match lockfile::read(&found.dir) {
        Ok(disk) => disk,
        Err(error) => {
            return Check::warn(
                "lock",
                format!("{} cannot be read: {error}", lock::FILE_NAME),
            );
        }
    };
    match disk {
        lockfile::OnDisk::Missing => Check::skip(
            "lock",
            format!("no {} yet; `mw apply` writes it", lock::FILE_NAME),
        ),
        lockfile::OnDisk::Unreadable { error, .. } => Check::warn(
            "lock",
            format!("{} cannot be read: {error}", lock::FILE_NAME),
        )
        .fix("run `mw apply`, which writes it again"),
        lockfile::OnDisk::Found { lock: locked, .. } => {
            let wanted =
                lockfile::wanted(&found.files, graph, &local.workflows, locked.policy.clone());
            let differences = wanted.differences(&locked);
            if differences.is_empty() {
                return Check::ok(
                    "lock",
                    format!(
                        "mw {} matches {}, and the files match it",
                        env!("CARGO_PKG_VERSION"),
                        lock::FILE_NAME
                    ),
                );
            }
            let mut check = Check::warn(
                "lock",
                format!("{} does not match the files", lock::FILE_NAME),
            )
            .fix("run `mw apply`; `mw plan` shows what it would write");
            for reason in differences.reasons() {
                check = check.note(reason);
            }
            check
        }
    }
}

fn workflows_check(local: &workflows::Local) -> Check {
    let changes = &local.comparison.changes;
    if changes.is_empty() {
        return Check::ok("workflows", "the generated workflows match the files");
    }
    if changes.iter().all(|change| change.action == Action::Create) {
        return Check::skip(
            "workflows",
            "no generated workflows in the working tree yet; `mw apply` writes them",
        );
    }
    let mut check = Check::warn(
        "workflows",
        format!(
            "{} of the generated workflows differ from the files",
            changes.len()
        ),
    )
    .fix("run `mw apply`, which restores them; `mw plan` shows the difference");
    for change in changes {
        let how = match change.action {
            Action::Create => "missing",
            Action::Delete => "no longer wanted",
            _ => "differs",
        };
        check = check.note(format!("{}: {how}", change.address.name()));
    }
    check
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use anstream::{AutoStream, ColorChoice};
    use clap::Parser;

    use crate::apply::Prompter;
    use crate::cli::{Cli, Command};
    use crate::output::Output;
    use crate::testing::{self, factory_path};

    struct Quiet;

    impl Prompter for Quiet {
        fn interactive(&self) -> bool {
            false
        }

        fn confirm(&mut self, _question: &str) -> bool {
            false
        }
    }

    fn mw(directory: &str, words: &[&str]) -> (u8, String, String) {
        let mut line = vec!["mw", "--directory", directory, "--repo", "acme/web"];
        line.extend_from_slice(words);
        let cli = Cli::try_parse_from(&line).expect("the command line parses");
        let deps = testing::deps(false, None);
        let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
        let mut output = Output::new(plain(), plain());
        let code = match &cli.command {
            Command::Apply(command) => {
                crate::apply::run_with_deps(command, &cli.global, &deps, &mut Quiet, &mut output)
            }
            Command::Doctor => crate::doctor::run_with_deps(&cli.global, &deps, &mut output),
            _ => panic!("not a command of this test"),
        };
        let (out, err) = output.into_parts();
        (
            code,
            String::from_utf8(out.into_inner()).expect("stdout is text"),
            String::from_utf8(err.into_inner()).expect("stderr is text"),
        )
    }

    fn applied() -> String {
        let directory = factory_path("factory");
        let (code, out, err) = mw(&directory, &["apply", "--yes", "--skip-remote"]);
        assert_eq!(code, 0, "{out}{err}");
        directory
    }

    fn doctor(directory: &str) -> String {
        let (code, out, err) = mw(directory, &["--offline", "doctor"]);
        assert_eq!(code, 0, "{out}{err}");
        out
    }

    fn root_of(directory: &str) -> PathBuf {
        crate::workflows::root_of(Path::new(directory))
    }

    #[test]
    fn a_factory_that_was_never_applied_has_nothing_to_compare() {
        let out = doctor(&factory_path("factory"));
        assert!(out.contains("skip  no millwright.lock yet"), "{out}");
        assert!(out.contains("skip  no generated workflows"), "{out}");
    }

    #[test]
    fn an_applied_factory_matches_its_lock_and_its_workflows() {
        let directory = applied();
        let out = doctor(&directory);
        assert!(out.contains("ok    mw "), "{out}");
        assert!(out.contains("matches millwright.lock"), "{out}");
        assert!(
            out.contains("ok    the generated workflows match the files"),
            "{out}"
        );
        assert!(out.contains("all checks passed"), "{out}");
    }

    #[test]
    fn a_file_edited_after_apply_makes_the_lock_and_the_workflows_stale() {
        let directory = applied();
        let coder = Path::new(&directory).join(".millwright/agents/coder.md");
        let text = std::fs::read_to_string(&coder).expect("the agent file");
        std::fs::write(&coder, format!("{text}\nMore.\n")).expect("an edited file");
        let out = doctor(&directory);
        assert!(
            out.contains("warn  millwright.lock does not match the files"),
            "{out}"
        );
        assert!(out.contains("digests: coder.md"), "{out}");
        assert!(out.contains("fix: run `mw apply`"), "{out}");
    }

    #[test]
    fn a_workflow_edited_by_hand_is_named() {
        let directory = applied();
        let path = root_of(&directory).join(".github/workflows/mw-signal.yml");
        let text = std::fs::read_to_string(&path).expect("a generated workflow");
        std::fs::write(&path, format!("{text}# hand edit\n")).expect("an edited workflow");
        let out = doctor(&directory);
        assert!(
            out.contains("warn  1 of the generated workflows differ from the files"),
            "{out}"
        );
        assert!(out.contains("mw-signal: differs"), "{out}");
    }
}

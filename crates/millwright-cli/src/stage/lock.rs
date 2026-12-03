//! The check that `mw run stage` makes against `millwright.lock` before a stage starts
//! (`docs/specs/0002-agent-files.md`, "`millwright.lock`"). A file that has other text than the
//! lock recorded, or that the lock records and the commit no longer has, means the factory was
//! changed without `mw apply`, so the generated jobs may not be the ones that the files ask for.
//! The stage stops with reason `lock-stale` and says to run `mw apply`.
//!
//! A factory with no lock, or one that cannot be read, passes, as does a file that the lock does
//! not list: a new file has no generated job that could be out of date.

use millwright_config::lock::{FileDifference, Lock};

use super::PhaseRunArgs;
use crate::lockfile::{self, OnDisk};

/// The reason that a stage fails with when the lock is stale.
const REASON: &str = "lock-stale";

/// `Err` with the summary of the stage when the lock records another digest for a file.
pub(super) fn recheck(ctx: &PhaseRunArgs<'_>) -> Result<(), String> {
    let Ok(OnDisk::Found { lock, .. }) = lockfile::read(&ctx.found.dir) else {
        return Ok(());
    };
    stale(&lock, &lockfile::digests(&ctx.found.files))
}

fn stale(locked: &Lock, files: &std::collections::BTreeMap<String, String>) -> Result<(), String> {
    let now = Lock {
        files: files.clone(),
        ..Lock::default()
    };
    let names: Vec<String> = now
        .differences(locked)
        .files
        .into_iter()
        .filter_map(|difference| match difference {
            FileDifference::Changed(path) | FileDifference::Removed(path) => Some(path),
            FileDifference::Added(_) => None,
        })
        .collect();
    if names.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{REASON}: millwright.lock does not match the files ({}); run `mw apply`",
        names.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock_of(files: &[(&str, &str)]) -> Lock {
        Lock {
            files: files
                .iter()
                .map(|(path, digest)| ((*path).to_owned(), (*digest).to_owned()))
                .collect(),
            ..Lock::default()
        }
    }

    fn files(files: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        lock_of(files).files
    }

    #[test]
    fn matching_digests_pass() {
        let locked = lock_of(&[("a.md", "sha256:1"), ("b.md", "sha256:2")]);
        assert_eq!(
            stale(
                &locked,
                &files(&[("a.md", "sha256:1"), ("b.md", "sha256:2")])
            ),
            Ok(())
        );
    }

    #[test]
    fn a_changed_or_missing_file_is_named() {
        let locked = lock_of(&[("a.md", "sha256:1"), ("b.md", "sha256:2")]);
        let error = stale(&locked, &files(&[("a.md", "sha256:9")])).expect_err("stale");
        assert!(error.starts_with("lock-stale: "), "{error}");
        assert!(error.contains("a.md, b.md"), "{error}");
        assert!(error.contains("mw apply"), "{error}");
    }

    #[test]
    fn a_new_file_that_the_lock_does_not_list_passes() {
        let locked = lock_of(&[("a.md", "sha256:1")]);
        assert_eq!(
            stale(
                &locked,
                &files(&[("a.md", "sha256:1"), ("new.md", "sha256:3")])
            ),
            Ok(())
        );
    }
}

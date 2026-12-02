//! Fixture directories. A fixture root holds one directory per case. A case is a directory
//! whose files are the input for one check. A case directory that starts with `.` is skipped.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

/// One case: a directory directly under a fixture root.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Fixture {
    name: String,
    path: PathBuf,
}

impl Fixture {
    /// The directory name. It names the case in failure reports.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The path of the case directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every file under the case, keyed by its `/`-separated path relative to the case. Files
    /// must be UTF-8 text. Hidden files and directories inside a case are included, because
    /// a factory fixture keeps its agent files under `.millwright/`.
    pub fn files(&self) -> Result<BTreeMap<String, String>, FixtureError> {
        let mut files = BTreeMap::new();
        read_tree(&self.path, "", &mut files)?;
        Ok(files)
    }
}

/// An error from reading fixtures or from a check that ran over them.
#[derive(Debug, Error)]
pub enum FixtureError {
    /// A directory could not be listed.
    #[error("cannot list `{}`: {source}", path.display())]
    ReadDir {
        /// The directory.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// A file could not be read as UTF-8 text.
    #[error("cannot read `{}` as UTF-8 text: {source}", path.display())]
    ReadFile {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// A file or directory name is not UTF-8, so it cannot be a fixture key.
    #[error("`{}` has a name that is not UTF-8", path.display())]
    NonUtf8Name {
        /// The entry.
        path: PathBuf,
    },
    /// The root has no case directories. An empty root must fail, so that a moved or
    /// renamed fixture cannot pass by checking nothing.
    #[error("no fixture cases under `{}`", path.display())]
    NoCases {
        /// The root.
        path: PathBuf,
    },
    /// One or more cases failed. Each entry is `case: message`.
    #[error("{} fixture case(s) failed:\n{}", failures.len(), failures.join("\n"))]
    Failed {
        /// The failures, in case name order.
        failures: Vec<String>,
    },
}

/// The case directories directly under `root`, in name order.
pub fn cases(root: &Path) -> Result<Vec<Fixture>, FixtureError> {
    let mut cases = Vec::new();
    for entry in sorted_entries(root)? {
        let path = entry.path();
        let name = file_name(&entry)?;
        if name.starts_with('.') || !path.is_dir() {
            continue;
        }
        cases.push(Fixture { name, path });
    }
    if cases.is_empty() {
        return Err(FixtureError::NoCases {
            path: root.to_path_buf(),
        });
    }
    Ok(cases)
}

/// Runs `check` on every case under `root`, in name order. It does not stop at the first
/// failure. It returns how many cases passed, or every failure with its case name.
pub fn run_cases<F>(root: &Path, mut check: F) -> Result<usize, FixtureError>
where
    F: FnMut(&Fixture) -> Result<(), String>,
{
    let mut passed = 0;
    let mut failures = Vec::new();
    for case in cases(root)? {
        match check(&case) {
            Ok(()) => passed += 1,
            Err(message) => failures.push(format!("{}: {message}", case.name())),
        }
    }
    if failures.is_empty() {
        Ok(passed)
    } else {
        Err(FixtureError::Failed { failures })
    }
}

fn read_tree(
    dir: &Path,
    prefix: &str,
    files: &mut BTreeMap<String, String>,
) -> Result<(), FixtureError> {
    for entry in sorted_entries(dir)? {
        let path = entry.path();
        let key = format!("{prefix}{}", file_name(&entry)?);
        if path.is_dir() {
            read_tree(&path, &format!("{key}/"), files)?;
        } else {
            let text = fs::read_to_string(&path).map_err(|source| FixtureError::ReadFile {
                path: path.clone(),
                source,
            })?;
            files.insert(key, text);
        }
    }
    Ok(())
}

fn sorted_entries(dir: &Path) -> Result<Vec<fs::DirEntry>, FixtureError> {
    let read_error = |source| FixtureError::ReadDir {
        path: dir.to_path_buf(),
        source,
    };
    let mut entries = fs::read_dir(dir)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(read_error)?;
    entries.sort_by_key(fs::DirEntry::file_name);
    Ok(entries)
}

fn file_name(entry: &fs::DirEntry) -> Result<String, FixtureError> {
    entry
        .file_name()
        .into_string()
        .map_err(|_| FixtureError::NonUtf8Name { path: entry.path() })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn root(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    }

    #[test]
    fn lists_case_directories_in_name_order_and_skips_hidden_and_files() {
        let names: Vec<String> = cases(&root("cases"))
            .expect("cases")
            .iter()
            .map(|case| case.name().to_owned())
            .collect();
        assert_eq!(names, ["alpha", "beta"]);
    }

    #[test]
    fn files_are_keyed_by_relative_path_and_include_hidden_entries() {
        let alpha = cases(&root("cases")).expect("cases").remove(0);
        let files = alpha.files().expect("files");
        let keys: Vec<&str> = files.keys().map(String::as_str).collect();
        assert_eq!(keys, ["a.txt", "nested/deep.md"]);
        assert_eq!(files["nested/deep.md"], "# deep\n");

        let hidden = Fixture {
            name: "hidden".to_owned(),
            path: root("cases").join(".hidden"),
        };
        assert!(hidden.files().expect("files").contains_key("ignored.txt"));
    }

    #[test]
    fn a_root_without_cases_is_an_error() {
        let error = cases(&root("no-cases")).expect_err("no cases");
        assert!(matches!(error, FixtureError::NoCases { .. }), "{error}");
    }

    #[test]
    fn a_missing_root_is_an_error() {
        let error = cases(&root("does-not-exist")).expect_err("missing");
        assert!(matches!(error, FixtureError::ReadDir { .. }), "{error}");
    }

    #[test]
    fn run_cases_checks_every_case_and_reports_each_failure_by_name() {
        let mut seen = Vec::new();
        let result = run_cases(&root("cases"), |case| {
            seen.push(case.name().to_owned());
            if case.name() == "alpha" {
                Err("alpha is wrong".to_owned())
            } else {
                Ok(())
            }
        });
        assert_eq!(seen, ["alpha", "beta"]);
        let error = result.expect_err("alpha fails");
        assert_eq!(
            error.to_string(),
            "1 fixture case(s) failed:\nalpha: alpha is wrong"
        );
    }

    #[test]
    fn run_cases_counts_passing_cases() {
        let passed = run_cases(&root("cases"), |_| Ok(())).expect("all pass");
        assert_eq!(passed, 2);
    }
}

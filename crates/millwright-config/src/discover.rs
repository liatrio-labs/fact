//! Finding the factory directory and reading its agent files. These are the only functions in
//! the crate that touch the file system.

use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::layers::SourceFile;

/// The factory directory, relative to a project root.
pub const FACTORY_DIR: &str = ".millwright/agents";

/// Why the factory directory could not be read.
#[derive(Debug, Error)]
pub enum DiscoverError {
    /// The directory could not be listed.
    #[error("cannot list `{}`: {source}", path.display())]
    ReadDir {
        /// The directory.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// A file could not be read.
    #[error("cannot read `{}`: {source}", path.display())]
    ReadFile {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// A file name or a file is not UTF-8 text.
    #[error("`{}` is not UTF-8 text", path.display())]
    NotText {
        /// The file.
        path: PathBuf,
    },
}

/// The factory directory for `start`: the nearest `.millwright/agents/` in `start` or one of its
/// parents, stopping at the version-control root.
#[must_use]
pub fn find_factory_dir(start: &Path) -> Option<PathBuf> {
    for directory in start.ancestors() {
        let candidate = directory.join(FACTORY_DIR);
        if candidate.is_dir() {
            return Some(candidate);
        }
        if directory.join(".git").exists() {
            return None;
        }
    }
    None
}

/// Whether a file name ends in `.md`. The comparison ignores case, so `CODER.MD` is an agent
/// file with an invalid name, not a file that mw silently skips.
#[must_use]
pub fn is_markdown(name: &str) -> bool {
    name.len() > 3
        && name
            .get(name.len() - 3..)
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".md"))
}

/// Reads every `*.md` file directly in `dir`, in name order. Each file's path is shown as
/// `label/<name>`. Subdirectories are not read.
pub fn read_factory_dir(dir: &Path, label: &str) -> Result<Vec<SourceFile>, DiscoverError> {
    let entries = fs::read_dir(dir).map_err(|source| DiscoverError::ReadDir {
        path: dir.to_path_buf(),
        source,
    })?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| DiscoverError::ReadDir {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(DiscoverError::NotText { path });
        };
        if is_markdown(&name) {
            names.push((name, path));
        }
    }
    names.sort();
    names
        .into_iter()
        .map(|(name, path)| {
            let text = fs::read_to_string(&path).map_err(|source| DiscoverError::ReadFile {
                path: path.clone(),
                source,
            })?;
            Ok(SourceFile {
                path: format!("{label}/{name}"),
                text,
            })
        })
        .collect()
}

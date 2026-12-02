//! Writing the starter files. Nothing is written until every file is known to be safe to write.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::render::Generated;

/// What happens to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Create,
    Overwrite,
    Unchanged,
}

impl Action {
    pub(super) fn word(self) -> &'static str {
        match self {
            Self::Create => "created",
            Self::Overwrite => "overwrote",
            Self::Unchanged => "unchanged",
        }
    }
}

#[derive(Debug)]
pub(super) struct Planned {
    pub(super) file: Generated,
    pub(super) action: Action,
}

#[derive(Debug)]
pub(super) enum Blocked {
    /// Files that exist with other content, and `--force` was not given.
    Exists(Vec<String>),
    Io {
        path: PathBuf,
        source: io::Error,
    },
}

/// Decides what to do with each file. A file with the same bytes is left alone, so a second run
/// changes nothing.
pub(super) fn plan(
    dir: &Path,
    files: Vec<Generated>,
    force: bool,
) -> Result<Vec<Planned>, Blocked> {
    let mut planned = Vec::new();
    let mut exists = Vec::new();
    for file in files {
        let path = dir.join(&file.name);
        let action = match fs::read_to_string(&path) {
            Ok(text) if text == file.text => Action::Unchanged,
            Ok(_) if force => Action::Overwrite,
            Ok(_) => {
                exists.push(file.name.clone());
                Action::Overwrite
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Action::Create,
            Err(source) => return Err(Blocked::Io { path, source }),
        };
        planned.push(Planned { file, action });
    }
    if exists.is_empty() {
        Ok(planned)
    } else {
        Err(Blocked::Exists(exists))
    }
}

pub(super) fn apply(dir: &Path, planned: &[Planned]) -> Result<(), Blocked> {
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| Blocked::Io { path, source }
    };
    fs::create_dir_all(dir).map_err(io(dir))?;
    for item in planned
        .iter()
        .filter(|item| item.action != Action::Unchanged)
    {
        let path = dir.join(&item.file.name);
        fs::write(&path, &item.file.text).map_err(io(&path))?;
    }
    Ok(())
}

/// Markdown files in `dir` that init did not write. They are read as agent files, so a second
/// intake agent among them makes `mw validate` fail.
pub(super) fn others(dir: &Path, written: &[Planned]) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| millwright_config::discover::is_markdown(name) && name != "README.md")
        .filter(|name| written.iter().all(|item| &item.file.name != name))
        .collect();
    names.sort();
    names
}

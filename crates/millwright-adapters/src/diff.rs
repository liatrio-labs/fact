//! What a pull request changes, read from GitHub: the paths it touches, and the factory files at
//! a commit. The guard in `millwright_run::guard` decides what the answer means.

use serde::Deserialize;

use crate::doctor::state::decode_base64;
use crate::github::{GitHubClient, GitHubError};

/// GitHub lists at most 3,000 files of a pull request, 100 to a page.
const FILES_PER_PAGE: usize = 100;
const FILE_PAGES: usize = 30;

/// The most factory files that are read at one commit.
const MAX_FACTORY_FILES: usize = 200;

#[derive(Deserialize)]
struct ChangedFile {
    filename: String,
    #[serde(default)]
    previous_filename: Option<String>,
}

/// The paths that pull request `number` changes, a rename counted under both names. `None` when
/// the pull request changes more files than GitHub lists, so the list cannot be trusted to be
/// whole.
///
/// # Errors
///
/// A GitHub error from any page.
pub async fn changed_paths(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    number: u64,
) -> Result<Option<Vec<String>>, GitHubError> {
    let mut paths = Vec::new();
    for page in 1..=FILE_PAGES {
        let files: Vec<ChangedFile> = client
            .get_json(&format!(
                "/repos/{owner}/{repo}/pulls/{number}/files?per_page={FILES_PER_PAGE}&page={page}"
            ))
            .await?;
        let last = files.len() < FILES_PER_PAGE;
        for file in files {
            paths.extend(file.previous_filename);
            paths.push(file.filename);
        }
        if last {
            return Ok(Some(paths));
        }
    }
    Ok(None)
}

#[derive(Deserialize)]
struct Tree {
    #[serde(default)]
    tree: Vec<Entry>,
    #[serde(default)]
    truncated: bool,
}

#[derive(Deserialize)]
struct Entry {
    path: String,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    sha: String,
}

#[derive(Deserialize)]
struct Blob {
    #[serde(default)]
    content: String,
    #[serde(default)]
    encoding: String,
}

/// The Markdown files below `directory` at `reference`, as `(path, text)`, in path order. `None`
/// when GitHub cuts the tree short or the directory holds more files than mw reads.
///
/// # Errors
///
/// A GitHub error from the tree or from any file.
pub async fn factory_files(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    reference: &str,
    directory: &str,
) -> Result<Option<Vec<(String, String)>>, GitHubError> {
    let tree: Tree = client
        .get_json(&format!(
            "/repos/{owner}/{repo}/git/trees/{reference}?recursive=1"
        ))
        .await?;
    if tree.truncated {
        return Ok(None);
    }
    let prefix = format!("{}/", directory.trim_matches('/'));
    let mut wanted: Vec<&Entry> = tree
        .tree
        .iter()
        .filter(|entry| {
            entry.kind == "blob"
                && entry.path.starts_with(&prefix)
                && std::path::Path::new(&entry.path)
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        })
        .collect();
    if wanted.len() > MAX_FACTORY_FILES {
        return Ok(None);
    }
    wanted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut files = Vec::new();
    for entry in wanted {
        let blob: Blob = client
            .get_json(&format!("/repos/{owner}/{repo}/git/blobs/{}", entry.sha))
            .await?;
        if blob.encoding != "base64" {
            return Ok(None);
        }
        let Some(text) =
            decode_base64(&blob.content).and_then(|bytes| String::from_utf8(bytes).ok())
        else {
            return Ok(None);
        };
        files.push((entry.path.clone(), text));
    }
    Ok(Some(files))
}

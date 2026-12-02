//! The factory files as they are on the default branch, which `mw plan` compares with the
//! working tree to find authority changes.
//!
//! Only the files directly in the factory directory are read. The reads are `GET`s of the
//! contents API.

use std::fmt::Write as _;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;

use crate::github::{GitHubClient, GitHubError};

/// One file of the baseline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// The path in the repository, for example `.millwright/agents/coder.md`.
    pub path: String,
    /// The text.
    pub text: String,
}

#[derive(Deserialize)]
struct Listing {
    path: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Content {
    #[serde(default)]
    content: String,
    #[serde(default)]
    encoding: String,
}

/// The markdown files of `dir` on `branch`, in name order. A directory that does not exist is
/// an empty list: the factory is new.
///
/// A file that is not valid base64 or not UTF-8 is skipped, because it could not be an agent
/// file; the working tree check reports files that matter.
///
/// # Errors
///
/// A GitHub error, other than 404 for the directory.
pub async fn read(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    branch: &str,
    dir: &str,
) -> Result<Vec<File>, GitHubError> {
    let query = format!("?ref={}", encode(branch));
    let listing: Vec<Listing> = match client
        .get_json(&format!("/repos/{owner}/{repo}/contents/{dir}{query}"))
        .await
    {
        Ok(listing) => listing,
        Err(error) if error.status() == Some(404) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut paths: Vec<String> = listing
        .into_iter()
        .filter(|entry| entry.kind == "file" && is_markdown(&entry.path))
        .map(|entry| entry.path)
        .collect();
    paths.sort();
    let mut files = Vec::new();
    for path in paths {
        let content: Content = client
            .get_json(&format!("/repos/{owner}/{repo}/contents/{path}{query}"))
            .await?;
        if content.encoding != "base64" {
            continue;
        }
        let squeezed: String = content
            .content
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let Some(text) = STANDARD
            .decode(squeezed)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
        else {
            continue;
        };
        files.push(File { path, text });
    }
    Ok(files)
}

fn is_markdown(path: &str) -> bool {
    path.len() > 3
        && path
            .get(path.len() - 3..)
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".md"))
}

fn encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(char::from(byte));
            }
            other => {
                out.push('%');
                let _ = write!(out, "{other:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_name_is_escaped() {
        assert_eq!(encode("release/1 x#"), "release/1%20x%23");
        assert_eq!(encode("main"), "main");
    }

    #[test]
    fn only_markdown_counts() {
        assert!(is_markdown(".millwright/agents/coder.md"));
        assert!(is_markdown("x.MD"));
        assert!(!is_markdown("notes.txt"));
        assert!(!is_markdown(".md"));
    }
}

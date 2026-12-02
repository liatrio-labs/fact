//! Opening a pull request that holds files, with the git data API: a branch off the default
//! branch, one commit, and the pull request. It needs no checkout and does not touch the
//! working tree.

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::github::{GitHubClient, GitHubError};
use crate::http::Method;

/// One file for the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// The path from the repository root.
    pub path: String,
    /// The new text, or `None` to delete the file.
    pub text: Option<String>,
}

/// The pull request that was opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    /// The branch that holds the commit.
    pub branch: String,
    /// The pull request number.
    pub number: u64,
    /// The address of the pull request.
    pub url: String,
    /// True when the pull request was already open for this branch and nothing was written.
    pub already_open: bool,
}

#[derive(Deserialize)]
struct Sha {
    sha: String,
}

#[derive(Deserialize)]
struct Ref {
    object: Sha,
}

#[derive(Deserialize)]
struct Commit {
    tree: Sha,
}

#[derive(Deserialize)]
struct Created {
    number: u64,
    html_url: String,
}

/// Commits `files` to a new branch `branch` off the default branch and opens a pull request.
///
/// A branch that already exists is reused as it is, because its name says what it holds: a
/// second run with the same files finds the first run's pull request and opens nothing.
///
/// # Errors
///
/// A GitHub error from any step.
pub async fn open(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    branch: &str,
    files: &[FileChange],
    title: &str,
    body: &str,
) -> Result<Opened, GitHubError> {
    let root = format!("/repos/{owner}/{repo}");
    let info = client.repository(owner, repo).await?;
    let base = info.default_branch;
    let existing = client
        .get_json::<Ref>(&format!("{root}/git/ref/heads/{branch}"))
        .await;
    match existing {
        Ok(_) => {
            let open: Vec<Created> = client
                .get_json(&format!(
                    "{root}/pulls?state=open&head={owner}:{branch}&base={base}"
                ))
                .await?;
            if let Some(pull) = open.into_iter().next() {
                return Ok(Opened {
                    branch: branch.to_owned(),
                    number: pull.number,
                    url: pull.html_url,
                    already_open: true,
                });
            }
        }
        Err(error) if error.status() == Some(404) => {
            commit_branch(client, &root, &base, branch, files, title).await?;
        }
        Err(error) => return Err(error),
    }
    let pull: Created = post(
        client,
        &format!("{root}/pulls"),
        &json!({ "title": title, "head": branch, "base": base, "body": body }),
    )
    .await?;
    Ok(Opened {
        branch: branch.to_owned(),
        number: pull.number,
        url: pull.html_url,
        already_open: false,
    })
}

async fn post<T: DeserializeOwned>(
    client: &GitHubClient,
    path: &str,
    body: &Value,
) -> Result<T, GitHubError> {
    let response = client
        .request(Method::Post, path, Some(body.to_string()))
        .await?;
    serde_json::from_str(&response.body).map_err(|error| GitHubError::InvalidResponse {
        method: Method::Post,
        path: path.to_owned(),
        message: error.to_string(),
    })
}

async fn commit_branch(
    client: &GitHubClient,
    root: &str,
    base: &str,
    branch: &str,
    files: &[FileChange],
    title: &str,
) -> Result<(), GitHubError> {
    let head: Ref = client
        .get_json(&format!("{root}/git/ref/heads/{base}"))
        .await?;
    let parent: Commit = client
        .get_json(&format!("{root}/git/commits/{}", head.object.sha))
        .await?;
    let mut entries = Vec::new();
    for file in files {
        let sha = match &file.text {
            Some(text) => {
                let blob: Sha = post(
                    client,
                    &format!("{root}/git/blobs"),
                    &json!({ "content": text, "encoding": "utf-8" }),
                )
                .await?;
                Value::String(blob.sha)
            }
            None => Value::Null,
        };
        entries.push(json!({ "path": file.path, "mode": "100644", "type": "blob", "sha": sha }));
    }
    let tree: Sha = post(
        client,
        &format!("{root}/git/trees"),
        &json!({ "base_tree": parent.tree.sha, "tree": entries }),
    )
    .await?;
    let commit: Sha = post(
        client,
        &format!("{root}/git/commits"),
        &json!({ "message": title, "tree": tree.sha, "parents": [head.object.sha] }),
    )
    .await?;
    client
        .request(
            Method::Post,
            &format!("{root}/git/refs"),
            Some(json!({ "ref": format!("refs/heads/{branch}"), "sha": commit.sha }).to_string()),
        )
        .await?;
    Ok(())
}

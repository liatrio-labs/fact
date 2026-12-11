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

/// The text of the pull request, and whether it opens as a draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proposal<'a> {
    /// The title, also the commit message.
    pub title: &'a str,
    /// The description.
    pub body: &'a str,
    /// Open it as a draft.
    pub draft: bool,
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
    proposal: Proposal<'_>,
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
            commit_branch(client, &root, &base, branch, files, proposal.title).await?;
        }
        Err(error) => return Err(error),
    }
    let pull: Created = post(
        client,
        &format!("{root}/pulls"),
        &json!({
            "title": proposal.title,
            "head": branch,
            "base": base,
            "body": proposal.body,
            "draft": proposal.draft,
        }),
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

/// What a pull request says now, read from the repository that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullState {
    /// The branch it comes from.
    pub head: String,
    /// Its description.
    pub body: String,
    /// Whether it is closed.
    pub closed: bool,
    /// Whether it was merged.
    pub merged: bool,
    /// The latest review that approves or asks for changes, as the login of the reviewer and the
    /// state in lowercase (`approved` or `changes_requested`).
    pub review: Option<(String, String)>,
}

#[derive(Deserialize)]
struct RawPull {
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    merged: bool,
    head: RawHead,
}

#[derive(Deserialize)]
struct RawHead {
    #[serde(rename = "ref")]
    name: String,
}

#[derive(Deserialize)]
struct RawReview {
    state: String,
    user: Option<RawUser>,
}

#[derive(Deserialize)]
struct RawUser {
    login: String,
}

/// Reads pull request `number` of `owner/name` and its latest deciding review. Nothing in a
/// forwarded event is trusted: this is where the state comes from.
///
/// # Errors
///
/// The GitHub error, for example `404` when the pull request or the repository is not there.
pub async fn read(
    client: &GitHubClient,
    owner: &str,
    name: &str,
    number: u64,
) -> Result<PullState, GitHubError> {
    let base = format!("/repos/{owner}/{name}/pulls/{number}");
    let pull: RawPull = client.get_json(&base).await?;
    let reviews: Vec<RawReview> = client
        .get_json(&format!("{base}/reviews?per_page=100"))
        .await?;
    let review = reviews
        .into_iter()
        .rev()
        .find(|review| matches!(review.state.as_str(), "APPROVED" | "CHANGES_REQUESTED"))
        .and_then(|review| Some((review.user?.login, review.state.to_lowercase())));
    Ok(PullState {
        head: pull.head.name,
        body: pull.body.unwrap_or_default(),
        closed: pull.state == "closed",
        merged: pull.merged,
        review,
    })
}

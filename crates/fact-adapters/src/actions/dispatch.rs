//! Starts a workflow with `workflow_dispatch`.

use std::collections::BTreeMap;

use serde_json::json;

use crate::github::{GitHubClient, GitHubError};
use crate::http::Method;

/// Starts `workflow` (a file name such as `fact-signal.yml`) on `reference` in `owner/name`, with
/// string inputs. GitHub answers `204` with no body.
///
/// # Errors
///
/// The GitHub error, for example `404` when the workflow is not on the branch or the token
/// cannot dispatch it.
pub async fn dispatch(
    client: &GitHubClient,
    (owner, name): (&str, &str),
    workflow: &str,
    reference: &str,
    inputs: &BTreeMap<&str, String>,
) -> Result<(), GitHubError> {
    let body = json!({ "ref": reference, "inputs": inputs }).to_string();
    let path = format!("/repos/{owner}/{name}/actions/workflows/{workflow}/dispatches");
    client.request(Method::Post, &path, Some(body)).await?;
    Ok(())
}

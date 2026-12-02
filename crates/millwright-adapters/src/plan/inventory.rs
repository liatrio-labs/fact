//! The inventory: one JSON document that lists what mw manages
//! (`docs/specs/0005-state-and-reconcile.md`, "Inventory").
//!
//! This module reads it. The ref `refs/mw/inventory` points to a commit whose tree holds
//! `inventory.json`. Anyone who can read the repository can read it, so `mw plan` works with a
//! read-only credential.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;

use super::address::Address;
use super::engine::{InventoryEntry, Ownership};
use crate::github::{GitHubClient, GitHubError};

/// The path of the document in the tree of the commit.
pub const FILE: &str = "inventory.json";
/// The inventory document version that this mw reads.
pub const VERSION: u32 = 1;

/// The inventory of one factory.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Inventory {
    /// The factory name.
    pub factory: Option<String>,
    /// Who made the last change.
    pub updated_by: Option<String>,
    /// What mw manages.
    pub entries: Vec<InventoryEntry>,
}

/// Why the inventory could not be read.
#[derive(Debug, thiserror::Error)]
pub enum InventoryError {
    /// The document is not a version 1 inventory.
    #[error("{0}")]
    Malformed(String),
    /// GitHub did not answer.
    #[error(transparent)]
    GitHub(#[from] GitHubError),
}

#[derive(Deserialize)]
struct Document {
    inventory_version: u32,
    #[serde(default)]
    factory: Option<String>,
    #[serde(default)]
    updated_by: Option<String>,
    #[serde(default)]
    resources: Vec<Resource>,
}

#[derive(Deserialize)]
struct Resource {
    address: String,
    ownership: Ownership,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    digest: Option<String>,
}

impl<'de> Deserialize<'de> for Ownership {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        match text.as_str() {
            "owned" => Ok(Self::Owned),
            "adopted" => Ok(Self::Adopted),
            "referenced" => Ok(Self::Referenced),
            other => Err(serde::de::Error::custom(format!(
                "unknown ownership `{other}`; expected owned, adopted, or referenced"
            ))),
        }
    }
}

/// Reads the text of `inventory.json`.
///
/// # Errors
///
/// [`InventoryError::Malformed`] when the text is not JSON, is not version 1, or names an
/// address that is not `adapter.kind.name`.
pub fn parse(text: &str) -> Result<Inventory, InventoryError> {
    let document: Document = serde_json::from_str(text).map_err(|error| {
        InventoryError::Malformed(format!("the inventory is not valid: {error}"))
    })?;
    if document.inventory_version != VERSION {
        return Err(InventoryError::Malformed(format!(
            "the inventory has version {}, and this mw reads version {VERSION}",
            document.inventory_version
        )));
    }
    let mut entries = Vec::new();
    for resource in document.resources {
        let address = Address::parse(&resource.address).ok_or_else(|| {
            InventoryError::Malformed(format!(
                "the inventory lists `{}`, which is not `adapter.kind.name`",
                resource.address
            ))
        })?;
        entries.push(InventoryEntry {
            address,
            ownership: resource.ownership,
            id: resource.id,
            digest: resource.digest,
        });
    }
    Ok(Inventory {
        factory: document.factory,
        updated_by: document.updated_by,
        entries,
    })
}

#[derive(Deserialize)]
struct RefResponse {
    object: Object,
}

#[derive(Deserialize)]
struct Object {
    sha: String,
}

#[derive(Deserialize)]
struct CommitResponse {
    tree: Object,
}

#[derive(Deserialize)]
struct TreeResponse {
    tree: Vec<TreeEntry>,
}

#[derive(Deserialize)]
struct TreeEntry {
    path: String,
    sha: String,
}

#[derive(Deserialize)]
struct BlobResponse {
    content: String,
    encoding: String,
}

/// Reads the inventory of `owner/repo`. `None` when the ref does not exist, which is a
/// factory that was never applied.
///
/// # Errors
///
/// A GitHub error, or [`InventoryError::Malformed`] when the ref does not lead to a readable
/// `inventory.json`.
pub async fn read(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
) -> Result<Option<Inventory>, InventoryError> {
    let base = format!("/repos/{owner}/{repo}/git");
    let reference: RefResponse = match client.get_json(&format!("{base}/ref/mw/inventory")).await {
        Ok(found) => found,
        Err(error) if error.status() == Some(404) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let commit: CommitResponse = client
        .get_json(&format!("{base}/commits/{}", reference.object.sha))
        .await?;
    let tree: TreeResponse = client
        .get_json(&format!("{base}/trees/{}", commit.tree.sha))
        .await?;
    let entry = tree
        .tree
        .iter()
        .find(|entry| entry.path == FILE)
        .ok_or_else(|| {
            InventoryError::Malformed(format!("the inventory commit has no `{FILE}`"))
        })?;
    let blob: BlobResponse = client
        .get_json(&format!("{base}/blobs/{}", entry.sha))
        .await?;
    if blob.encoding != "base64" {
        return Err(InventoryError::Malformed(format!(
            "the inventory blob has encoding `{}`, not base64",
            blob.encoding
        )));
    }
    let squeezed: String = blob
        .content
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let bytes = STANDARD.decode(squeezed).map_err(|error| {
        InventoryError::Malformed(format!("the inventory is not base64: {error}"))
    })?;
    let text = String::from_utf8(bytes)
        .map_err(|_| InventoryError::Malformed("the inventory is not UTF-8".to_owned()))?;
    parse(&text).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "inventory_version": 1,
      "factory": "acme-web",
      "updated_at": "2026-12-02T00:41:03Z",
      "updated_by": "alice",
      "mw_version": "0.1.0",
      "resources": [
        { "address": "github.app.acme-web-factory", "ownership": "owned", "id": "912345", "slug": "acme-web-factory" },
        { "address": "github-issues.label.mw:stage:planner", "ownership": "owned", "id": "LA_kwDO", "digest": "sha256:abc" },
        { "address": "github-issues.label.factory", "ownership": "adopted", "id": "LA_kwDO2" },
        { "address": "github.secret.MW_KEY", "ownership": "referenced", "scope": "repo" }
      ],
      "journal": null
    }"#;

    #[test]
    fn the_spec_example_parses() {
        let inventory = parse(SAMPLE).expect("parses");
        assert_eq!(inventory.factory.as_deref(), Some("acme-web"));
        assert_eq!(inventory.updated_by.as_deref(), Some("alice"));
        assert_eq!(inventory.entries.len(), 4);
        let planner = &inventory.entries[1];
        assert_eq!(planner.ownership, Ownership::Owned);
        assert_eq!(planner.digest.as_deref(), Some("sha256:abc"));
        assert_eq!(inventory.entries[2].ownership, Ownership::Adopted);
        assert_eq!(inventory.entries[3].ownership, Ownership::Referenced);
    }

    #[test]
    fn another_version_is_refused() {
        let error = parse(r#"{"inventory_version": 2, "resources": []}"#).expect_err("refused");
        assert!(error.to_string().contains("version 2"), "{error}");
    }

    #[test]
    fn a_bad_address_an_unknown_ownership_and_bad_json_are_refused() {
        for text in [
            r#"{"inventory_version": 1, "resources": [{"address": "nope", "ownership": "owned"}]}"#,
            r#"{"inventory_version": 1, "resources": [{"address": "a.b.c", "ownership": "mine"}]}"#,
            "not json",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn an_inventory_with_no_resources_is_empty() {
        let inventory = parse(r#"{"inventory_version": 1}"#).expect("parses");
        assert_eq!(inventory.entries.len(), 0, "{:?}", inventory.entries);
    }
}

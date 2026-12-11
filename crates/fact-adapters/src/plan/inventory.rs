//! The inventory: one JSON document that lists what fact manages
//! (`docs/specs/0005-state-and-reconcile.md`, "Inventory").
//!
//! The ref `refs/fact/inventory` points to a commit whose tree holds `inventory.json`. Anyone who
//! can read the repository can read it, so `fact plan` works with a read-only credential.
//! `fact apply` writes it: a blob, a tree, and a commit whose parent is the current target, and
//! then a ref update that is not forced, so a write that lost a race is refused and retried.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::address::Address;
use super::engine::{InventoryEntry, Ownership};
use crate::github::{GitHubClient, GitHubError};
use crate::http::Method;

/// The path of the document in the tree of the commit.
pub const FILE: &str = "inventory.json";
/// The inventory document version that this fact reads.
pub const VERSION: u32 = 1;

/// The most times a write is tried again after another apply moved the ref.
const MAX_ATTEMPTS: usize = 6;

/// The inventory of one factory.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Inventory {
    /// The factory name.
    pub factory: Option<String>,
    /// Who made the last change.
    pub updated_by: Option<String>,
    /// What fact manages.
    pub entries: Vec<InventoryEntry>,
    /// The apply that has not finished, if there is one.
    pub journal: Option<Journal>,
}

/// What an apply writes before its first remote change, and keeps up to date, so that the next
/// apply can say what happened. It is not a lock and not a log to replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    /// The id of the apply.
    pub apply_id: String,
    /// When it started, as an RFC 3339 time.
    pub started_at: String,
    /// Who ran it.
    pub by: String,
    /// The addresses it set out to change.
    pub planned: Vec<String>,
    /// The addresses it has finished.
    pub done: Vec<String>,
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
    /// Other applies kept moving the ref, so the write was given up.
    #[error("the inventory ref kept changing while fact wrote it; run `fact apply` again")]
    Contended,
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
    #[serde(default)]
    journal: Option<Journal>,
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
            "the inventory has version {}, and this fact reads version {VERSION}",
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
        journal: document.journal,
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

/// The commit that the ref points to, and the text of the document in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    /// The commit id.
    pub commit: String,
    /// The text of `inventory.json`.
    pub text: String,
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
    match read_head(client, owner, repo).await? {
        Some(head) => parse(&head.text).map(Some),
        None => Ok(None),
    }
}

/// Reads the commit and the text of the inventory. `None` when the ref does not exist.
///
/// # Errors
///
/// As [`read`], except that the text is not parsed.
pub async fn read_head(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
) -> Result<Option<Head>, InventoryError> {
    let base = format!("/repos/{owner}/{repo}/git");
    let reference: RefResponse = match client.get_json(&format!("{base}/ref/fact/inventory")).await
    {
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
    Ok(Some(Head {
        commit: reference.object.sha,
        text,
    }))
}

/// The whole document, with every field it has, so that a write keeps what this fact does not
/// know about (the resources of other adapters, and fields of a later version).
#[derive(Debug, Clone, PartialEq)]
pub struct Stored {
    document: Map<String, Value>,
}

/// Who changed the document, and when.
#[derive(Debug, Clone, Copy)]
pub struct Stamp<'a> {
    /// The factory name.
    pub factory: &'a str,
    /// An RFC 3339 time.
    pub at: &'a str,
    /// The login of the person.
    pub by: &'a str,
    /// The version of fact.
    pub fact_version: &'a str,
}

impl Stored {
    /// An inventory with nothing in it.
    #[must_use]
    pub fn empty() -> Self {
        let mut document = Map::new();
        document.insert("inventory_version".to_owned(), json!(VERSION));
        document.insert("resources".to_owned(), json!([]));
        document.insert("journal".to_owned(), Value::Null);
        Self { document }
    }

    /// Reads the text of a document.
    ///
    /// # Errors
    ///
    /// [`InventoryError::Malformed`] when it is not a version 1 inventory.
    pub fn from_text(text: &str) -> Result<Self, InventoryError> {
        parse(text)?;
        match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(document)) => Ok(Self { document }),
            _ => Err(InventoryError::Malformed(
                "the inventory is not a JSON object".to_owned(),
            )),
        }
    }

    /// The text to write.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut text = serde_json::to_string_pretty(&self.document).unwrap_or_default();
        text.push('\n');
        text
    }

    /// What the document says, as the plan reads it.
    #[must_use]
    pub fn inventory(&self) -> Inventory {
        parse(&self.to_text()).unwrap_or_default()
    }

    fn resources(&mut self) -> &mut Vec<Value> {
        let slot = self
            .document
            .entry("resources")
            .or_insert_with(|| json!([]));
        if !slot.is_array() {
            *slot = json!([]);
        }
        match slot {
            Value::Array(list) => list,
            _ => unreachable!("the slot was made an array above"),
        }
    }

    /// Sets the entry for an address, keeping fields of the old entry that `entry` does not name.
    pub fn upsert(&mut self, entry: &InventoryEntry) {
        let key = entry.address.key();
        let resources = self.resources();
        let at = resources.iter().position(|value| names(value, &key));
        let mut object = at
            .and_then(|index| resources.get(index))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        object.insert("address".to_owned(), json!(entry.address.to_string()));
        object.insert("ownership".to_owned(), json!(entry.ownership));
        match &entry.id {
            Some(id) => object.insert("id".to_owned(), json!(id)),
            None => object.remove("id"),
        };
        match &entry.digest {
            Some(digest) => object.insert("digest".to_owned(), json!(digest)),
            None => object.remove("digest"),
        };
        match at {
            Some(index) => resources[index] = Value::Object(object),
            None => resources.push(Value::Object(object)),
        }
    }

    /// Removes the entry for an address. Returns true when there was one.
    pub fn remove(&mut self, address: &Address) -> bool {
        let key = address.key();
        let resources = self.resources();
        let before = resources.len();
        resources.retain(|value| !names(value, &key));
        resources.len() != before
    }

    /// The journal, when an apply left one.
    #[must_use]
    pub fn journal(&self) -> Option<Journal> {
        self.document
            .get("journal")
            .and_then(|value| serde_json::from_value(value.clone()).ok())
    }

    /// Sets or clears the journal.
    pub fn set_journal(&mut self, journal: Option<&Journal>) {
        let value = journal.map_or(Value::Null, |journal| json!(journal));
        self.document.insert("journal".to_owned(), value);
    }

    /// Records who changed the document, and when.
    pub fn stamp(&mut self, stamp: Stamp<'_>) {
        self.document
            .insert("factory".to_owned(), json!(stamp.factory));
        self.document
            .insert("updated_at".to_owned(), json!(stamp.at));
        self.document
            .insert("updated_by".to_owned(), json!(stamp.by));
        self.document
            .insert("fact_version".to_owned(), json!(stamp.fact_version));
    }
}

fn names(value: &Value, key: &str) -> bool {
    value
        .get("address")
        .and_then(Value::as_str)
        .and_then(Address::parse)
        .is_some_and(|address| address.key() == key)
}

#[derive(Deserialize)]
struct Created {
    sha: String,
}

async fn create(
    client: &GitHubClient,
    base: &str,
    what: &str,
    body: &Value,
) -> Result<String, GitHubError> {
    let response = client
        .request(
            Method::Post,
            &format!("{base}/{what}"),
            Some(body.to_string()),
        )
        .await?;
    serde_json::from_str::<Created>(&response.body)
        .map(|created| created.sha)
        .map_err(|error| GitHubError::InvalidResponse {
            method: Method::Post,
            path: format!("{base}/{what}"),
            message: error.to_string(),
        })
}

/// Why one write of the document failed.
enum WriteFailure {
    /// Another write moved the ref first.
    Moved,
    Other(GitHubError),
}

async fn write_once(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    parent: Option<&str>,
    text: &str,
    message: &str,
) -> Result<(), WriteFailure> {
    let base = format!("/repos/{owner}/{repo}/git");
    let blob = create(
        client,
        &base,
        "blobs",
        &json!({ "content": text, "encoding": "utf-8" }),
    )
    .await
    .map_err(WriteFailure::Other)?;
    let tree = create(
        client,
        &base,
        "trees",
        &json!({ "tree": [{ "path": FILE, "mode": "100644", "type": "blob", "sha": blob }] }),
    )
    .await
    .map_err(WriteFailure::Other)?;
    let parents: Vec<&str> = parent.into_iter().collect();
    let commit = create(
        client,
        &base,
        "commits",
        &json!({ "message": message, "tree": tree, "parents": parents }),
    )
    .await
    .map_err(WriteFailure::Other)?;
    let moved = match parent {
        None => {
            client
                .request(
                    Method::Post,
                    &format!("{base}/refs"),
                    Some(json!({ "ref": "refs/fact/inventory", "sha": commit }).to_string()),
                )
                .await
        }
        Some(_) => {
            client
                .request(
                    Method::Patch,
                    &format!("{base}/refs/fact/inventory"),
                    Some(json!({ "sha": commit, "force": false }).to_string()),
                )
                .await
        }
    };
    match moved {
        Ok(_) => Ok(()),
        Err(error) if error.status() == Some(422) => Err(WriteFailure::Moved),
        Err(error) => Err(WriteFailure::Other(error)),
    }
}

/// Changes the inventory with `change` and writes it. The ref is updated without force, so a
/// write that lost a race to another apply reads the new document, applies `change` to it, and
/// tries again. Each write is one commit with `message`.
///
/// # Errors
///
/// A GitHub error, [`InventoryError::Malformed`] for a document that cannot be read, and
/// [`InventoryError::Contended`] when the ref kept moving.
pub async fn update(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    message: &str,
    mut change: impl FnMut(&mut Stored),
) -> Result<Stored, InventoryError> {
    for _ in 0..MAX_ATTEMPTS {
        let head = read_head(client, owner, repo).await?;
        let mut stored = match &head {
            Some(head) => Stored::from_text(&head.text)?,
            None => Stored::empty(),
        };
        change(&mut stored);
        let parent = head.as_ref().map(|head| head.commit.as_str());
        match write_once(client, owner, repo, parent, &stored.to_text(), message).await {
            Ok(()) => return Ok(stored),
            Err(WriteFailure::Moved) => {}
            Err(WriteFailure::Other(error)) => return Err(error.into()),
        }
    }
    Err(InventoryError::Contended)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "inventory_version": 1,
      "factory": "acme-web",
      "updated_at": "2026-12-02T00:41:03Z",
      "updated_by": "alice",
      "fact_version": "0.1.0",
      "resources": [
        { "address": "github.app.acme-web-factory", "ownership": "owned", "id": "912345", "slug": "acme-web-factory" },
        { "address": "github-issues.label.fact:stage:planner", "ownership": "owned", "id": "LA_kwDO", "digest": "sha256:abc" },
        { "address": "github-issues.label.factory", "ownership": "adopted", "id": "LA_kwDO2" },
        { "address": "github.secret.FACT_KEY", "ownership": "referenced", "scope": "repo" }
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

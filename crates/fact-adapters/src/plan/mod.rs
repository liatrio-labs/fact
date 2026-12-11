//! The plan engine (`docs/specs/0005-state-and-reconcile.md`, "Plan"): addresses, the pure
//! comparison of what the files want with what exists, the inventory, and the GitHub reads
//! for labels. Reading never writes.

pub mod address;
pub mod apply;
pub mod baseline;
pub mod engine;
pub mod inventory;
pub mod labels;

pub use address::{Address, glob};
pub use engine::{
    Action, Blocked, Change, Desired, FieldChange, Found, InventoryEntry, Ownership, Plan, Reason,
    compute, digest,
};
pub use inventory::{Inventory, InventoryError};

use crate::github::{GitHubClient, GitHubError};

/// The most pages of labels that fact reads. At 100 a page this is 5,000 labels.
const MAX_LABEL_PAGES: usize = 50;
const PAGE: usize = 100;

/// Every label of `owner/repo`.
///
/// # Errors
///
/// A GitHub error from any page.
pub async fn read_labels(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
) -> Result<Vec<labels::Label>, GitHubError> {
    let mut all = Vec::new();
    for page in 1..=MAX_LABEL_PAGES {
        let batch: Vec<labels::Label> = client
            .get_json(&format!(
                "/repos/{owner}/{repo}/labels?per_page={PAGE}&page={page}"
            ))
            .await?;
        let short = batch.len() < PAGE;
        all.extend(batch);
        if short {
            break;
        }
    }
    Ok(all)
}

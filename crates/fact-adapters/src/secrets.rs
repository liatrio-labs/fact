//! Actions secrets: which names exist, and writing a value
//! (`docs/specs/0006-identity-and-secrets.md`, "Actions secrets").
//!
//! GitHub never returns a secret value, so the only reads are names. A write encrypts the value
//! with the public key of the repository (or the organization) as a libsodium sealed box, and
//! uploads the ciphertext. The value is never logged and never kept after the call.

use std::collections::BTreeSet;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use dryoc::classic::crypto_box::crypto_box_seal;
use dryoc::constants::CRYPTO_BOX_SEALBYTES;
use serde::Deserialize;
use serde_json::json;
use thiserror::Error;

use crate::github::{GitHubClient, GitHubError};
use crate::http::Method;
use crate::plan::{Action, Address, Change, Reason};

/// The adapter that owns the secrets, and the kind of an address in a plan.
pub const ADAPTER: &str = crate::actions::ADAPTER;
/// The kind of a secret address.
pub const KIND: &str = "secret";

/// The most pages of names that a read follows, 100 names each.
const MAX_PAGES: u32 = 50;

/// Where a secret lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// A secret of the repository.
    Repo,
    /// An organization secret that only this repository can read.
    Org,
    /// An organization secret that every repository can read.
    OrgAll,
}

impl Scope {
    /// The words that a person sees.
    #[must_use]
    pub const fn words(self) -> &'static str {
        match self {
            Self::Repo => "repository",
            Self::Org => "organization",
            Self::OrgAll => "organization, all repositories",
        }
    }
}

/// The secret names that a repository can use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Names {
    /// The secrets of the repository.
    pub repo: BTreeSet<String>,
    /// The organization secrets that the repository can read.
    pub org: BTreeSet<String>,
}

impl Names {
    /// Whether a reference with `scope` finds its secret. A reference with no scope finds
    /// either kind.
    #[must_use]
    pub fn has(&self, name: &str, scope: Option<Scope>) -> bool {
        match scope {
            Some(Scope::Repo) => self.repo.contains(name),
            Some(Scope::Org | Scope::OrgAll) => self.org.contains(name),
            None => self.repo.contains(name) || self.org.contains(name),
        }
    }
}

/// A secret that the agent files refer to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    /// The secret name.
    pub name: String,
    /// The scope that the reference wrote, or `None` when it wrote none.
    pub scope: Option<Scope>,
    /// The agents whose files refer to it.
    pub used_by: Vec<String>,
}

/// The address of the secret `name`.
#[must_use]
pub fn address(name: &str) -> Address {
    Address::new(ADAPTER, KIND, name)
}

/// Compares the secrets that the files refer to with the names that exist. A secret that does
/// not exist is a blocked change, because only a person can say its value. One that exists is
/// unchanged. The names are all there is to compare: GitHub never returns a value.
#[must_use]
pub fn compare(needs: &[Need], names: &Names) -> (Vec<Change>, Vec<Address>) {
    let mut changes = Vec::new();
    let mut unchanged = Vec::new();
    for need in needs {
        if names.has(&need.name, need.scope) {
            unchanged.push(address(&need.name));
            continue;
        }
        changes.push(Change {
            address: address(&need.name),
            action: Action::Blocked,
            reason: Reason::Blocked,
            fields: Vec::new(),
            why: vec![format!("used by {}", need.used_by.join(", "))],
            help: vec![format!("set it: fact secrets set {}", need.name)],
        });
    }
    (changes, unchanged)
}

/// Why a value could not be encrypted.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SealError {
    /// The public key from GitHub is not 32 bytes of base64.
    #[error("the public key that GitHub returned is not a valid key")]
    BadKey,
    /// The encryption failed.
    #[error("the value could not be encrypted")]
    Encrypt,
}

/// Why a secret could not be written.
#[derive(Debug, Error)]
pub enum WriteError {
    /// GitHub refused or failed a request.
    #[error(transparent)]
    GitHub(#[from] GitHubError),
    /// The value could not be encrypted.
    #[error(transparent)]
    Seal(#[from] SealError),
}

/// Encrypts `value` for the base64 public key `key` the way `libsodium`'s `crypto_box_seal`
/// does, and returns the base64 ciphertext that GitHub expects.
pub fn seal(key: &str, value: &[u8]) -> Result<String, SealError> {
    let bytes = STANDARD.decode(key.trim()).map_err(|_| SealError::BadKey)?;
    let key: [u8; 32] = bytes.try_into().map_err(|_| SealError::BadKey)?;
    let mut sealed = vec![0_u8; value.len() + CRYPTO_BOX_SEALBYTES];
    crypto_box_seal(&mut sealed, value, &key).map_err(|_| SealError::Encrypt)?;
    Ok(STANDARD.encode(sealed))
}

#[derive(Deserialize)]
struct RawNames {
    #[serde(default)]
    total_count: usize,
    #[serde(default)]
    secrets: Vec<RawName>,
}

#[derive(Deserialize)]
struct RawName {
    name: String,
}

#[derive(Deserialize)]
struct RawKey {
    key_id: String,
    key: String,
}

#[derive(Deserialize)]
struct RawSecret {
    #[serde(default)]
    visibility: String,
}

#[derive(Deserialize)]
struct RawRepositories {
    #[serde(default)]
    total_count: usize,
    #[serde(default)]
    repositories: Vec<RawRepository>,
}

#[derive(Deserialize)]
struct RawRepository {
    id: u64,
}

/// The names of the secrets that `owner/repo` can use, or `None` when GitHub does not let the
/// credential read them (`403` or `404`), so that the caller can say it cannot tell.
pub async fn names(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
) -> Result<Option<Names>, GitHubError> {
    let base = format!("/repos/{owner}/{repo}/actions");
    let mut found = Names::default();
    for (list, target) in [
        ("secrets", &mut found.repo),
        ("organization-secrets", &mut found.org),
    ] {
        match read(client, &format!("{base}/{list}")).await {
            Ok(names) => *target = names,
            Err(error) if matches!(error.status(), Some(403 | 404)) => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok(Some(found))
}

async fn read(client: &GitHubClient, path: &str) -> Result<BTreeSet<String>, GitHubError> {
    let mut names = BTreeSet::new();
    for page in 1..=MAX_PAGES {
        let raw: RawNames = client
            .get_json(&format!("{path}?per_page=100&page={page}"))
            .await?;
        let empty = raw.secrets.is_empty();
        names.extend(raw.secrets.into_iter().map(|secret| secret.name));
        if empty || names.len() >= raw.total_count {
            break;
        }
    }
    Ok(names)
}

/// Writes `value` as the secret `name`, and returns where it went.
///
/// A repository secret goes to the repository. An organization secret that does not exist yet
/// is shared with this repository alone (`Scope::Org`) or with every repository
/// (`Scope::OrgAll`). One that exists keeps its visibility, and `Scope::Org` adds this
/// repository when the secret is shared with selected repositories only.
pub async fn write(
    client: &GitHubClient,
    target: (&str, &str, u64),
    name: &str,
    value: &[u8],
    scope: Scope,
) -> Result<(), WriteError> {
    let (owner, repo, repo_id) = target;
    match scope {
        Scope::Repo => {
            let base = format!("/repos/{owner}/{repo}/actions/secrets");
            let key: RawKey = client.get_json(&format!("{base}/public-key")).await?;
            let body = json!({
                "encrypted_value": seal(&key.key, value)?,
                "key_id": key.key_id,
            });
            client
                .request(
                    Method::Put,
                    &format!("{base}/{name}"),
                    Some(body.to_string()),
                )
                .await?;
        }
        Scope::Org | Scope::OrgAll => {
            let base = format!("/orgs/{owner}/actions/secrets");
            let key: RawKey = client.get_json(&format!("{base}/public-key")).await?;
            let access = access(client, &base, name, repo_id, scope).await?;
            let mut body = json!({
                "encrypted_value": seal(&key.key, value)?,
                "key_id": key.key_id,
                "visibility": access.visibility,
            });
            if let Some(ids) = access.repositories {
                body["selected_repository_ids"] = json!(ids);
            }
            client
                .request(
                    Method::Put,
                    &format!("{base}/{name}"),
                    Some(body.to_string()),
                )
                .await?;
        }
    }
    Ok(())
}

struct Access {
    visibility: String,
    repositories: Option<Vec<u64>>,
}

async fn access(
    client: &GitHubClient,
    base: &str,
    name: &str,
    repo_id: u64,
    scope: Scope,
) -> Result<Access, GitHubError> {
    let existing: Option<RawSecret> = match client.get_json(&format!("{base}/{name}")).await {
        Ok(found) => Some(found),
        Err(error) if error.status() == Some(404) => None,
        Err(error) => return Err(error),
    };
    if scope == Scope::OrgAll {
        return Ok(Access {
            visibility: "all".to_owned(),
            repositories: None,
        });
    }
    let Some(existing) = existing else {
        return Ok(selected(vec![repo_id]));
    };
    if existing.visibility != "selected" {
        return Ok(Access {
            visibility: existing.visibility,
            repositories: None,
        });
    }
    let mut ids = Vec::new();
    for page in 1..=MAX_PAGES {
        let listed: RawRepositories = client
            .get_json(&format!(
                "{base}/{name}/repositories?per_page=100&page={page}"
            ))
            .await?;
        let empty = listed.repositories.is_empty();
        ids.extend(listed.repositories.into_iter().map(|r| r.id));
        if empty || ids.len() >= listed.total_count {
            break;
        }
    }
    if !ids.contains(&repo_id) {
        ids.push(repo_id);
    }
    Ok(selected(ids))
}

fn selected(ids: Vec<u64>) -> Access {
    Access {
        visibility: "selected".to_owned(),
        repositories: Some(ids),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dryoc::classic::crypto_box::crypto_box_seal_open;
    use dryoc::classic::crypto_core::crypto_scalarmult_base;

    /// A key pair from fixed bytes, so that the tests do not need a key in the repository.
    fn recipient() -> (Recipient, String) {
        let mut secret = [0_u8; 32];
        for (byte, value) in secret.iter_mut().zip(1_u8..) {
            *byte = value;
        }
        let mut public = [0_u8; 32];
        crypto_scalarmult_base(&mut public, &secret);
        (Recipient { public, secret }, STANDARD.encode(public))
    }

    struct Recipient {
        public: [u8; 32],
        secret: [u8; 32],
    }

    impl Recipient {
        fn unseal(&self, sealed: &[u8]) -> Result<Vec<u8>, dryoc::Error> {
            let mut message = vec![0_u8; sealed.len().saturating_sub(CRYPTO_BOX_SEALBYTES)];
            crypto_box_seal_open(&mut message, sealed, &self.public, &self.secret)?;
            Ok(message)
        }
    }

    #[test]
    fn a_sealed_value_opens_with_the_matching_key() {
        let (secret, public) = recipient();
        let sealed = seal(&public, b"a value").expect("the value is sealed");
        let bytes = STANDARD.decode(sealed).expect("the result is base64");
        assert_eq!(bytes.len(), 32 + 16 + "a value".len());
        assert_eq!(secret.unseal(&bytes).expect("it opens"), b"a value");
    }

    #[test]
    fn two_seals_of_one_value_differ() {
        let (_, public) = recipient();
        assert_ne!(
            seal(&public, b"same").expect("sealed"),
            seal(&public, b"same").expect("sealed")
        );
    }

    /// A message that `PyNaCl`, which wraps libsodium's `crypto_box_seal`, sealed for the key
    /// from [`recipient`]. It is the example of GitHub's guide, run with a fixed key.
    const SEALED_BY_LIBSODIUM: &str = "seaZbGHQ35lUy38Ch1nnYFoyc4Bmq90XLbjCFSl0CDu/nHenF0xYYjTwhIJnydUzDlM609V5R2Vte3O0oyNQCUSCYEqmuRlXhg==";

    #[test]
    fn a_message_sealed_by_libsodium_opens() {
        let (secret, public) = recipient();
        assert_eq!(public, "B6N8vBQgk8i3VdwbEOhstCY3StFqqFPtC9/AsrhtHHw=");
        let bytes = STANDARD.decode(SEALED_BY_LIBSODIUM).expect("base64");
        assert_eq!(
            secret.unseal(&bytes).expect("libsodium's box opens"),
            b"hunter2-not-a-real-secret"
        );
    }

    #[test]
    fn a_key_that_is_not_a_key_is_refused() {
        assert_eq!(seal("not base64!", b"v"), Err(SealError::BadKey));
        assert_eq!(seal("AAAA", b"v"), Err(SealError::BadKey));
    }

    #[test]
    fn a_reference_without_a_scope_finds_either_kind() {
        let names = Names {
            repo: ["A".to_owned()].into(),
            org: ["B".to_owned()].into(),
        };
        assert!(names.has("A", None) && names.has("B", None));
        assert!(names.has("A", Some(Scope::Repo)) && !names.has("B", Some(Scope::Repo)));
        assert!(names.has("B", Some(Scope::Org)) && names.has("B", Some(Scope::OrgAll)));
        assert!(!names.has("A", Some(Scope::Org)) && !names.has("C", None));
    }
}

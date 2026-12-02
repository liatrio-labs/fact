//! The Actions secrets of [`FakeGitHub`](crate::github::FakeGitHub).
//!
//! The fake holds one key pair for the repository and for the organization. It opens every
//! sealed value it is given, so a test sees the plaintext that a client uploaded, and a client
//! that encrypts wrongly gets a `422`, as with GitHub.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use dryoc::classic::crypto_box::crypto_box_seal_open;
use dryoc::classic::crypto_core::crypto_scalarmult_base;
use dryoc::constants::CRYPTO_BOX_SEALBYTES;
use serde_json::{Value, json};

use millwright_adapters::http::{HttpResponse, Method};

/// The id that the fake gives the repository.
pub(crate) const REPOSITORY_ID: u64 = 77;
const KEY_ID: &str = "568250167242549743";

/// An organization secret, as the fake keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeOrgSecret {
    /// The plaintext that was uploaded.
    pub value: String,
    /// `all`, `private`, or `selected`.
    pub visibility: String,
    /// The ids of the repositories that a `selected` secret is shared with.
    pub repositories: Vec<u64>,
}

pub(crate) struct Store {
    secret: [u8; 32],
    public: [u8; 32],
    pub(crate) repo: BTreeMap<String, String>,
    pub(crate) org: BTreeMap<String, FakeOrgSecret>,
    pub(crate) forbidden: bool,
}

impl Default for Store {
    fn default() -> Self {
        let mut bytes = [0_u8; 32];
        for (offset, byte) in (101_u8..).zip(bytes.iter_mut()) {
            *byte = offset;
        }
        let mut public = [0_u8; 32];
        crypto_scalarmult_base(&mut public, &bytes);
        Self {
            secret: bytes,
            public,
            repo: BTreeMap::new(),
            org: BTreeMap::new(),
            forbidden: false,
        }
    }
}

/// The `per_page` and `page` of a query, with GitHub's defaults of 30 and 1.
fn paging(query: &str) -> (usize, usize) {
    let number = |key: &str, default: usize| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
            .and_then(|text| text.parse().ok())
            .filter(|value| *value > 0)
            .unwrap_or(default)
    };
    (number("per_page", 30), number("page", 1))
}

fn reply(status: u16, body: &Value) -> HttpResponse {
    HttpResponse {
        status,
        headers: BTreeMap::new(),
        body: body.to_string(),
    }
}

impl Store {
    fn public_key(&self) -> Value {
        json!({
            "key_id": KEY_ID,
            "key": STANDARD.encode(self.public),
        })
    }

    /// Opens an uploaded value, or says why GitHub would answer `422`.
    fn open(&self, body: &Value) -> Result<String, HttpResponse> {
        let invalid = |message: &str| reply(422, &json!({ "message": message }));
        if body.get("key_id").and_then(Value::as_str) != Some(KEY_ID) {
            return Err(invalid("key_id does not match the public key"));
        }
        let sealed = body
            .get("encrypted_value")
            .and_then(Value::as_str)
            .and_then(|text| STANDARD.decode(text).ok())
            .ok_or_else(|| invalid("encrypted_value is not base64"))?;
        let undecryptable = || invalid("encrypted_value could not be decrypted");
        let mut plain = vec![0_u8; sealed.len().saturating_sub(CRYPTO_BOX_SEALBYTES)];
        crypto_box_seal_open(&mut plain, &sealed, &self.public, &self.secret)
            .map_err(|_| undecryptable())?;
        String::from_utf8(plain).map_err(|_| invalid("the value is not text"))
    }

    fn names(&self, org: bool, query: &str) -> HttpResponse {
        if self.forbidden {
            return reply(403, &json!({ "message": "Resource not accessible" }));
        }
        let page: usize = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("page="))
            .and_then(|text| text.parse().ok())
            .unwrap_or(1);
        let names: Vec<&String> = if org {
            self.org
                .iter()
                .filter(|(_, secret)| {
                    secret.visibility != "selected" || secret.repositories.contains(&REPOSITORY_ID)
                })
                .map(|(name, _)| name)
                .collect()
        } else {
            self.repo.keys().collect()
        };
        let listed: Vec<Value> = if page == 1 {
            names.iter().map(|name| json!({ "name": name })).collect()
        } else {
            Vec::new()
        };
        reply(
            200,
            &json!({ "total_count": names.len(), "secrets": listed }),
        )
    }

    /// The routes under `/repos/{owner}/{repo}/actions`, with `rest` after `/actions`.
    pub(crate) fn repository(
        &mut self,
        method: Method,
        rest: &str,
        query: &str,
        body: &Value,
    ) -> Option<HttpResponse> {
        Some(match (method, rest) {
            (Method::Get, "/secrets") => self.names(false, query),
            (Method::Get, "/organization-secrets") => self.names(true, query),
            (Method::Get, "/secrets/public-key") => reply(200, &self.public_key()),
            (Method::Put, other) if other.starts_with("/secrets/") => {
                let name = &other["/secrets/".len()..];
                match self.open(body) {
                    Ok(value) => {
                        let existed = self.repo.insert(name.to_owned(), value).is_some();
                        reply(if existed { 204 } else { 201 }, &json!({}))
                    }
                    Err(response) => response,
                }
            }
            _ => return None,
        })
    }

    /// The routes under `/orgs/{org}/actions/secrets`, with `rest` after `/secrets`.
    pub(crate) fn organization(
        &mut self,
        method: Method,
        rest: &str,
        query: &str,
        body: &Value,
    ) -> HttpResponse {
        match (method, rest) {
            (Method::Get, "/public-key") => reply(200, &self.public_key()),
            (Method::Get, other) if other.ends_with("/repositories") => {
                let name = other
                    .trim_start_matches('/')
                    .trim_end_matches("/repositories");
                self.org.get(name).map_or_else(not_found, |secret| {
                    let (per_page, page) = paging(query);
                    let repositories: Vec<Value> = secret
                        .repositories
                        .iter()
                        .skip((page - 1) * per_page)
                        .take(per_page)
                        .map(|id| json!({ "id": id }))
                        .collect();
                    reply(
                        200,
                        &json!({
                            "total_count": secret.repositories.len(),
                            "repositories": repositories,
                        }),
                    )
                })
            }
            (Method::Get, other) => {
                self.org
                    .get(other.trim_start_matches('/'))
                    .map_or_else(not_found, |secret| {
                        reply(
                            200,
                            &json!({
                                "name": other.trim_start_matches('/'),
                                "visibility": secret.visibility,
                            }),
                        )
                    })
            }
            (Method::Put, other) => {
                let name = other.trim_start_matches('/');
                let value = match self.open(body) {
                    Ok(value) => value,
                    Err(response) => return response,
                };
                let visibility = body
                    .get("visibility")
                    .and_then(Value::as_str)
                    .unwrap_or("private")
                    .to_owned();
                let repositories = body
                    .get("selected_repository_ids")
                    .and_then(Value::as_array)
                    .map(|ids| ids.iter().filter_map(Value::as_u64).collect())
                    .unwrap_or_default();
                let existed = self
                    .org
                    .insert(
                        name.to_owned(),
                        FakeOrgSecret {
                            value,
                            visibility,
                            repositories,
                        },
                    )
                    .is_some();
                reply(if existed { 204 } else { 201 }, &json!({}))
            }
            _ => not_found(),
        }
    }
}

fn not_found() -> HttpResponse {
    reply(404, &json!({ "message": "Not Found" }))
}

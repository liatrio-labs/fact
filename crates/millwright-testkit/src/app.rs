//! The GitHub App of [`FakeGitHub`](crate::github::FakeGitHub): the manifest conversion, the
//! app and its installation (which answer only to a JWT signed with the app's own key), and the
//! Actions variables.
//!
//! The keys are generated when a test asks for them, so no key is ever written in the
//! repository.

use std::collections::{BTreeMap, BTreeSet};

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Value, json};

use millwright_adapters::http::{HttpResponse, Method};

/// What the fake will return for a manifest code.
#[derive(Debug, Clone)]
pub struct FakeConversion {
    /// The id of the app that is created.
    pub id: u64,
    /// Its slug.
    pub slug: String,
    /// The permissions that the created app has.
    pub permissions: BTreeMap<String, String>,
}

/// The app of the fake, once it exists.
pub(crate) struct FakeApp {
    pub(crate) id: u64,
    slug: String,
    key: KeyPair,
    permissions: BTreeMap<String, String>,
    installation: Option<BTreeMap<String, String>>,
}

/// What an installation token that the fake minted may do.
#[derive(Debug, Clone)]
pub(crate) struct TokenGrant {
    pub(crate) permissions: BTreeMap<String, String>,
    pub(crate) repositories: Vec<String>,
}

#[derive(Default)]
pub(crate) struct AppStore {
    app: Option<FakeApp>,
    codes: BTreeMap<String, FakeConversion>,
    used: BTreeSet<String>,
    pub(crate) variables: BTreeMap<String, String>,
    tokens: BTreeMap<String, TokenGrant>,
    minted: Vec<BTreeMap<String, String>>,
}

/// A private key in PEM, in the PKCS#1 form that GitHub hands out. The label is assembled from
/// parts so that the source holds no key header.
fn pem_of(key: &KeyPair) -> String {
    let label = format!("RSA {}", "PRIVATE KEY");
    let pkcs8 = AsDer::<aws_lc_rs::encoding::Pkcs8V1Der<'_>>::as_der(key)
        .map(|der| der.as_ref().to_vec())
        .unwrap_or_default();
    // A PKCS#8 wrapper of an RSA key is a fixed 26-byte header around the PKCS#1 key.
    let pkcs1 = pkcs8.get(26..).unwrap_or_default();
    let body = STANDARD.encode(pkcs1);
    let lines: Vec<&str> = body
        .as_bytes()
        .chunks(64)
        .filter_map(|chunk| std::str::from_utf8(chunk).ok())
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}

fn reply(status: u16, body: &Value) -> HttpResponse {
    HttpResponse {
        status,
        headers: BTreeMap::new(),
        body: body.to_string(),
    }
}

fn not_found() -> HttpResponse {
    reply(404, &json!({ "message": "Not Found" }))
}

fn unauthorized() -> HttpResponse {
    reply(
        401,
        &json!({ "message": "A JSON web token could not be decoded" }),
    )
}

fn levels(map: &BTreeMap<String, String>) -> Value {
    json!(map)
}

impl AppStore {
    /// Creates the app with a new key and returns the key as PEM.
    pub(crate) fn register(
        &mut self,
        id: u64,
        slug: &str,
        permissions: BTreeMap<String, String>,
    ) -> String {
        let Ok(key) = KeyPair::generate(KeySize::Rsa2048) else {
            unreachable!("generating an RSA key does not fail");
        };
        let pem = pem_of(&key);
        self.app = Some(FakeApp {
            id,
            slug: slug.to_owned(),
            key,
            permissions,
            installation: None,
        });
        pem
    }

    pub(crate) fn expect_code(&mut self, code: &str, conversion: FakeConversion) {
        self.codes.insert(code.to_owned(), conversion);
    }

    pub(crate) fn install(&mut self, permissions: Option<BTreeMap<String, String>>) {
        if let Some(app) = &mut self.app {
            app.installation = permissions;
        }
    }

    pub(crate) fn app_permissions(&self) -> Option<BTreeMap<String, String>> {
        self.app.as_ref().map(|app| app.permissions.clone())
    }

    pub(crate) fn is_installed(&self) -> bool {
        self.app
            .as_ref()
            .is_some_and(|app| app.installation.is_some())
    }

    fn jwt_ok(&self, authorization: &str) -> bool {
        let Some(app) = &self.app else { return false };
        let Some(token) = authorization.strip_prefix("Bearer ") else {
            return false;
        };
        let parts: Vec<&str> = token.split('.').collect();
        let [header, claims, signature] = parts.as_slice() else {
            return false;
        };
        let Ok(signature) = URL_SAFE_NO_PAD.decode(signature) else {
            return false;
        };
        let Ok(claims_bytes) = URL_SAFE_NO_PAD.decode(claims) else {
            return false;
        };
        let Ok(claims) = serde_json::from_slice::<Value>(&claims_bytes) else {
            return false;
        };
        if claims.get("iss").and_then(Value::as_u64) != Some(app.id) {
            return false;
        }
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, app.key.public_key().as_ref())
            .verify(
                format!("{header}.{}", token.split('.').nth(1).unwrap_or("")).as_bytes(),
                &signature,
            )
            .is_ok()
    }

    /// What the token in the `Authorization` header may do, when the fake minted it.
    pub(crate) fn grant_of(&self, authorization: &str) -> Option<TokenGrant> {
        self.tokens
            .get(authorization.strip_prefix("Bearer ")?)
            .cloned()
    }

    /// The permissions of each token that the fake minted, oldest first.
    pub(crate) fn minted(&self) -> Vec<BTreeMap<String, String>> {
        self.minted.clone()
    }

    fn mint(
        &mut self,
        id: &str,
        authorization: &str,
        repository: &str,
        body: &Value,
    ) -> HttpResponse {
        if !self.jwt_ok(authorization) {
            return unauthorized();
        }
        let Some(held) = self
            .app
            .as_ref()
            .and_then(|app| app.installation.clone())
            .filter(|_| id == "1")
        else {
            return not_found();
        };
        let name = repository.rsplit('/').next().unwrap_or_default();
        let asked_repositories: Vec<&str> = body
            .get("repositories")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if asked_repositories.iter().any(|asked| *asked != name) {
            return reply(
                422,
                &json!({ "message": "The repositories requested are not accessible to this installation." }),
            );
        }
        let wanted: BTreeMap<String, String> = match body.get("permissions") {
            Some(Value::Object(map)) => map
                .iter()
                .filter_map(|(scope, level)| Some((scope.clone(), level.as_str()?.to_owned())))
                .collect(),
            _ => held.clone(),
        };
        let beyond = wanted.iter().any(|(scope, level)| {
            !held
                .get(scope)
                .is_some_and(|have| crate::github::permissions::covers(have, level))
        });
        if beyond {
            return reply(
                422,
                &json!({ "message": "The permissions requested are not granted to this installation." }),
            );
        }
        let token = format!("ghs_FAKE{:032}", self.tokens.len() + 1);
        self.tokens.insert(
            token.clone(),
            TokenGrant {
                permissions: wanted.clone(),
                repositories: vec![name.to_owned()],
            },
        );
        self.minted.push(wanted.clone());
        reply(
            201,
            &json!({
                "token": token,
                "expires_at": "2099-01-01T00:00:00Z",
                "permissions": wanted,
                "repository_selection": "selected",
            }),
        )
    }

    /// The routes of the app: the conversion, the app, its installation on `repository`, and the
    /// tokens of the installation. `None` for a path that is not one of them.
    pub(crate) fn route(
        &mut self,
        method: Method,
        path: &str,
        authorization: &str,
        repository: &str,
        body: &Value,
    ) -> Option<HttpResponse> {
        if method == Method::Post
            && let Some(id) = path
                .strip_prefix("/app/installations/")
                .and_then(|rest| rest.strip_suffix("/access_tokens"))
        {
            return Some(self.mint(id, authorization, repository, body));
        }
        if method == Method::Post
            && let Some(code) = path
                .strip_prefix("/app-manifests/")
                .and_then(|rest| rest.strip_suffix("/conversions"))
        {
            return Some(self.convert(code));
        }
        let installation = format!("/repos/{repository}/installation");
        if method != Method::Get || (path != "/app" && path != installation) {
            return None;
        }
        if !self.jwt_ok(authorization) {
            return Some(unauthorized());
        }
        let app = self.app.as_ref()?;
        Some(if path == "/app" {
            reply(
                200,
                &json!({
                    "id": app.id,
                    "slug": app.slug,
                    "permissions": levels(&app.permissions),
                }),
            )
        } else {
            app.installation.as_ref().map_or_else(not_found, |held| {
                reply(
                    200,
                    &json!({ "id": 1, "app_id": app.id, "permissions": levels(held) }),
                )
            })
        })
    }

    fn convert(&mut self, code: &str) -> HttpResponse {
        if self.used.contains(code) {
            return reply(404, &json!({ "message": "Not Found" }));
        }
        let Some(conversion) = self.codes.get(code).cloned() else {
            return not_found();
        };
        self.used.insert(code.to_owned());
        let pem = self.register(conversion.id, &conversion.slug, conversion.permissions);
        reply(
            201,
            &json!({
                "id": conversion.id,
                "slug": conversion.slug,
                "client_id": "Iv1.fake",
                "client_secret": "not-a-real-client-secret",
                "webhook_secret": null,
                "pem": pem,
            }),
        )
    }

    /// The routes under `/repos/{owner}/{repo}/actions/variables`, with `rest` after
    /// `/variables`.
    pub(crate) fn variables(&mut self, method: Method, rest: &str, body: &Value) -> HttpResponse {
        let name = rest.trim_start_matches('/');
        match method {
            Method::Get => self.variables.get(name).map_or_else(not_found, |value| {
                reply(200, &json!({ "name": name, "value": value }))
            }),
            Method::Post => {
                let (Some(name), Some(value)) = (
                    body.get("name").and_then(Value::as_str),
                    body.get("value").and_then(Value::as_str),
                ) else {
                    return reply(422, &json!({ "message": "name and value are required" }));
                };
                if self.variables.contains_key(name) {
                    return reply(409, &json!({ "message": "Already exists" }));
                }
                self.variables.insert(name.to_owned(), value.to_owned());
                reply(201, &json!({}))
            }
            Method::Patch => {
                let Some(value) = body.get("value").and_then(Value::as_str) else {
                    return reply(422, &json!({ "message": "value is required" }));
                };
                match self.variables.get_mut(name) {
                    Some(held) => {
                        value.clone_into(held);
                        reply(204, &json!({}))
                    }
                    None => not_found(),
                }
            }
            _ => not_found(),
        }
    }
}

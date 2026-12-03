use std::io::{Read, Write};
use std::net::TcpStream;

use aws_lc_rs::encoding::{AsDer, Pkcs8V1Der};
use aws_lc_rs::rsa::{KeyPair, KeySize};
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};

use super::*;

fn permissions(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(scope, level)| ((*scope).to_owned(), (*level).to_owned()))
        .collect()
}

fn input<'a>(name: &'a str, held: &'a BTreeMap<String, String>) -> ManifestInput<'a> {
    ManifestInput {
        name,
        url: "https://github.com/acme/web",
        redirect_url: "http://127.0.0.1:4000/callback",
        permissions: held,
    }
}

#[test]
fn the_manifest_has_no_webhook_no_events_and_the_computed_permissions() {
    let held = permissions(&[("issues", "write"), ("metadata", "read")]);
    let manifest = manifest(&input("acme-web-factory", &held)).expect("a manifest");
    assert_eq!(manifest["hook_attributes"], json!({ "active": false }));
    assert_eq!(manifest["default_events"], json!([]));
    assert_eq!(manifest["public"], json!(false));
    assert_eq!(
        manifest["default_permissions"],
        json!({ "issues": "write", "metadata": "read" })
    );
    assert_eq!(manifest["redirect_url"], "http://127.0.0.1:4000/callback");
}

#[test]
fn a_name_over_34_characters_is_refused() {
    let held = permissions(&[]);
    let long = "x".repeat(35);
    assert_eq!(
        manifest(&input(&long, &held)),
        Err(ManifestError::NameTooLong(long.clone()))
    );
    assert!(manifest(&input(&"x".repeat(34), &held)).is_ok());
}

#[test]
fn the_app_never_asks_for_workflows_secrets_or_administration() {
    for scope in NEVER {
        let held = permissions(&[(scope, "write")]);
        assert_eq!(
            manifest(&input("a", &held)),
            Err(ManifestError::ForbiddenPermission((*scope).to_owned()))
        );
    }
}

#[test]
fn a_state_value_is_32_hex_digits_and_never_repeats() {
    let first = new_state().expect("randomness");
    assert_eq!(first.len(), 32);
    assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_ne!(first, new_state().expect("randomness"));
}

#[test]
fn the_link_to_the_page_keeps_the_manifest_in_the_fragment() {
    let held = permissions(&[("issues", "write")]);
    let manifest = manifest(&input("acme-web-factory", &held)).expect("a manifest");
    let link = page_link(
        PAGE_URL,
        &manifest,
        &Owner::Org("acme".to_owned()),
        "abc123",
    );
    let (before, fragment) = link.split_once('#').expect("a fragment");
    assert_eq!(before, PAGE_URL);
    assert!(!before.contains("manifest"));
    let value = |key: &str| {
        fragment
            .split('&')
            .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
            .expect("the key is there")
    };
    assert_eq!(value("o"), "acme");
    assert_eq!(value("s"), "abc123");
    let decoded = URL_SAFE_NO_PAD.decode(value("m")).expect("base64url");
    assert_eq!(
        serde_json::from_slice::<Value>(&decoded).expect("JSON"),
        manifest
    );
    let user = page_link(PAGE_URL, &manifest, &Owner::User, "abc123");
    assert!(user.contains("&o=-&"));
}

#[test]
fn the_page_has_no_backend_and_sends_the_manifest_only_to_github() {
    for forbidden in ["fetch(", "XMLHttpRequest", "sendBeacon", "WebSocket"] {
        assert!(!PAGE.contains(forbidden), "the page uses {forbidden}");
    }
    assert!(PAGE.contains("name=\"referrer\" content=\"no-referrer\""));
    assert_eq!(
        PAGE.matches("https://").count(),
        2,
        "the only URLs are the two GitHub forms"
    );
    assert!(PAGE.contains("https://github.com/settings/apps/new"));
    assert!(PAGE.contains("https://github.com/organizations/"));
}

const CODE: &str = "0123456789abcdef0123";

#[test]
fn a_bare_code_is_accepted_but_its_state_is_not_checked() {
    assert_eq!(
        parse_paste(&format!("  {CODE}\n"), "s1"),
        Ok(Pasted {
            code: CODE.to_owned(),
            state_checked: false
        })
    );
}

#[test]
fn a_link_is_accepted_when_its_state_matches() {
    let link = format!("{PAGE_URL}?code={CODE}&state=s1");
    assert_eq!(
        parse_paste(&link, "s1"),
        Ok(Pasted {
            code: CODE.to_owned(),
            state_checked: true
        })
    );
    let local = format!("http://127.0.0.1:4000/callback?code={CODE}&state=s1#top");
    assert!(parse_paste(&local, "s1").expect("a code").state_checked);
}

#[test]
fn a_link_with_the_wrong_or_no_state_is_refused() {
    assert_eq!(
        parse_paste(&format!("{PAGE_URL}?code={CODE}&state=other"), "s1"),
        Err(PasteError::WrongState)
    );
    assert_eq!(
        parse_paste(&format!("{PAGE_URL}?code={CODE}"), "s1"),
        Err(PasteError::NoState)
    );
}

#[test]
fn something_that_is_not_a_code_is_refused() {
    for text in [
        "",
        "hello",
        "https://example.com/",
        "not-hex-not-hex-not-hex",
        &format!("{PAGE_URL}?code=short&state=s1"),
    ] {
        assert_eq!(parse_paste(text, "s1"), Err(PasteError::NotACode), "{text}");
    }
}

fn get(port: u16, target: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connects");
    write!(stream, "GET {target} HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("writes");
    let mut text = String::new();
    stream.read_to_string(&mut text).expect("reads");
    text
}

#[test]
fn the_local_server_serves_the_form_then_takes_the_code_back() {
    let server = Callback::bind().expect("binds");
    let port = server.port().expect("a port");
    let held = permissions(&[("issues", "write")]);
    let manifest = manifest(&input("acme-web-factory", &held)).expect("a manifest");
    let form = local_page(&manifest, &Owner::User.form_url("s1"));
    let client = std::thread::spawn(move || {
        let page = get(port, "/");
        let missing = get(port, "/elsewhere");
        let back = get(port, &format!("/callback?code={CODE}&state=s1"));
        (page, missing, back)
    });
    let code = server
        .serve(&form, "s1", Duration::from_secs(10))
        .expect("the code comes back");
    assert_eq!(code, CODE);
    let (page, missing, back) = client.join().expect("the client ends");
    assert!(page.contains("action=\"https://github.com/settings/apps/new?state=s1\""));
    assert!(page.contains("&quot;active&quot;:false"));
    assert!(missing.starts_with("HTTP/1.1 404"));
    assert!(back.contains("You can close this tab"));
}

#[test]
fn the_local_server_refuses_a_callback_with_another_state() {
    let server = Callback::bind().expect("binds");
    let port = server.port().expect("a port");
    let client = std::thread::spawn(move || get(port, &format!("/callback?code={CODE}&state=bad")));
    let outcome = server.serve("", "s1", Duration::from_secs(10));
    assert!(matches!(outcome, Err(CallbackError::WrongState)));
    assert!(
        client
            .join()
            .expect("the client ends")
            .contains("Nothing was done")
    );
}

#[test]
fn the_local_server_gives_up_after_the_time_limit() {
    let server = Callback::bind().expect("binds");
    let outcome = server.serve("", "s1", Duration::from_millis(60));
    assert!(matches!(outcome, Err(CallbackError::TimedOut)));
}

/// The PEM of a new key, with the label assembled from parts so that the source holds no key
/// header. `pkcs1` strips the fixed 26-byte PKCS#8 header, as GitHub's keys come.
fn pem_for(key: &KeyPair, pkcs1: bool) -> String {
    let der = AsDer::<Pkcs8V1Der<'_>>::as_der(key).expect("DER");
    let (label, bytes) = if pkcs1 {
        (format!("RSA {}", "PRIVATE KEY"), &der.as_ref()[26..])
    } else {
        ("PRIVATE KEY".to_owned(), der.as_ref())
    };
    let body = STANDARD.encode(bytes);
    let lines: Vec<&str> = body
        .as_bytes()
        .chunks(64)
        .map(|chunk| std::str::from_utf8(chunk).expect("ASCII"))
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}

#[test]
fn a_jwt_signed_with_either_key_format_verifies_with_the_public_key() {
    let key = KeyPair::generate(KeySize::Rsa2048).expect("a key");
    for pkcs1 in [true, false] {
        let jwt = app_jwt(4242, &pem_for(&key, pkcs1), 1_000_000).expect("a JWT");
        let token = jwt.expose();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let header: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).expect("b64")).expect("JSON");
        assert_eq!(header, json!({ "alg": "RS256", "typ": "JWT" }));
        let claims: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).expect("b64")).expect("JSON");
        assert_eq!(claims["iss"], 4242);
        assert_eq!(claims["iat"], 1_000_000 - 60);
        assert_eq!(claims["exp"], 1_000_000 + 540);
        let signature = URL_SAFE_NO_PAD.decode(parts[2]).expect("b64");
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key.public_key().as_ref())
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .expect("the signature verifies");
    }
}

#[test]
fn text_that_is_not_a_private_key_cannot_sign() {
    assert_eq!(app_jwt(1, "hello", 0).err(), Some(KeyError::NotPem));
    let other = format!(
        "-----BEGIN {}-----\nAAAA\n-----END {}-----\n",
        "CERTIFICATE", "CERTIFICATE"
    );
    assert_eq!(app_jwt(1, &other, 0).err(), Some(KeyError::NotPem));
    let junk = format!(
        "-----BEGIN {0}-----\nAAAA\n-----END {0}-----\n",
        "PRIVATE KEY"
    );
    assert_eq!(app_jwt(1, &junk, 0).err(), Some(KeyError::Rejected));
}

#[test]
fn the_debug_text_of_a_converted_app_hides_the_key() {
    let converted = Converted {
        id: 7,
        slug: "acme".to_owned(),
        pem: Zeroizing::new("super-secret-key-material".to_owned()),
    };
    let text = format!("{converted:?}");
    assert!(!text.contains("super-secret"), "{text}");
}

fn identity(managed: bool, shared: bool) -> Identity {
    Identity {
        name: "acme-web-factory".to_owned(),
        uses_app: true,
        mw_manages_app: managed,
        shared,
    }
}

fn wanted() -> BTreeMap<String, String> {
    permissions(&[
        ("contents", "write"),
        ("issues", "write"),
        ("metadata", "read"),
    ])
}

fn checked(installed: bool, held: &[(&str, &str)]) -> AppState {
    AppState {
        id: Some(4242),
        key_exists: Some(true),
        live: Some(Live::Checked {
            slug: "acme-factory".to_owned(),
            installed,
            permissions: permissions(held),
        }),
    }
}

fn say(changes: &[Change]) -> String {
    use std::fmt::Write as _;
    let mut text = String::new();
    for change in changes {
        let _ = write!(
            text,
            "{:?} {} {:?}\n  why: {}\n  help: {}\n",
            change.action,
            change.address,
            change.reason,
            change.why.join("; "),
            change.help.join(" | ")
        );
    }
    text
}

#[test]
fn an_app_that_is_not_set_up_blocks_and_names_the_command() {
    let (changes, unchanged) = compare(
        &identity(true, false),
        &wanted(),
        &AppState::default(),
        "acme/web",
    );
    assert_eq!(unchanged.len(), 0);
    insta::assert_snapshot!("compare_not_set_up", say(&changes));
}

#[test]
fn a_missing_key_secret_counts_as_not_set_up() {
    let state = AppState {
        id: Some(1),
        key_exists: Some(false),
        live: None,
    };
    let (changes, _) = compare(&identity(true, false), &wanted(), &state, "acme/web");
    assert_eq!(changes[0].action, Action::Blocked);
}

#[test]
fn an_existing_or_shared_app_that_is_not_connected_is_a_manual_step() {
    let (own, _) = compare(
        &identity(false, false),
        &wanted(),
        &AppState::default(),
        "acme/web",
    );
    insta::assert_snapshot!("compare_existing_not_connected", say(&own));
    let (shared, _) = compare(
        &identity(false, true),
        &wanted(),
        &AppState::default(),
        "acme/web",
    );
    insta::assert_snapshot!("compare_shared_not_connected", say(&shared));
}

#[test]
fn a_rejected_key_is_a_manual_step() {
    let state = AppState {
        id: Some(1),
        key_exists: Some(true),
        live: Some(Live::Rejected),
    };
    let (changes, _) = compare(&identity(false, false), &wanted(), &state, "acme/web");
    insta::assert_snapshot!("compare_rejected", say(&changes));
}

#[test]
fn an_app_that_is_not_installed_says_where_to_install_it() {
    let (own, _) = compare(
        &identity(true, false),
        &wanted(),
        &checked(false, &[]),
        "acme/web",
    );
    insta::assert_snapshot!("compare_not_installed", say(&own));
    let (shared, _) = compare(
        &identity(false, true),
        &wanted(),
        &checked(false, &[]),
        "acme/web",
    );
    insta::assert_snapshot!("compare_shared_not_installed", say(&shared));
}

#[test]
fn a_shared_app_that_lacks_a_permission_is_a_manual_step_for_its_owner() {
    let held = [
        ("contents", "read"),
        ("issues", "write"),
        ("metadata", "read"),
    ];
    let (changes, unchanged) = compare(
        &identity(false, true),
        &wanted(),
        &checked(true, &held),
        "acme/web",
    );
    assert_eq!(unchanged.len(), 0);
    insta::assert_snapshot!("compare_shared_missing_permission", say(&changes));
}

#[test]
fn an_app_that_holds_everything_is_unchanged_and_a_higher_level_is_enough() {
    let held = [
        ("contents", "write"),
        ("issues", "write"),
        ("metadata", "read"),
        ("checks", "write"),
    ];
    let (changes, unchanged) = compare(
        &identity(true, false),
        &wanted(),
        &checked(true, &held),
        "acme/web",
    );
    assert_eq!(changes.len(), 0);
    assert_eq!(unchanged, [address("acme-web-factory")]);
}

#[test]
fn an_app_that_nobody_checked_is_unchanged() {
    let state = AppState {
        id: Some(1),
        key_exists: Some(true),
        live: None,
    };
    let (changes, unchanged) = compare(&identity(true, false), &wanted(), &state, "acme/web");
    assert_eq!(changes.len(), 0);
    assert_eq!(unchanged.len(), 1);
}

#[test]
fn the_job_token_identity_has_nothing_to_compare() {
    let mut token = identity(true, false);
    token.uses_app = false;
    let (changes, unchanged) = compare(&token, &wanted(), &AppState::default(), "acme/web");
    assert!(changes.is_empty() && unchanged.is_empty());
}

#[derive(Debug)]
struct MintMock {
    installation_status: u16,
    seen: std::sync::Mutex<Vec<crate::http::HttpRequest>>,
    fake_token: String,
}

impl crate::http::HttpTransport for MintMock {
    fn send(
        &self,
        request: crate::http::HttpRequest,
    ) -> crate::http::BoxFuture<'_, Result<crate::http::HttpResponse, crate::http::TransportError>>
    {
        self.seen.lock().unwrap().push(request.clone());
        Box::pin(async move {
            if request.url.ends_with("/repos/acme/web/installation") {
                if self.installation_status == 404 {
                    return Ok(crate::http::HttpResponse {
                        status: 404,
                        headers: BTreeMap::new(),
                        body: r#"{"message":"Not Found"}"#.to_owned(),
                    });
                }
                return Ok(crate::http::HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: r#"{"id":99,"permissions":{"issues":"write","contents":"write"}}"#
                        .to_owned(),
                });
            }
            if request.url.ends_with("/app/installations/99/access_tokens") {
                return Ok(crate::http::HttpResponse {
                    status: 201,
                    headers: BTreeMap::new(),
                    body: json!({
                        "token": self.fake_token,
                        "expires_at": "2026-12-03T01:00:00Z",
                        "permissions": {
                            "metadata": "read",
                            "contents": "read",
                            "issues": "read",
                            "pull_requests": "read"
                        }
                    })
                    .to_string(),
                });
            }
            Ok(crate::http::HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: r#"{"message":"unexpected"}"#.to_owned(),
            })
        })
    }
}

#[test]
fn mint_installation_token_requests_narrowed_repo_and_permissions_and_redacts_debug() {
    let key = KeyPair::generate(KeySize::Rsa2048).expect("a key");
    let pem = pem_for(&key, true);
    let fake = format!("{}{}", "ghs_", "FAKE0000000000000000000000000000000");
    let transport = std::sync::Arc::new(MintMock {
        installation_status: 200,
        seen: std::sync::Mutex::new(Vec::new()),
        fake_token: fake.clone(),
    });
    let client = GitHubClient::with_transport(SecretString::new("unused"), transport.clone());
    let perms = stage_permissions(
        StageJob::Agent,
        &["contents:write", "pull_requests:write", "projects:write"],
        true,
    );
    assert!(
        perms.values().all(|level| level == "read"),
        "agent permissions must never include write: {perms:?}"
    );
    assert_eq!(perms.get("actions").map(String::as_str), Some("read"));
    assert_eq!(perms.get("checks").map(String::as_str), Some("read"));

    let minted = crate::http::block_on(mint_installation_token(
        &client,
        ("acme", "web"),
        4242,
        &pem,
        1_000_000,
        &perms,
    ))
    .expect("runtime")
    .expect("minted token");

    assert_eq!(minted.installation_id, 99);
    assert_eq!(minted.token.expose(), fake);
    let debug = format!("{minted:?}");
    assert!(!debug.contains(&fake), "Debug leaked token: {debug}");

    let seen = transport.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].method, Method::Get);
    assert!(seen[0].headers["authorization"].starts_with("Bearer "));
    assert_eq!(seen[1].method, Method::Post);
    let body: Value = serde_json::from_str(seen[1].body.as_deref().unwrap()).unwrap();
    assert_eq!(body["repositories"], json!(["web"]));
    assert_eq!(body["permissions"]["issues"], json!("read"));
    assert_eq!(body["permissions"]["actions"], json!("read"));
}

#[test]
fn mint_installation_token_rejects_forbidden_permissions_before_network() {
    let key = KeyPair::generate(KeySize::Rsa2048).expect("a key");
    let pem = pem_for(&key, true);
    for scope in NEVER {
        let transport = std::sync::Arc::new(MintMock {
            installation_status: 200,
            seen: std::sync::Mutex::new(Vec::new()),
            fake_token: "unused".to_owned(),
        });
        let client = GitHubClient::with_transport(SecretString::new("unused"), transport.clone());
        let perms = permissions(&[(scope, "write")]);
        let err = crate::http::block_on(mint_installation_token(
            &client,
            ("acme", "web"),
            4242,
            &pem,
            1_000_000,
            &perms,
        ))
        .expect("runtime")
        .expect_err("forbidden");
        assert!(matches!(err, MintError::ForbiddenPermission(ref s) if s == scope));
        assert!(transport.seen.lock().unwrap().is_empty());
    }
}

#[test]
fn mint_installation_token_reports_not_installed_on_404() {
    let key = KeyPair::generate(KeySize::Rsa2048).expect("a key");
    let pem = pem_for(&key, true);
    let transport = std::sync::Arc::new(MintMock {
        installation_status: 404,
        seen: std::sync::Mutex::new(Vec::new()),
        fake_token: "unused".to_owned(),
    });
    let client = GitHubClient::with_transport(SecretString::new("unused"), transport);
    let perms = stage_permissions(StageJob::Prepare, &["projects:write"], false);
    assert_eq!(
        perms.get("organization_projects").map(String::as_str),
        Some("write")
    );
    let err = crate::http::block_on(mint_installation_token(
        &client,
        ("acme", "web"),
        4242,
        &pem,
        1_000_000,
        &perms,
    ))
    .expect("runtime")
    .expect_err("not installed");
    assert!(matches!(
        err,
        MintError::NotInstalled { ref owner, ref repo } if owner == "acme" && repo == "web"
    ));
}

#[test]
fn mask_lines_and_github_output_entry_handle_multiline_safely() {
    let masks = mask_lines(["single", "line1\r\n\nline2\n"]);
    assert_eq!(
        masks,
        "::add-mask::single\n::add-mask::line1\n::add-mask::line2\n"
    );
    assert_eq!(
        github_output_entry("next", "agent").as_deref(),
        Some("next=agent\n")
    );
    let multi = github_output_entry("prompt", "hello\nMW_EOF_0\nworld").expect("no token");
    assert!(multi.starts_with("prompt<<MW_EOF_1\n"));
    assert!(multi.ends_with("\nMW_EOF_1\n"));
}

#[test]
fn a_token_shaped_value_never_becomes_a_github_output_entry() {
    let user_token = format!("gho_{}", "a1B2".repeat(9));
    let app_token = format!("ghs_{}", "Z9y8".repeat(9));
    assert_eq!(github_output_entry("token", &user_token), None);
    assert_eq!(
        github_output_entry("prompt", &format!("line one\nuse {app_token}\n")),
        None
    );
}

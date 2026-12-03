//! Secret wrapper and scrubbing helpers.
//!
//! `SecretString` never prints its inner value in `Debug` or `Display`. All error bodies and
//! URLs passed out of HTTP adapters run through [`scrub_secrets`] (which includes
//! [`millwright_diag::redact`]) before entering an error or diagnostic.

use std::fmt;

/// A credential value held in memory and masked in all formatting output.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    /// Wrap a credential string.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Access the raw credential only at an authenticated boundary (an `Authorization` header
    /// or OS keychain storage).
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// True when the wrapped credential is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("\"[REDACTED]\"")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Scrub credential patterns and token shapes from text before placing it in errors, logs, or
/// cassettes.
#[must_use]
pub fn scrub_secrets(text: &str) -> String {
    let pass1 = scrub_bearer_and_access_token(text);
    let pass2 = scrub_url_userinfo(&pass1);
    let pass3 = scrub_oauth_codes(&pass2);
    millwright_diag::redact(&pass3)
}

/// OAuth device-flow codes stay usable until the challenge expires: a leaked `device_code` can
/// be polled for the approved token.
const OAUTH_CODE_KEYS: [&str; 2] = ["device_code", "user_code"];

fn scrub_oauth_codes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((idx, key)) = OAUTH_CODE_KEYS
        .iter()
        .filter_map(|key| rest.find(key).map(|idx| (idx, *key)))
        .min_by_key(|(idx, _)| *idx)
    {
        let value_start = idx + key.len();
        out.push_str(&rest[..value_start]);
        let after_key = &rest[value_start..];
        let Some(prefix_len) = oauth_value_prefix_len(after_key) else {
            rest = after_key;
            continue;
        };
        out.push_str(&after_key[..prefix_len]);
        let value = &after_key[prefix_len..];
        let value_len = value
            .find(['"', '\\', '&', ' ', '\r', '\n', '\'', ','])
            .unwrap_or(value.len());
        out.push_str("[REDACTED]");
        rest = &value[value_len..];
    }
    out.push_str(rest);
    out
}

/// Length of the text between a code key and its value: `=` in a form, or the closing quote,
/// colon, and opening quote in JSON (each quote possibly backslash-escaped).
fn oauth_value_prefix_len(after_key: &str) -> Option<usize> {
    if after_key.starts_with('=') {
        return Some(1);
    }
    let mut cursor = after_key;
    for expected in ['"', ':', '"'] {
        cursor = cursor.trim_start_matches(['\\', ' ', '\t']);
        cursor = cursor.strip_prefix(expected)?;
    }
    Some(after_key.len() - cursor.len())
}

fn scrub_bearer_and_access_token(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let lower = rest.to_ascii_lowercase();
        let next_bearer = lower.find("bearer ").map(|idx| (idx, "bearer "));
        let next_form = lower
            .find("access_token=")
            .map(|idx| (idx, "access_token="));
        let next_json = find_json_access_token(&lower);

        let earliest = [next_bearer, next_form, next_json]
            .into_iter()
            .flatten()
            .min_by_key(|(idx, _)| *idx);

        let Some((idx, marker)) = earliest else {
            out.push_str(rest);
            break;
        };

        out.push_str(&rest[..idx]);
        let after_marker = &rest[idx + marker.len()..];
        out.push_str(&rest[idx..idx + marker.len()]);

        if marker == "access_token=" {
            let len = after_marker
                .bytes()
                .take_while(|b| !matches!(b, b'&' | b' ' | b'\r' | b'\n' | b'"' | b'\''))
                .count();
            out.push_str("[REDACTED]");
            rest = &after_marker[len..];
        } else if marker == "bearer " {
            let len = after_marker
                .bytes()
                .take_while(|b| !matches!(b, b' ' | b'\r' | b'\n' | b'"' | b'\'' | b',' | b';'))
                .count();
            if len > 0 {
                out.push_str("[REDACTED]");
                rest = &after_marker[len..];
            } else {
                rest = after_marker;
            }
        } else {
            // JSON `"access_token": "..."`
            let trimmed_ws = after_marker.trim_start_matches([' ', '\t']);
            let ws_len = after_marker.len() - trimmed_ws.len();
            out.push_str(&after_marker[..ws_len]);
            if let Some(after_quote) = trimmed_ws.strip_prefix('"') {
                out.push('"');
                let val_len = after_quote.find('"').unwrap_or(after_quote.len());
                out.push_str("[REDACTED]");
                rest = &after_quote[val_len..];
            } else {
                rest = trimmed_ws;
            }
        }
    }
    out
}

fn find_json_access_token(lower: &str) -> Option<(usize, &'static str)> {
    const KEY: &str = "\"access_token\"";
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find(KEY) {
        let start = search_from + rel;
        let after_key = &lower[start + KEY.len()..];
        let trimmed = after_key.trim_start_matches([' ', '\t']);
        if let Some(after_colon) = trimmed.strip_prefix(':') {
            let consumed = KEY.len() + (after_key.len() - after_colon.len());
            // Match exact slice length dynamically below via caller offset? Use fixed slice marker.
            let _ = consumed;
            let end_of_colon = after_key.len() - after_colon.len();
            let marker = &lower[start..start + KEY.len() + end_of_colon];
            // Leak-free static return not possible for variable whitespace; handle standard cases
            // or normalize via exact prefix length in `scrub_bearer_and_access_token`!
            if marker == "\"access_token\":" {
                return Some((start, "\"access_token\":"));
            }
            if marker == "\"access_token\" :" {
                return Some((start, "\"access_token\" :"));
            }
            return Some((start, "\"access_token\":"));
        }
        search_from = start + KEY.len();
    }
    None
}

fn scrub_url_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_pos) = rest.find("://") {
        let prefix_end = scheme_pos + 3;
        out.push_str(&rest[..prefix_end]);
        let after_scheme = &rest[prefix_end..];
        let authority_end = after_scheme
            .find(['/', '?', '#', ' ', '\r', '\n', '"', '\''])
            .unwrap_or(after_scheme.len());
        let authority = &after_scheme[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            out.push_str("[REDACTED]@");
            out.push_str(&authority[at_pos + 1..]);
        } else {
            out.push_str(authority);
        }
        rest = &after_scheme[authority_end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_string_never_reveals_its_value_in_debug_or_display() {
        let raw = format!("{}example123456789012345678", "ghp_");
        let secret = SecretString::new(&raw);
        assert_eq!(format!("{secret}"), "[REDACTED]");
        assert_eq!(format!("{secret:?}"), "\"[REDACTED]\"");
        assert!(!format!("{secret:?}").contains("example1234"));
        assert_eq!(secret.expose(), raw);
    }

    #[test]
    fn scrub_secrets_masks_token_shapes_bearer_access_token_and_userinfo() {
        let fake_pat = format!("{}{}", "ghp_", "0123456789abcdef0123456789");
        let fake_oauth = format!("{}{}", "gho_", "fedcba9876543210fedcba9876");
        let input = format!(
            "error with {fake_pat}, Bearer top_secret_value, {{\"access_token\": \"{fake_oauth}\"}}, \
             https://x-access-token:secret@github.com/org/repo?access_token=abc123"
        );
        let scrubbed = scrub_secrets(&input);
        assert!(
            !scrubbed.contains("0123456789abcdef"),
            "the token is still in the output"
        );
        assert!(
            !scrubbed.contains("top_secret_value"),
            "the bearer token is still in the output"
        );
        assert!(
            !scrubbed.contains("fedcba9876543210"),
            "the access token is still in the output"
        );
        assert!(
            !scrubbed.contains("x-access-token:secret"),
            "the user info is still in the output"
        );
        assert!(
            !scrubbed.contains("abc123"),
            "the query secret is still in the output"
        );
        assert!(
            scrubbed.contains("ghp_"),
            "the token prefix was removed too"
        );
    }

    #[test]
    fn scrub_secrets_masks_device_flow_codes_in_json_escaped_json_and_forms() {
        let json = r#"{"device_code":"3584d83530557fdd1f46af8289938c8ef79f9dc5","user_code":"WDJB-MJHT","interval":5}"#;
        let escaped = r#"{\"device_code\": \"abc123\",\"x\":1}"#;
        let form = "client_id=x&device_code=abc123&grant_type=y";
        for (input, secrets) in [
            (json, ["3584d835", "WDJB-MJHT"]),
            (escaped, ["abc123", "abc123"]),
            (form, ["abc123", "abc123"]),
        ] {
            let scrubbed = scrub_secrets(input);
            for secret in secrets {
                assert!(
                    !scrubbed.contains(secret),
                    "a device-flow code is still in the output"
                );
            }
            assert!(
                scrubbed.contains("[REDACTED]"),
                "the redaction marker is missing"
            );
            assert!(
                scrub_secrets(&scrubbed) == scrubbed,
                "scrubbing is idempotent"
            );
        }
        assert!(scrub_secrets(json).contains(r#""interval":5"#));
    }
}

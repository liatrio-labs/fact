use super::*;

const BODY: &str = "Review the pull request against the spec.\n";

fn comment(json: &str, before: &str) -> String {
    format!("{before}\n```json\n{json}\n```")
}

#[test]
fn the_digest_is_stable_and_ignores_surrounding_whitespace() {
    assert_eq!(
        prompt_digest(BODY),
        prompt_digest("\n  Review the pull request against the spec.  \n\n")
    );
    assert_ne!(
        prompt_digest(BODY),
        prompt_digest("Review the pull request.")
    );
    assert!(prompt_digest(BODY).starts_with("sha256:"));
    assert_eq!(prompt_digest(BODY).len(), "sha256:".len() + 64);
}

#[test]
fn the_printed_settings_are_a_snapshot() {
    let printed = settings("acme-web", "reviewer", "acme/web", BODY);
    assert_eq!(printed.trigger, "Issue label changed: fact:run:reviewer");
    assert!(
        printed
            .prompt
            .contains(&format!("{DIGEST_PREFIX}{}", &printed.digest[7..]))
    );
    insta::assert_snapshot!(render_settings(&printed));
}

#[test]
fn the_digest_comes_from_the_block_or_from_the_line() {
    let digest = prompt_digest(BODY);
    let in_block = comment(
        &format!(r#"{{"outcome":"done","prompt_digest":"{digest}"}}"#),
        "Reviewed.",
    );
    assert_eq!(
        parse_result_comment(&in_block)
            .expect("parses")
            .digest
            .as_deref(),
        Some(digest.as_str())
    );

    let on_line = comment(
        r#"{"outcome":"done"}"#,
        &format!("Reviewed.\n{DIGEST_PREFIX}{}", &digest[7..]),
    );
    let parsed = parse_result_comment(&on_line).expect("parses");
    assert_eq!(parsed.digest.as_deref(), Some(digest.as_str()));
    assert_eq!(parsed.document.outcome, "done");

    let neither = comment(r#"{"outcome":"done"}"#, "Reviewed.");
    assert_eq!(parse_result_comment(&neither).expect("parses").digest, None);
}

#[test]
fn a_comment_without_a_result_or_with_a_bad_one_is_refused() {
    assert!(matches!(
        parse_result_comment("Looks fine to me."),
        Err(CommentError::Result(ResultError::Missing))
    ));
    assert!(matches!(
        parse_result_comment("```json\n{\"summary\":\"no outcome\"}\n```"),
        Err(CommentError::Document(_))
    ));
}

#[test]
fn a_stale_or_missing_digest_fails_with_the_stale_reason() {
    let expected = prompt_digest(BODY);
    assert_eq!(check_digest("reviewer", &expected, Some(&expected)), Ok(()));

    let other = prompt_digest("an older prompt");
    let stale = check_digest("reviewer", &expected, Some(&other)).expect_err("stale");
    assert_eq!(stale.reason(), "automation-stale");
    assert!(
        stale
            .to_string()
            .starts_with("automation-stale: the automation for `reviewer`")
    );
    assert!(stale.to_string().contains("fact apply"));

    let missing = check_digest("reviewer", &expected, None).expect_err("missing");
    assert!(missing.detail.contains("did not echo"));
}

#[test]
fn the_capability_table_follows_the_spec() {
    let table = capabilities();
    for (capability, level) in [
        (Capability::Provision, CapabilityLevel::Manual),
        (Capability::DriftRead, CapabilityLevel::Emulated),
        (Capability::Dispatch, CapabilityLevel::Emulated),
        (Capability::DispatchIdempotent, CapabilityLevel::Emulated),
        (Capability::Status, CapabilityLevel::Emulated),
        (Capability::Cancel, CapabilityLevel::Emulated),
        (Capability::LimitsTimeout, CapabilityLevel::Emulated),
        (Capability::OutputsProposed, CapabilityLevel::Unsupported),
        (Capability::LimitsMaxTurns, CapabilityLevel::Unsupported),
        (Capability::LimitsBudget, CapabilityLevel::Unsupported),
    ] {
        assert_eq!(table.level(capability), level, "{capability:?}");
    }
}

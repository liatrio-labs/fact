use super::*;

#[test]
fn the_agent_id_is_a_version_5_uuid_of_the_repository_and_key() {
    assert_eq!(
        agent_id("https://github.com/acme/web", "7:coder:1"),
        "bc-dc42ed84-22b4-58cc-95d3-f6f2128d282f"
    );
}

#[test]
fn another_attempt_or_repository_is_another_agent() {
    let first = agent_id("https://github.com/acme/web", "7:coder:1");
    assert_ne!(first, agent_id("https://github.com/acme/web", "7:coder:2"));
    assert_ne!(first, agent_id("https://github.com/acme/api", "7:coder:1"));
}

#[test]
fn the_result_is_the_fenced_block_at_the_end() {
    let message = "Done.\n\n```json\n{\"outcome\":\"done\",\"summary\":\"ok\"}\n```\n";
    let found = extract_result(message).expect("a result");
    assert_eq!(found["outcome"], "done");
}

#[test]
fn a_block_without_an_info_string_counts() {
    let found = extract_result("Done.\n```\n{\"a\":1}\n```").expect("a result");
    assert_eq!(found["a"], 1);
}

#[test]
fn only_the_last_block_counts() {
    let message = "```json\n{\"a\":1}\n```\nthen\n```json\n{\"a\":2}\n```";
    assert_eq!(extract_result(message).expect("a result")["a"], 2);
}

#[test]
fn text_after_the_block_means_there_is_no_result() {
    let message = "```json\n{\"a\":1}\n```\nHope that helps!";
    assert_eq!(extract_result(message), Err(ResultError::Missing));
}

#[test]
fn a_message_without_a_block_has_no_result() {
    assert_eq!(extract_result("All done."), Err(ResultError::Missing));
    assert_eq!(extract_result(""), Err(ResultError::Missing));
}

#[test]
fn a_block_that_is_not_json_says_so() {
    let error = extract_result("```json\n{oops\n```").expect_err("invalid");
    assert!(matches!(error, ResultError::Invalid(_)), "{error:?}");
}

#[test]
fn the_instructions_carry_the_schema_and_ask_for_the_last_block() {
    let text = result_instructions(&json!({ "type": "object" }));
    assert!(text.contains("\"type\": \"object\""));
    assert!(text.contains("end your last message"));
}

#[test]
fn run_states_map_to_the_status_of_the_stage() {
    let of = |status: &str, result: &str| status_of(&json!({ "status": status, "result": result }));
    assert_eq!(of("CREATING", ""), RunStatus::Active);
    assert_eq!(of("RUNNING", ""), RunStatus::Active);
    assert_eq!(of("WAITING_FOR_BACKGROUND_WORK", ""), RunStatus::Active);
    assert_eq!(of("FINISHED", "ok"), RunStatus::Finished);
    assert_eq!(of("CANCELLED", ""), RunStatus::Cancelled);
    assert_eq!(
        of("ERROR", "clone failed"),
        RunStatus::Failed("clone failed".to_owned())
    );
    assert_eq!(
        of("ERROR", ""),
        RunStatus::Failed("the run ended with an error".to_owned())
    );
    assert_eq!(
        of("EXPIRED", ""),
        RunStatus::Failed("the run expired".to_owned())
    );
}

#[test]
fn a_failure_reason_does_not_carry_a_token() {
    let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    let shown = reason(
        &json!({ "result": format!("push failed with {token}") }),
        "x",
    );
    assert!(!shown.contains(&token), "{shown}");
}

#[test]
fn the_declared_table_matches_the_spec() {
    let table = capabilities();
    assert_eq!(table.level(Capability::Dispatch), CapabilityLevel::Native);
    assert_eq!(
        table.level(Capability::DispatchIdempotent),
        CapabilityLevel::Native
    );
    assert_eq!(
        table.level(Capability::LimitsTimeout),
        CapabilityLevel::Emulated
    );
    assert_eq!(
        table.level(Capability::LimitsMaxTurns),
        CapabilityLevel::Unsupported
    );
    assert_eq!(
        table.level(Capability::LimitsBudget),
        CapabilityLevel::Unsupported
    );
    assert_eq!(
        table.level(Capability::OutputsProposed),
        CapabilityLevel::Emulated
    );
}

#[test]
fn backticks_inside_a_json_string_do_not_end_the_block() {
    let message =
        "Done.\n```json\n{\n  \"comment\": \"see ```rust\\nfn a() {}\\n``` here\"\n}\n```\n";
    let found = extract_result(message).expect("a result");
    assert_eq!(found["comment"], "see ```rust\nfn a() {}\n``` here");
}

#[test]
fn a_block_that_opens_inline_with_the_json_has_no_result() {
    assert_eq!(
        extract_result("{\"a\":\"```\"}```"),
        Err(ResultError::Missing)
    );
}

#[test]
fn debug_output_keeps_mcp_credentials_out() {
    use std::sync::Arc;
    struct Never;
    impl std::fmt::Debug for Never {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Never")
        }
    }
    impl HttpTransport for Never {
        fn send(
            &self,
            _: HttpRequest,
        ) -> crate::http::BoxFuture<'_, Result<crate::http::HttpResponse, TransportError>> {
            Box::pin(async { Err(TransportError::Timeout) })
        }
    }
    let secret = "very-secret-header-value";
    let client = CursorClient::with_transport(SecretString::new("key"), Arc::new(Never));
    let agents = CursorAgents::new(client, "https://github.com/acme/web")
        .with_mcp_servers(vec![json!({ "headers": { "Authorization": secret } })]);
    assert!(!format!("{agents:?}").contains(secret));
}

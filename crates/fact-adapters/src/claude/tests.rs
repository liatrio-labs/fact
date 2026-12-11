use serde_json::json;

use super::*;

fn tools(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn plan<'a>(tools: &'a [String], schema: &'a Value) -> Plan<'a> {
    Plan {
        model: "claude-sonnet-4-5",
        tools,
        max_turns: Some(60),
        budget_cents: Some(800),
        schema,
        factory_login: "acme-web-factory[bot]",
    }
}

#[test]
fn every_limit_a_file_sets_becomes_a_flag() {
    let schema = json!({ "type": "object" });
    let allowed = tools(&["Read", "Edit", "Bash(git diff:*)"]);
    let made = inputs(&plan(&allowed, &schema)).expect("inputs");
    assert_eq!(
        made.claude_args,
        "--model claude-sonnet-4-5 --allowedTools 'Read,Edit,Bash(git diff:*)' --max-turns 60 \
         --max-budget-usd 8 --json-schema '{\"type\":\"object\"}'"
    );
    assert_eq!(made.allowed_bots, "acme-web-factory[bot]");
}

#[test]
fn a_file_that_sets_nothing_gets_only_the_schema() {
    let schema = json!({});
    let none: Vec<String> = Vec::new();
    let made = inputs(&Plan {
        model: "",
        tools: &none,
        max_turns: None,
        budget_cents: None,
        schema: &schema,
        factory_login: "a[bot]",
    })
    .expect("inputs");
    assert_eq!(made.claude_args, "--json-schema '{}'");
}

#[test]
fn model_inherit_names_no_model() {
    let schema = json!({});
    let none: Vec<String> = Vec::new();
    let made = inputs(&Plan {
        model: "inherit",
        tools: &none,
        max_turns: None,
        budget_cents: None,
        schema: &schema,
        factory_login: "a[bot]",
    })
    .expect("inputs");
    assert_eq!(made.claude_args, "--json-schema '{}'");
}

#[test]
fn a_single_quote_in_the_schema_survives_the_shell_split() {
    let schema = json!({ "description": "it's" });
    let none: Vec<String> = Vec::new();
    let made = inputs(&Plan {
        model: "",
        tools: &none,
        max_turns: None,
        budget_cents: None,
        schema: &schema,
        factory_login: "a[bot]",
    })
    .expect("inputs");
    assert_eq!(
        made.claude_args,
        "--json-schema '{\"description\":\"it'\\''s\"}'"
    );
}

#[test]
fn budgets_print_without_trailing_zeros() {
    assert_eq!(dollars(800), "8");
    assert_eq!(dollars(850), "8.5");
    assert_eq!(dollars(825), "8.25");
    assert_eq!(dollars(5), "0.05");
}

#[test]
fn allowed_bots_never_names_more_than_the_factory() {
    let schema = json!({});
    let none: Vec<String> = Vec::new();
    for login in ["", "  ", "*", "app[bot],*"] {
        let result = inputs(&Plan {
            model: "",
            tools: &none,
            max_turns: None,
            budget_cents: None,
            schema: &schema,
            factory_login: login,
        });
        assert!(result.is_err(), "{login:?} was accepted");
    }
}

#[test]
fn the_table_matches_the_spec() {
    let table = capabilities();
    let level = |capability| table.level(capability);
    assert_eq!(level(Capability::Dispatch), CapabilityLevel::Native);
    assert_eq!(
        level(Capability::DispatchIdempotent),
        CapabilityLevel::Emulated
    );
    assert_eq!(level(Capability::Followup), CapabilityLevel::Emulated);
    assert_eq!(level(Capability::LimitsBudget), CapabilityLevel::Native);
}

#[test]
fn collect_leaves_the_conclusion_and_the_document_for_the_finish_job() {
    let dir = std::env::temp_dir().join(format!("fact-collect-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let result = dir.join("nested");
    collect(&result, "success", "{\"outcome\":\"done\"}").expect("collect");
    assert_eq!(
        std::fs::read_to_string(result.join("conclusion")).expect("conclusion"),
        "success"
    );
    assert_eq!(
        std::fs::read_to_string(result.join("result.json")).expect("result"),
        "{\"outcome\":\"done\"}"
    );
    collect(&result, "cancelled", "").expect("collect again");
    assert_eq!(
        std::fs::read_to_string(result.join("conclusion")).expect("conclusion"),
        "unknown"
    );
    assert!(!result.join("result.json").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_workflow_run_maps_to_a_run_status() {
    let run =
        |status: &str, conclusion: &str| json!({ "status": status, "conclusion": conclusion });
    assert_eq!(status_of(&run("in_progress", "")), RunStatus::Active);
    assert_eq!(status_of(&run("queued", "")), RunStatus::Active);
    assert_eq!(status_of(&run("completed", "success")), RunStatus::Finished);
    assert_eq!(
        status_of(&run("completed", "cancelled")),
        RunStatus::Cancelled
    );
    assert_eq!(
        status_of(&run("completed", "timed_out")),
        RunStatus::Failed("timed_out".to_owned())
    );
}

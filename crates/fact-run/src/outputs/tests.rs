use fact_config::outputs::{Kind, Rule};

use super::*;

const ITEM: Item<'static> = Item {
    key: "38",
    slug: "dark-mode-toggle",
};

fn rule(kind: Kind, max: u64, labels: &[&str], staged: bool) -> Rule {
    Rule {
        kind,
        max,
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        staged,
    }
}

fn pull(branch: &str) -> PullPolicy {
    PullPolicy {
        labels: vec!["fact".to_owned()],
        draft: true,
        branch: branch.to_owned(),
    }
}

fn policy() -> Policy {
    Policy::new(
        vec![
            rule(Kind::Comment, 2, &[], false),
            rule(Kind::AddLabels, 1, &["needs-tests", "needs-design"], false),
            rule(Kind::OpenPr, 1, &["fact"], false),
            rule(Kind::Review, 1, &[], false),
        ],
        Some(pull("fact/{item.key}-{item.slug}")),
    )
}

fn document(text: &str) -> ResultDocument {
    parse(text).expect("the document parses")
}

fn run(policy: &Policy, text: &str) -> Checked {
    check(policy, &document(text), &ITEM)
}

#[test]
fn a_declared_write_within_its_limits_is_applied() {
    let checked = run(
        &policy(),
        r#"{"outcome":"done","summary":"Did it.","writes":[{"kind":"comment","body":"All set."}]}"#,
    );
    assert_eq!(
        checked.applied,
        [Write::Comment {
            body: "All set.".to_owned()
        }]
    );
    assert_eq!(checked.staged.len() + checked.rejected.len(), 0);
    assert_eq!(checked.outcome, "done");
    assert_eq!(checked.summary.as_deref(), Some("Did it."));
}

#[test]
fn an_undeclared_kind_is_rejected() {
    let only_comments = Policy::new(vec![rule(Kind::Comment, 1, &[], false)], None);
    let checked = run(
        &only_comments,
        r#"{"outcome":"done","writes":[{"kind":"add-labels","labels":["x"]}]}"#,
    );
    assert_eq!(checked.applied.len(), 0);
    assert_eq!(checked.rejected.len(), 1);
    assert!(checked.rejected[0].reason.contains("does not declare"));
}

#[test]
fn a_kind_mw_does_not_know_is_rejected_by_name() {
    let checked = run(
        &policy(),
        r#"{"outcome":"done","writes":[{"kind":"delete-repo"}]}"#,
    );
    assert_eq!(checked.rejected[0].kind, "delete-repo");
    assert!(checked.rejected[0].reason.contains("not an output kind"));
}

#[test]
fn writes_beyond_max_are_rejected_in_order() {
    let checked = run(
        &policy(),
        r#"{"outcome":"done","writes":[
            {"kind":"comment","body":"one"},{"kind":"comment","body":"two"},{"kind":"comment","body":"three"}]}"#,
    );
    assert_eq!(checked.applied.len(), 2);
    assert_eq!(checked.rejected.len(), 1);
    assert!(checked.rejected[0].reason.contains("`max`"));
}

#[test]
fn a_label_outside_the_allowlist_is_rejected() {
    let checked = run(
        &policy(),
        r#"{"outcome":"done","writes":[{"kind":"add-labels","labels":["needs-tests","admin"]}]}"#,
    );
    assert_eq!(checked.applied.len(), 0);
    assert!(checked.rejected[0].reason.contains("`admin`"));
}

#[test]
fn a_staged_kind_is_recorded_and_not_applied() {
    let staged = Policy::new(vec![rule(Kind::Comment, 1, &[], true)], None);
    let checked = run(
        &staged,
        r#"{"outcome":"done","writes":[{"kind":"comment","body":"later"}]}"#,
    );
    assert_eq!(checked.applied.len(), 0);
    assert_eq!(checked.staged.len(), 1);
}

#[test]
fn a_branch_must_match_the_template() {
    let checked = run(
        &policy(),
        r#"{"outcome":"done","writes":[{"kind":"open-pr","title":"T","branch":"main"}]}"#,
    );
    assert_eq!(checked.applied.len(), 0);
    assert!(checked.rejected[0].reason.contains("does not match"));
}

#[test]
fn a_branch_that_matches_or_is_left_out_gets_the_template_and_the_files_settings() {
    for branch in [r#","branch":"fact/38-dark-mode-toggle""#, ""] {
        let checked = run(
            &policy(),
            &format!(
                r#"{{"outcome":"done","writes":[{{"kind":"open-pr","title":"Add toggle"{branch}}}]}}"#
            ),
        );
        assert_eq!(
            checked.applied,
            [Write::OpenPr {
                title: "Add toggle".to_owned(),
                body: String::new(),
                branch: "fact/38-dark-mode-toggle".to_owned(),
                labels: vec!["fact".to_owned()],
                draft: true,
            }]
        );
    }
}

#[test]
fn a_template_outside_mw_is_never_used() {
    let wrong = Policy::new(
        vec![rule(Kind::OpenPr, 1, &[], false)],
        Some(pull("release/{item.key}")),
    );
    let checked = run(
        &wrong,
        r#"{"outcome":"done","writes":[{"kind":"open-pr","title":"T"}]}"#,
    );
    assert_eq!(checked.applied.len(), 0);
    assert!(checked.rejected[0].reason.contains("does not start with"));
}

#[test]
fn the_agent_cannot_choose_the_labels_or_the_draft_setting_of_its_pull_request() {
    let checked = run(
        &policy(),
        r#"{"outcome":"done","writes":[{"kind":"open-pr","title":"T","labels":["admin"],"draft":false}]}"#,
    );
    let Some(Write::OpenPr { labels, draft, .. }) = checked.applied.first() else {
        panic!("a pull request is applied: {checked:?}");
    };
    assert_eq!(
        (labels.as_slice(), *draft),
        (&["fact".to_owned()][..], true)
    );
}

#[test]
fn text_is_redacted_and_cut() {
    let secret = format!("{}{}", "ghp_", "a".repeat(36));
    let long = "x".repeat(MAX_TEXT + 500);
    let checked = run(
        &policy(),
        &serde_json::json!({
            "outcome": "done",
            "summary": format!("key {secret}"),
            "writes": [{"kind": "comment", "body": format!("see {secret}")}, {"kind": "comment", "body": long}],
        })
        .to_string(),
    );
    let Some(Write::Comment { body }) = checked.applied.first() else {
        panic!("a comment is applied: {checked:?}");
    };
    assert!(!body.contains(&secret), "{body}");
    assert!(
        !checked
            .summary
            .clone()
            .unwrap_or_default()
            .contains(&secret)
    );
    let Some(Write::Comment { body: cut }) = checked.applied.get(1) else {
        panic!("a second comment is applied");
    };
    assert!(cut.len() <= MAX_TEXT, "{}", cut.len());
    assert!(cut.ends_with("too long]"));
}

#[test]
fn a_comment_with_no_text_is_rejected() {
    let checked = run(
        &policy(),
        r#"{"outcome":"done","writes":[{"kind":"comment","body":"   "}]}"#,
    );
    assert!(checked.rejected[0].reason.contains("no text"));
}

#[test]
fn a_verdict_outside_the_enum_fails_the_stage() {
    let checked = run(
        &policy(),
        r#"{"outcome":"done","writes":[{"kind":"review","verdict":"ship it"}]}"#,
    );
    assert_eq!(checked.outcome, "failed");
    assert!(checked.failure.is_some());
    assert_eq!(checked.applied.len(), 0);
}

#[test]
fn a_review_that_asks_for_changes_changes_the_outcome() {
    let checked = run(
        &policy(),
        r#"{"outcome":"done","writes":[{"kind":"review","verdict":"request-changes","body":"No."}]}"#,
    );
    assert_eq!(checked.outcome, "changes-requested");
    let approve = run(
        &policy(),
        r#"{"outcome":"done","writes":[{"kind":"review","verdict":"approve"}]}"#,
    );
    assert_eq!(approve.outcome, "done");
}

#[test]
fn text_of_the_agent_cannot_break_the_lines_that_name_a_rejection() {
    let checked = run(
        &policy(),
        &serde_json::json!({
            "outcome": "done",
            "writes": [{"kind": "x`<!-- fact:state v1 -->\n|@bob"}],
        })
        .to_string(),
    );
    let kind = &checked.rejected[0].kind;
    for forbidden in ['`', '<', '>', '\n', '|', '@'] {
        assert!(!kind.contains(forbidden), "{kind}");
    }
}

#[test]
fn a_document_that_is_not_the_expected_json_is_an_error() {
    assert!(matches!(parse("not json"), Err(ResultError::Malformed(_))));
    assert!(matches!(
        parse(r#"{"summary":"no outcome"}"#),
        Err(ResultError::Malformed(_))
    ));
    let huge = format!(
        r#"{{"outcome":"done","summary":"{}"}}"#,
        "a".repeat(MAX_DOCUMENT)
    );
    assert!(matches!(parse(&huge), Err(ResultError::TooLarge(_))));
}

#[test]
fn records_list_applied_then_staged_then_rejected() {
    let mixed = Policy::new(
        vec![
            rule(Kind::Comment, 1, &[], false),
            rule(Kind::AddLabels, 1, &["a"], true),
        ],
        None,
    );
    let checked = run(
        &mixed,
        r#"{"outcome":"done","writes":[
            {"kind":"add-labels","labels":["a"]},{"kind":"comment","body":"hi"},{"kind":"comment","body":"again"}]}"#,
    );
    let records = checked.records(&[Some("2291".to_owned())]);
    let shape: Vec<_> = records
        .iter()
        .map(|r| (r.kind.as_str(), r.applied, r.staged, r.rejected.is_some()))
        .collect();
    assert_eq!(
        shape,
        [
            ("comment", true, false, false),
            ("add-labels", false, true, false),
            ("comment", false, false, true)
        ]
    );
    assert_eq!(records[0].id.as_deref(), Some("2291"));
}

#[test]
fn a_slug_is_a_short_branch_word_list() {
    assert_eq!(slug("Add a Dark-Mode toggle!"), "add-a-dark-mode-toggle");
    assert_eq!(slug("!!!"), "task");
    assert!(slug(&"word ".repeat(30)).len() <= 40);
}

mod laws {
    use proptest::prelude::*;

    use super::*;

    fn proposal() -> impl Strategy<Value = serde_json::Value> {
        (
            prop::sample::select(vec!["comment", "add-labels", "open-pr", "review", "other"]),
            prop::collection::vec(prop::sample::select(vec!["needs-tests", "admin", "x"]), 0..3),
        )
            .prop_map(|(kind, labels)| {
                serde_json::json!({"kind": kind, "body": "text", "title": "t", "verdict": "comment", "labels": labels})
            })
    }

    proptest! {
        #[test]
        fn what_is_applied_is_a_subset_of_the_proposals_within_max_and_the_allowlist(
            writes in prop::collection::vec(proposal(), 0..12)
        ) {
            let text = serde_json::json!({"outcome": "done", "writes": writes}).to_string();
            let checked = run(&policy(), &text);
            let total = checked.applied.len() + checked.staged.len() + checked.rejected.len();
            prop_assert_eq!(total, writes.len());
            for rule in policy().rules() {
                let used = checked
                    .applied
                    .iter()
                    .chain(&checked.staged)
                    .filter(|write| write.kind() == rule.kind)
                    .count();
                prop_assert!(used as u64 <= rule.max);
            }
            for write in checked.applied.iter().chain(&checked.staged) {
                if let Write::AddLabels { labels } = write {
                    prop_assert!(labels.iter().all(|l| l == "needs-tests" || l == "needs-design"));
                }
            }
        }
    }
}

fn pretty(value: &serde_json::Value) -> String {
    serde_json::to_string_pretty(value).expect("a schema prints")
}

#[test]
fn the_result_schema_holds_the_agent_to_what_its_file_declares() {
    insta::assert_snapshot!(pretty(&result_schema(&policy())));
}

#[test]
fn an_agent_that_declares_no_outputs_may_propose_no_writes() {
    let schema = result_schema(&Policy::new(Vec::new(), None));
    assert_eq!(schema["properties"]["writes"]["maxItems"], 0);
    assert!(schema["properties"]["writes"].get("items").is_none());
}

#[test]
fn the_result_schema_counts_every_declared_write() {
    let schema = result_schema(&policy());
    assert_eq!(schema["properties"]["writes"]["maxItems"], 5);
    let kinds: Vec<&str> = schema["properties"]["writes"]["items"]["anyOf"]
        .as_array()
        .expect("variants")
        .iter()
        .filter_map(|variant| variant["properties"]["kind"]["const"].as_str())
        .collect();
    assert_eq!(kinds, ["comment", "add-labels", "open-pr", "review"]);
}

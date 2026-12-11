use proptest::prelude::*;

use super::*;
use crate::record::{Approval, WriteRecord};

const ROWS: [Row<'static>; 3] = [
    Row {
        id: "planner",
        description: "Write a spec with acceptance criteria on the task.",
    },
    Row {
        id: "coder",
        description: "Implement the approved spec and open a draft pull request.",
    },
    Row {
        id: "reviewer",
        description: "Review the pull request against the spec.",
    },
];

fn view() -> View<'static> {
    View {
        rows: &ROWS,
        description: "Implement the approved spec and open a draft pull request.",
        intent: "Turn an approved spec into the smallest change that meets its acceptance criteria.",
    }
}

fn example() -> TaskRecord {
    let mut record = TaskRecord::new("acme-web", "38", "coder");
    record.phase = Some(crate::Phase::Agent);
    let planner = record.stages.entry("planner".to_owned()).or_default();
    planner.outcome = Some("done".to_owned());
    planner.cost_usd = Some(0.41);
    planner.writes.push(WriteRecord {
        kind: "comment".to_owned(),
        id: Some("2291".to_owned()),
        applied: true,
        staged: false,
        rejected: None,
    });
    let coder = record.current_mut();
    coder.approval_before = Some(Approval {
        by: "bob".to_owned(),
        at: "2026-12-02T00:11:40Z".to_owned(),
    });
    coder.run = Some("13800104".to_owned());
    record
}

#[test]
fn the_comment_reads_like_the_spec() {
    insta::assert_snapshot!(render(&example(), &view()));
}

#[test]
fn the_record_comes_back_out_of_the_comment() {
    let record = example();
    assert_eq!(parse(&render(&record, &view())), Ok(Some(record)));
}

#[test]
fn a_comment_without_a_record_has_none() {
    assert_eq!(parse("just a person talking"), Ok(None));
}

#[test]
fn another_version_is_named_not_guessed() {
    let body = "<!-- fact:state v2\n{}\n-->";
    assert_eq!(parse(body), Err(ParseError::Version("v2".to_owned())));
}

#[test]
fn damaged_blocks_are_malformed() {
    for body in [
        "<!-- fact:state v1\n{not json}\n-->",
        "<!-- fact:state v1\n{}",
        "<!-- fact:state v1",
    ] {
        assert!(
            matches!(parse(body), Err(ParseError::Malformed(_))),
            "{body}"
        );
    }
}

#[test]
fn team_text_cannot_open_or_close_the_block() {
    let rows = [Row {
        id: "a|b",
        description: "<!-- fact:state v1\n{} --> | more",
    }];
    let view = View {
        rows: &rows,
        description: "x <!-- fact:state v1",
        intent: "--> <script>",
    };
    let body = render(&TaskRecord::new("f", "1", "a"), &view);
    assert_eq!(body.matches("<!--").count(), 1, "{body}");
    assert_eq!(body.matches("-->").count(), 1, "{body}");
    assert!(parse(&body).is_ok_and(|record| record.is_some()));
}

proptest! {
    #[test]
    fn no_record_text_can_end_the_hidden_block_early(
        summary in "\\PC{0,60}",
        branch in "[a-z<>!\\- ]{0,30}",
    ) {
        let mut record = TaskRecord::new("f", "1", "s");
        let stage = record.current_mut();
        stage.summary = Some(format!("{summary}-->{summary}"));
        stage.branch = Some(branch);
        let body = render(&record, &View { rows: &[], description: "", intent: "" });
        prop_assert_eq!(body.matches("-->").count(), 1);
        prop_assert_eq!(body.matches("<!--").count(), 1);
        prop_assert_eq!(parse(&body), Ok(Some(record)));
    }
}

#[test]
fn the_status_comment_shows_applied_staged_and_rejected_writes() {
    use crate::outputs::{self, Item, Kind, Policy, PullPolicy, Rule};

    let rule = |kind, max, labels: &[&str], staged| Rule {
        kind,
        max,
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        staged,
    };
    let policy = Policy::new(
        vec![
            rule(Kind::Comment, 1, &[], false),
            rule(Kind::AddLabels, 1, &["needs-tests"], true),
            rule(Kind::OpenPr, 1, &["fact"], false),
        ],
        Some(PullPolicy {
            labels: vec!["fact".to_owned()],
            draft: true,
            branch: "fact/{item.key}-{item.slug}".to_owned(),
        }),
    );
    let document = outputs::parse(
        r#"{"outcome":"done","writes":[
            {"kind":"comment","body":"Done."},
            {"kind":"comment","body":"Again."},
            {"kind":"add-labels","labels":["needs-tests"]},
            {"kind":"add-labels","labels":["admin"]},
            {"kind":"open-pr","title":"Add toggle","branch":"main"}]}"#,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let checked = outputs::check(
        &policy,
        &document,
        &Item {
            key: "38",
            slug: "dark-mode",
        },
    );
    let mut record = example();
    record.current_mut().writes = checked.records(&[Some("2291".to_owned())]);
    insta::assert_snapshot!(render(&record, &view()));
}

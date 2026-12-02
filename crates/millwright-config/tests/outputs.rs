//! The decision on proposed writes: applied writes are a subset of the proposals, within `max`,
//! and their labels are in the allowlist.

use millwright_config::outputs::{Decision, Kind, Proposal, Reason, Rule, decide};
use proptest::prelude::*;

const KINDS: [Kind; 4] = [Kind::Comment, Kind::OpenPr, Kind::Review, Kind::AddLabels];

fn kind() -> impl Strategy<Value = Kind> {
    (0usize..KINDS.len()).prop_map(|index| KINDS[index])
}

fn label() -> impl Strategy<Value = String> {
    "[a-d]"
}

fn rules() -> impl Strategy<Value = Vec<Rule>> {
    prop::collection::vec(
        (
            prop::option::of(1u64..=10),
            prop::collection::vec(label(), 0..3),
            any::<bool>(),
        ),
        KINDS.len(),
    )
    .prop_map(|per_kind| {
        per_kind
            .into_iter()
            .zip(KINDS)
            .filter_map(|((max, labels, staged), kind)| {
                max.map(|max| Rule {
                    kind,
                    max,
                    labels,
                    staged,
                })
            })
            .collect()
    })
}

fn proposals() -> impl Strategy<Value = Vec<Proposal>> {
    prop::collection::vec(
        (kind(), prop::collection::vec(label(), 0..3))
            .prop_map(|(kind, labels)| Proposal { kind, labels }),
        0..12,
    )
}

fn rule_for(rules: &[Rule], kind: Kind) -> Option<&Rule> {
    rules.iter().find(|rule| rule.kind == kind)
}

proptest! {
    #[test]
    fn applied_writes_are_a_subset_of_the_proposals(rules in rules(), proposals in proposals()) {
        let decisions = decide(&rules, &proposals);
        prop_assert_eq!(decisions.len(), proposals.len());

        let mut remaining = proposals.clone();
        for (proposal, decision) in proposals.iter().zip(&decisions) {
            if *decision == Decision::Apply {
                let at = remaining.iter().position(|other| other == proposal);
                prop_assert!(at.is_some(), "applied a write that was not proposed");
                remaining.remove(at.expect("checked above"));
            }
        }
    }

    #[test]
    fn writes_stay_within_max_and_declared_kinds(rules in rules(), proposals in proposals()) {
        let decisions = decide(&rules, &proposals);
        for rule in &rules {
            let counted = proposals
                .iter()
                .zip(&decisions)
                .filter(|(proposal, decision)| {
                    proposal.kind == rule.kind && !matches!(decision, Decision::Reject(_))
                })
                .count();
            prop_assert!(
                u64::try_from(counted).unwrap_or(u64::MAX) <= rule.max,
                "{:?} has {counted} accepted writes, over max {}",
                rule.kind,
                rule.max
            );
        }
        for (proposal, decision) in proposals.iter().zip(&decisions) {
            if rule_for(&rules, proposal.kind).is_none() {
                prop_assert_eq!(decision, &Decision::Reject(Reason::Undeclared));
            }
        }
    }

    #[test]
    fn applied_labels_are_in_the_allowlist(rules in rules(), proposals in proposals()) {
        let decisions = decide(&rules, &proposals);
        for (proposal, decision) in proposals.iter().zip(&decisions) {
            if matches!(decision, Decision::Apply | Decision::Stage) {
                let rule = rule_for(&rules, proposal.kind).expect("an accepted write has a rule");
                for label in &proposal.labels {
                    prop_assert!(rule.labels.contains(label), "{label} is not in the allowlist");
                }
            }
        }
    }
}

fn rule(kind: Kind, max: u64, labels: &[&str], staged: bool) -> Rule {
    Rule {
        kind,
        max,
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        staged,
    }
}

fn write(kind: Kind, labels: &[&str]) -> Proposal {
    Proposal {
        kind,
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
    }
}

#[test]
fn proposals_beyond_max_are_rejected_in_order() {
    let rules = [rule(Kind::Comment, 2, &[], false)];
    let proposals = [
        write(Kind::Comment, &[]),
        write(Kind::Comment, &[]),
        write(Kind::Comment, &[]),
    ];
    assert_eq!(
        decide(&rules, &proposals),
        [
            Decision::Apply,
            Decision::Apply,
            Decision::Reject(Reason::OverMax)
        ]
    );
}

#[test]
fn a_staged_write_counts_toward_max() {
    let rules = [rule(Kind::Review, 1, &[], true)];
    let proposals = [write(Kind::Review, &[]), write(Kind::Review, &[])];
    assert_eq!(
        decide(&rules, &proposals),
        [Decision::Stage, Decision::Reject(Reason::OverMax)]
    );
}

#[test]
fn an_undeclared_kind_is_rejected() {
    let rules = [rule(Kind::Comment, 1, &[], false)];
    assert_eq!(
        decide(&rules, &[write(Kind::OpenPr, &[])]),
        [Decision::Reject(Reason::Undeclared)]
    );
}

#[test]
fn a_label_outside_the_allowlist_rejects_only_that_write() {
    let rules = [rule(Kind::AddLabels, 2, &["needs-design"], false)];
    let proposals = [
        write(Kind::AddLabels, &["needs-design", "wip"]),
        write(Kind::AddLabels, &["needs-design"]),
    ];
    assert_eq!(
        decide(&rules, &proposals),
        [
            Decision::Reject(Reason::LabelNotAllowed("wip".to_owned())),
            Decision::Apply
        ]
    );
}

#[test]
fn a_rejected_write_does_not_use_up_max() {
    let rules = [rule(Kind::AddLabels, 1, &["a"], false)];
    let proposals = [
        write(Kind::AddLabels, &["b"]),
        write(Kind::AddLabels, &["a"]),
    ];
    assert_eq!(
        decide(&rules, &proposals),
        [
            Decision::Reject(Reason::LabelNotAllowed("b".to_owned())),
            Decision::Apply
        ]
    );
}

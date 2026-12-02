//! The apply engine against a stateful fake of GitHub: it is idempotent, it survives being
//! stopped after any write, and two applies that race keep both sets of inventory entries.

#![expect(
    clippy::expect_used,
    reason = "clippy.toml exempts #[test] functions only; these are helpers of tests"
)]

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::{Method, ZeroJitter, block_on};
use millwright_adapters::plan::apply::{self, ApplyError, Context, Outcome, Step, StepReport};
use millwright_adapters::plan::inventory::{self, Stored};
use millwright_adapters::plan::labels::{self, Purpose, Wanted};
use millwright_adapters::plan::{
    Action, InventoryEntry, Ownership, Plan, compute, digest, read_labels,
};
use millwright_adapters::secret::SecretString;
use millwright_testkit::SyncClock;
use millwright_testkit::github::FakeGitHub;

const OWNER: &str = "acme";
const REPO: &str = "web";

fn client(fake: &FakeGitHub) -> GitHubClient {
    let clock = Arc::new(SyncClock::new(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_796_172_012),
    ));
    GitHubClient::with_transport(
        SecretString::new("fake-token-value"),
        Arc::new(fake.clone()),
    )
    .with_clock(clock.clone())
    .with_sleeper(clock)
    .with_jitter(Arc::new(ZeroJitter))
}

fn want(name: &str, purpose: Purpose) -> Wanted {
    Wanted {
        name: name.to_owned(),
        purpose,
        why: vec!["test".to_owned()],
    }
}

fn factory_labels() -> Vec<Wanted> {
    vec![
        want("factory", Purpose::Intake),
        want("mw:stage:planner", Purpose::Stage("planner".to_owned())),
        want("mw:stage:coder", Purpose::Stage("coder".to_owned())),
        want("mw:running", Purpose::Status("running".to_owned())),
    ]
}

struct Read {
    plan: Plan,
    steps: Vec<Step>,
    entries: Vec<InventoryEntry>,
}

fn read(client: &GitHubClient, wanted: &[Wanted], adopt: &[&str]) -> Read {
    let found = block_on(read_labels(client, OWNER, REPO))
        .expect("runtime")
        .expect("labels");
    let inventory = block_on(inventory::read(client, OWNER, REPO))
        .expect("runtime")
        .expect("inventory");
    let entries = inventory
        .map(|inventory| inventory.entries)
        .unwrap_or_default();
    let desired = labels::desired(wanted);
    let plan = compute(&desired, &labels::found(&found), &entries);
    let steps = plan
        .changes
        .iter()
        .map(|change| Step {
            want: desired
                .iter()
                .find(|want| want.address.key() == change.address.key())
                .cloned(),
            adopt: adopt.iter().any(|pattern| change.address.matches(pattern)),
            id: found
                .iter()
                .find(|label| label.name == change.address.name())
                .and_then(|label| label.node_id.clone()),
            change: change.clone(),
        })
        .collect();
    Read {
        plan,
        steps,
        entries,
    }
}

type Applied = Result<Vec<StepReport>, (ApplyError, Vec<StepReport>)>;

fn converge(fake: &FakeGitHub, wanted: &[Wanted], adopt: &[&str]) -> Applied {
    let client = client(fake);
    let before = read(&client, wanted, adopt);
    let context = Context {
        owner: OWNER,
        repo: REPO,
        factory: "acme-web",
        by: "alice",
        apply_id: "ap_test0001",
        mw_version: "0.0.0-test",
    };
    let now = || "2026-12-02T00:40:12Z".to_owned();
    block_on(apply::run(
        &client,
        &context,
        &before.steps,
        &before.entries,
        &now,
        &mut |_| {},
    ))
    .expect("runtime")
}

fn plan_now(fake: &FakeGitHub, wanted: &[Wanted]) -> Plan {
    read(&client(fake), wanted, &[]).plan
}

fn end_state(fake: &FakeGitHub) -> (Vec<(String, String, String)>, Vec<String>) {
    let mut labels: Vec<_> = fake
        .labels()
        .into_iter()
        .map(|label| (label.name, label.color, label.description))
        .collect();
    labels.sort();
    let inventory = fake.inventory_text().expect("an inventory");
    let stored = Stored::from_text(&inventory).expect("a valid inventory");
    assert!(
        stored.journal().is_none(),
        "the journal is cleared: {inventory}"
    );
    let mut entries: Vec<String> = stored
        .inventory()
        .entries
        .iter()
        .map(|entry| {
            format!(
                "{} {:?} {:?} {:?}",
                entry.address, entry.ownership, entry.id, entry.digest
            )
        })
        .collect();
    entries.sort();
    (labels, entries)
}

#[test]
fn applying_twice_leaves_nothing_to_do() {
    let fake = FakeGitHub::new(OWNER, REPO);
    let wanted = factory_labels();
    let first = converge(&fake, &wanted, &[]).expect("the first apply works");
    assert_eq!(first.len(), 4, "{first:?}");
    assert!(
        first
            .iter()
            .all(|report| matches!(report.outcome, Outcome::Done(_)))
    );
    assert!(!plan_now(&fake, &wanted).has_changes());
    let second = converge(&fake, &wanted, &[]).expect("the second apply works");
    assert!(second.is_empty(), "{second:?}");
    let (labels, entries) = end_state(&fake);
    assert_eq!(labels.len(), 4);
    assert_eq!(entries.len(), 4, "{entries:?}");
    assert!(
        entries.iter().all(|entry| entry.contains("Owned")),
        "{entries:?}"
    );
}

#[test]
fn every_inventory_commit_is_a_fast_forward_of_the_one_before() {
    let fake = FakeGitHub::new(OWNER, REPO);
    converge(&fake, &factory_labels(), &[]).expect("applies");
    assert!(fake.inventory_commits() >= 4);
}

#[test]
fn stopping_after_any_write_and_running_again_reaches_the_same_end_state() {
    let wanted = factory_labels();
    let clean = FakeGitHub::new(OWNER, REPO);
    converge(&clean, &wanted, &[]).expect("a clean apply works");
    let writes = clean.writes();
    let expected = end_state(&clean);
    assert!(writes >= 8, "{writes}");

    for stop in 0..writes {
        let fake = FakeGitHub::new(OWNER, REPO);
        fake.fail_writes_from(Some(stop));
        let stopped = converge(&fake, &wanted, &[]);
        assert!(
            stopped.is_err(),
            "stopping at write {stop} should fail the apply"
        );
        fake.fail_writes_from(None);
        converge(&fake, &wanted, &[])
            .unwrap_or_else(|(error, _)| panic!("write {stop}: running again failed: {error}"));
        assert!(
            !plan_now(&fake, &wanted).has_changes(),
            "write {stop}: a plan after the second apply is not empty"
        );
        assert_eq!(end_state(&fake), expected, "write {stop}");
    }
}

#[test]
fn a_journal_is_left_behind_when_apply_stops_and_cleared_when_it_finishes() {
    let fake = FakeGitHub::new(OWNER, REPO);
    fake.fail_writes_from(Some(5));
    assert!(converge(&fake, &factory_labels(), &[]).is_err());
    let text = fake.inventory_text().expect("an inventory");
    let journal = Stored::from_text(&text)
        .expect("valid")
        .journal()
        .expect("the journal is still there");
    assert_eq!(journal.apply_id, "ap_test0001");
    assert_eq!(journal.by, "alice");
    assert_eq!(journal.planned.len(), 4);
    assert!(journal.done.len() < 4, "{journal:?}");
    fake.fail_writes_from(None);
    converge(&fake, &factory_labels(), &[]).expect("finishes");
    assert!(
        Stored::from_text(&fake.inventory_text().expect("an inventory"))
            .expect("valid")
            .journal()
            .is_none()
    );
}

fn entry(name: &str) -> InventoryEntry {
    InventoryEntry {
        address: labels::address(name),
        ownership: Ownership::Owned,
        id: Some(format!("LA_{name}")),
        digest: Some(digest(&std::collections::BTreeMap::new())),
    }
}

#[test]
fn two_applies_that_race_keep_both_sets_of_entries() {
    let fake = FakeGitHub::new(OWNER, REPO);
    let wanted = factory_labels();
    fake.before_request(Method::Patch, "/git/refs/", 0, |other| {
        other.put_label(
            "from-b",
            "ededed",
            "Made by the other apply (managed by millwright)",
        );
        let mut stored =
            Stored::from_text(&other.inventory_text().expect("an inventory")).expect("valid");
        stored.upsert(&entry("from-b"));
        other.put_inventory(&stored.to_text());
    });
    converge(&fake, &wanted, &[]).expect("the apply that lost the race finishes");
    let stored = Stored::from_text(&fake.inventory_text().expect("an inventory")).expect("valid");
    let names: Vec<String> = stored
        .inventory()
        .entries
        .iter()
        .map(|entry| entry.address.name().to_owned())
        .collect();
    for expected in [
        "factory",
        "mw:stage:planner",
        "mw:stage:coder",
        "mw:running",
        "from-b",
    ] {
        assert!(
            names.iter().any(|name| name == expected),
            "{expected} in {names:?}"
        );
    }
    assert!(stored.journal().is_none());
}

#[test]
fn a_label_that_exists_without_the_marker_is_not_taken_without_adopt() {
    let fake = FakeGitHub::new(OWNER, REPO);
    fake.put_label("factory", "ededed", "Issues for the factory");
    let wanted = vec![want("factory", Purpose::Intake)];
    let reports = converge(&fake, &wanted, &[]).expect("applies");
    assert_eq!(reports.len(), 1);
    assert!(
        matches!(reports[0].outcome, Outcome::Skipped(_)),
        "{reports:?}"
    );
    assert_eq!(fake.writes(), 0, "nothing was written");
    assert_eq!(fake.labels()[0].description, "Issues for the factory");
}

#[test]
fn adopting_adds_the_marker_and_records_adopted() {
    let fake = FakeGitHub::new(OWNER, REPO);
    fake.put_label("factory", "ededed", "Issues for the factory");
    let wanted = vec![want("factory", Purpose::Intake)];
    converge(&fake, &wanted, &["label.factory"]).expect("applies");
    assert!(fake.labels()[0].description.ends_with(labels::MARKER));
    let (_, entries) = end_state(&fake);
    assert_eq!(entries.len(), 1);
    assert!(entries[0].contains("Adopted"), "{entries:?}");
    assert!(!plan_now(&fake, &wanted).has_changes());
}

#[test]
fn a_create_that_finds_its_own_label_made_by_another_apply_succeeds() {
    let fake = FakeGitHub::new(OWNER, REPO);
    fake.before_request(Method::Post, "/labels", 0, |other| {
        other.put_label(
            "mw:running",
            "000000",
            "A stage is running (managed by millwright)",
        );
    });
    converge(
        &fake,
        &[want("mw:running", Purpose::Status("running".to_owned()))],
        &[],
    )
    .expect("applies");
    let labels = fake.labels();
    assert_eq!(labels.len(), 1);
    assert_ne!(labels[0].color, "000000", "made to match the files");
}

#[test]
fn a_create_that_finds_a_label_mw_did_not_make_stops_and_changes_nothing() {
    let fake = FakeGitHub::new(OWNER, REPO);
    fake.before_request(Method::Post, "/labels", 0, |other| {
        other.put_label("mw:running", "000000", "Mine");
    });
    let outcome = converge(
        &fake,
        &[want("mw:running", Purpose::Status("running".to_owned()))],
        &[],
    );
    assert!(
        matches!(outcome, Err((ApplyError::NotOwned(_), _))),
        "{outcome:?}"
    );
    assert_eq!(fake.labels()[0].description, "Mine");
}

#[test]
fn a_label_no_file_wants_is_deleted_when_owned_and_kept_when_adopted() {
    let fake = FakeGitHub::new(OWNER, REPO);
    fake.put_label("legacy", "ededed", "Old");
    let first = vec![
        want("mw:running", Purpose::Status("running".to_owned())),
        want("legacy", Purpose::Intake),
    ];
    converge(&fake, &first, &["label.legacy"]).expect("applies");
    let reports = converge(&fake, &[], &[]).expect("removes");
    let actions: Vec<Action> = reports.iter().map(|report| report.action).collect();
    assert!(
        actions.contains(&Action::Delete) && actions.contains(&Action::Release),
        "{actions:?}"
    );
    let names: Vec<String> = fake.labels().into_iter().map(|label| label.name).collect();
    assert_eq!(names, ["legacy"], "the adopted label stays on GitHub");
    let kept = &fake.labels()[0];
    assert!(
        !kept.description.contains("managed by millwright"),
        "released without mw's marker: {}",
        kept.description
    );
    let again = plan_now(&fake, &[want("legacy", Purpose::Intake)]);
    let again: Vec<Action> = again.changes.iter().map(|change| change.action).collect();
    assert_eq!(
        again,
        [Action::Adopt],
        "wanting it again asks to adopt it, not to reclaim it"
    );
    let stored = Stored::from_text(&fake.inventory_text().expect("an inventory")).expect("valid");
    assert_eq!(stored.inventory().entries.len(), 0);
}

#[test]
fn a_label_changed_outside_mw_is_restored() {
    let fake = FakeGitHub::new(OWNER, REPO);
    let wanted = vec![want("mw:running", Purpose::Status("running".to_owned()))];
    converge(&fake, &wanted, &[]).expect("applies");
    fake.put_label("mw:running", "111111", "Edited by hand");
    let plan = plan_now(&fake, &wanted);
    assert!(
        plan.changes
            .iter()
            .all(millwright_adapters::plan::Change::is_drift),
        "{plan:?}"
    );
    converge(&fake, &wanted, &[]).expect("restores");
    assert!(!plan_now(&fake, &wanted).has_changes());
    fake.remove_label("mw:running");
    converge(&fake, &wanted, &[]).expect("recreates");
    assert!(!plan_now(&fake, &wanted).has_changes());
}

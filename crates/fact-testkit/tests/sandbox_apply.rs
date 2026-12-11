//! The apply engine against a real sandbox repository. It is gated: it is ignored unless run with
//! `--ignored`, and it skips itself unless `FACT_SANDBOX_REPO` (`owner/name`) and
//! `FACT_SANDBOX_TOKEN` are set. Use a throwaway repository, such as `liatrio-labs/fact-sandbox-<id>`.
//!
//! It checks the same things as `apply_engine.rs`: apply twice leaves an empty plan, an apply
//! that stopped early resumes, and two applies at once keep both sets of inventory entries.

#![expect(
    clippy::expect_used,
    reason = "clippy.toml exempts #[test] functions only; these are helpers of tests"
)]

use std::thread;

use fact_adapters::github::GitHubClient;
use fact_adapters::http::{Method, block_on};
use fact_adapters::plan::apply::{self, Context, Step};
use fact_adapters::plan::inventory;
use fact_adapters::plan::labels::{self, Purpose, Wanted};
use fact_adapters::plan::{InventoryEntry, Plan, compute, read_labels};
use fact_adapters::secret::SecretString;

struct Sandbox {
    owner: String,
    repo: String,
    token: String,
}

fn sandbox() -> Option<Sandbox> {
    let full = std::env::var("FACT_SANDBOX_REPO").ok()?;
    let token = std::env::var("FACT_SANDBOX_TOKEN").ok()?;
    let (owner, repo) = full.split_once('/')?;
    Some(Sandbox {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        token,
    })
}

fn client(sandbox: &Sandbox) -> GitHubClient {
    GitHubClient::new(SecretString::new(&sandbox.token)).expect("a client")
}

fn wanted(run: &str, names: &[&str]) -> Vec<Wanted> {
    names
        .iter()
        .map(|name| Wanted {
            name: format!("fact-sandbox-{run}-{name}"),
            purpose: Purpose::Stage((*name).to_owned()),
            why: vec!["sandbox".to_owned()],
        })
        .collect()
}

struct Read {
    plan: Plan,
    steps: Vec<Step>,
    entries: Vec<InventoryEntry>,
}

fn read(sandbox: &Sandbox, client: &GitHubClient, wanted: &[Wanted]) -> Read {
    let found = block_on(read_labels(client, &sandbox.owner, &sandbox.repo))
        .expect("runtime")
        .expect("labels");
    let entries = block_on(inventory::read(client, &sandbox.owner, &sandbox.repo))
        .expect("runtime")
        .expect("inventory")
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
            adopt: false,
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

fn converge(sandbox: &Sandbox, wanted: &[Wanted], limit: Option<usize>) {
    let client = client(sandbox);
    let before = read(sandbox, &client, wanted);
    let steps = &before.steps[..limit.map_or(before.steps.len(), |n| n.min(before.steps.len()))];
    let context = Context {
        owner: &sandbox.owner,
        repo: &sandbox.repo,
        factory: "sandbox",
        by: "fact-sandbox",
        apply_id: "ap_sandbox",
        fact_version: env!("CARGO_PKG_VERSION"),
    };
    let now = || "2026-12-02T00:40:12Z".to_owned();
    block_on(apply::run(
        &client,
        &context,
        steps,
        &before.entries,
        &now,
        &mut |_| {},
    ))
    .expect("runtime")
    .map_err(|(error, _)| error)
    .expect("the apply finishes");
}

fn clean_up(sandbox: &Sandbox, wanted: &[Wanted]) {
    let client = client(sandbox);
    for label in wanted {
        let path = format!(
            "/repos/{}/{}/labels/{}",
            sandbox.owner, sandbox.repo, label.name
        );
        block_on(client.request(Method::Delete, &path, None)).ok();
    }
}

#[test]
#[ignore = "needs FACT_SANDBOX_REPO and FACT_SANDBOX_TOKEN"]
#[expect(clippy::print_stderr, reason = "says why the test did nothing")]
fn apply_twice_resume_and_race_against_a_real_repository() {
    let Some(sandbox) = sandbox() else {
        eprintln!("skipped: FACT_SANDBOX_REPO and FACT_SANDBOX_TOKEN are not set");
        return;
    };
    let run = format!("{}", std::process::id());
    let wanted = wanted(&run, &["one", "two", "three"]);

    converge(&sandbox, &wanted, Some(1));
    converge(&sandbox, &wanted, None);
    let after = read(&sandbox, &client(&sandbox), &wanted);
    assert!(
        after.plan.changes.is_empty(),
        "a second apply plans nothing: {:?}",
        after.plan
    );

    let left = self::wanted(&run, &["left"]);
    let right = self::wanted(&run, &["right"]);
    thread::scope(|scope| {
        scope.spawn(|| converge(&sandbox, &left, None));
        scope.spawn(|| converge(&sandbox, &right, None));
    });
    let entries = block_on(inventory::read(
        &client(&sandbox),
        &sandbox.owner,
        &sandbox.repo,
    ))
    .expect("runtime")
    .expect("inventory")
    .expect("an inventory")
    .entries;
    for label in left.iter().chain(&right).chain(&wanted) {
        assert!(
            entries
                .iter()
                .any(|entry| entry.address.name() == label.name),
            "{} is in the inventory",
            label.name
        );
    }

    clean_up(&sandbox, &[wanted, left, right].concat());
}

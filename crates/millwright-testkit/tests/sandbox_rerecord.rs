//! Re-recording and live-shape verification for GitHub read-only cassettes
//! (`docs/specs/0009-testing-and-evals.md`, "Sandbox integration").
//!
//! Runs two layers:
//! - Default (`cargo test`): re-records through [`RecordTransport`] over a simulated transport and
//!   verifies secret scrubbing plus [`compare_cassette_shapes`] against committed cassettes.
//! - Ignored gated test (`--ignored`, requires `MW_SANDBOX_REPO` and `MW_SANDBOX_TOKEN`):
//!   re-records read-only doctor and plan calls against the live throwaway sandbox repository,
//!   fails if any recorded exchange leaks a secret or diverges in JSON shape from the committed
//!   baseline cassettes, and optionally writes the scrubbed cassette under `MW_RERECORD_DIR`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use millwright_adapters::doctor::state;
use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::{ReqwestTransport, block_on};
use millwright_adapters::plan::{inventory, read_labels};
use millwright_adapters::secret::SecretString;
use millwright_testkit::http::{
    Cassette, RecordTransport, ReplayTransport, compare_cassette_shapes,
};

fn cassette_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/cassettes")
        .join(name)
}

#[test]
fn rerecord_via_record_transport_checks_secrets_and_shape_against_baseline() {
    let plan_baseline = Cassette::load(&cassette_path("plan-new.json")).expect("load plan-new");
    let doctor_baseline =
        Cassette::load(&cassette_path("doctor-github-healthy.json")).expect("load doctor");

    let replay = Arc::new(ReplayTransport::new(plan_baseline.clone()));
    let transport = Arc::new(RecordTransport::new(replay.clone()));
    let client = GitHubClient::with_transport(SecretString::new("tok_replay"), transport.clone());

    let repo = block_on(client.repository("acme", "web"))
        .expect("runtime")
        .expect("repo info");
    let _inv = block_on(inventory::read(&client, "acme", "web"))
        .expect("runtime")
        .expect("inventory");
    let _labels = block_on(read_labels(&client, "acme", "web"))
        .expect("runtime")
        .expect("labels");

    let recorded = transport.cassette().expect("valid scrubbed cassette");
    recorded.verify_no_secrets().expect("no secrets");

    let plan_diffs =
        compare_cassette_shapes(&plan_baseline, ("acme", "web"), &recorded, ("acme", "web"));
    assert!(plan_diffs.is_empty(), "{plan_diffs:?}");

    let doctor_diffs = compare_cassette_shapes(
        &doctor_baseline,
        ("acme", "web"),
        &recorded,
        ("acme", "web"),
    );
    assert!(doctor_diffs.is_empty(), "{doctor_diffs:?}");
    assert_eq!(repo.full_name, "acme/web");

    let mut mutated = recorded;
    mutated.exchanges[0].response.body = r#"{"id":77,"default_branch":42}"#.to_owned();
    let divergences =
        compare_cassette_shapes(&plan_baseline, ("acme", "web"), &mutated, ("acme", "web"));
    assert!(
        divergences
            .iter()
            .any(|d| d.detail.contains("missing key `$.full_name`")),
        "{divergences:?}"
    );
    assert!(
        divergences
            .iter()
            .any(|d| d.detail.contains("type mismatch at `$.default_branch`")),
        "{divergences:?}"
    );
}

#[test]
#[ignore = "needs MW_SANDBOX_REPO and MW_SANDBOX_TOKEN"]
#[expect(clippy::print_stderr, reason = "says why the test did nothing")]
fn rerecord_sandbox_and_verify_cassette_shapes() {
    let Some(full_repo) = std::env::var("MW_SANDBOX_REPO").ok() else {
        eprintln!("skipped: MW_SANDBOX_REPO and MW_SANDBOX_TOKEN are not set");
        return;
    };
    let Some(token) = std::env::var("MW_SANDBOX_TOKEN").ok() else {
        eprintln!("skipped: MW_SANDBOX_REPO and MW_SANDBOX_TOKEN are not set");
        return;
    };
    let Some((owner, repo)) = full_repo.split_once('/') else {
        panic!("MW_SANDBOX_REPO must be owner/repo, got `{full_repo}`");
    };

    let live = Arc::new(ReqwestTransport::new().expect("reqwest transport"));
    let transport = Arc::new(RecordTransport::new(live));
    let client = GitHubClient::with_transport(SecretString::new(&token), transport.clone());

    let info = block_on(client.repository(owner, repo))
        .expect("runtime")
        .expect("read sandbox repo");
    let _ = block_on(inventory::read(&client, owner, repo))
        .expect("runtime")
        .expect("read sandbox inventory");
    let _ = block_on(read_labels(&client, owner, repo))
        .expect("runtime")
        .expect("read sandbox labels");
    let _ = block_on(state::collect(&client, info, false)).expect("runtime");

    let recorded = transport.cassette().expect("scrubbed live cassette");
    recorded
        .verify_no_secrets()
        .expect("live cassette contains no credentials");
    assert!(
        !recorded.exchanges.is_empty(),
        "expected at least one recorded HTTP exchange"
    );

    if let Ok(out_dir) = std::env::var("MW_RERECORD_DIR") {
        let out_path = Path::new(&out_dir).join("sandbox-rerecord.json");
        recorded.save(&out_path).expect("save re-recorded cassette");
    }

    let mut all_diffs = Vec::new();
    for baseline_name in ["plan-new.json", "doctor-github-healthy.json"] {
        let baseline = Cassette::load(&cassette_path(baseline_name)).expect("load baseline");
        all_diffs.extend(compare_cassette_shapes(
            &baseline,
            ("acme", "web"),
            &recorded,
            (owner, repo),
        ));
    }
    assert!(
        all_diffs.is_empty(),
        "live GitHub responses diverged in shape from recorded cassettes: {all_diffs:#?}"
    );
}

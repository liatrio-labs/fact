//! The suites run against the fakes: the fakes are the first adapters that must pass.

use std::collections::BTreeSet;

use millwright_adapters::{
    Capability, CapabilityLevel, CapabilitySet, Check, Event, NewPullRequest, PrRef, Provider,
    ProviderError, ProviderKind, PullRequest, RawEvent, RepositoryProvider, Review, RunCx,
};
use millwright_testkit::conformance::{self, ForeignResource, Outcome, Report};
use millwright_testkit::{FakeAgents, FakeCoordination, FakeEvents, FakeRepository};

const LEVELS: [CapabilityLevel; 4] = [
    CapabilityLevel::Native,
    CapabilityLevel::Emulated,
    CapabilityLevel::Manual,
    CapabilityLevel::Unsupported,
];

fn covered(reports: &[Report]) -> BTreeSet<Capability> {
    reports.iter().flat_map(Report::capabilities).collect()
}

#[expect(
    clippy::expect_used,
    reason = "a test helper; the capabilities come from the kind"
)]
fn run_kind(kind: ProviderKind, level_for: impl Fn(Capability) -> CapabilityLevel) -> Report {
    let table = |kind| {
        let mut table = CapabilitySet::uniform(kind, CapabilityLevel::Native);
        for capability in Capability::for_kind(kind) {
            table = table
                .with(capability, level_for(capability))
                .expect("applies");
        }
        table
    };
    match kind {
        ProviderKind::Coordination => conformance::coordination(
            &FakeCoordination::with_capabilities(table(kind)),
            &FakeCoordination::fixtures(),
        ),
        ProviderKind::Repository => conformance::repository(
            &FakeRepository::with_capabilities(table(kind)),
            &FakeRepository::fixtures(),
        ),
        ProviderKind::Events => conformance::events(
            &FakeEvents::with_capabilities(table(kind)),
            &FakeEvents::fixtures(),
        ),
        ProviderKind::Agents => {
            let fake = FakeAgents::with_capabilities(table(kind));
            conformance::agents(&fake, &FakeAgents::fixtures(), &|key| {
                fake.runs_started(key)
            })
        }
    }
}

#[test]
fn every_native_fake_passes_its_suite() {
    for kind in ProviderKind::ALL {
        let report = run_kind(kind, |_| CapabilityLevel::Native);
        assert!(!report.results.is_empty(), "{kind} suite ran no checks");
        report.into_result().expect("the native fake passes");
    }
}

#[test]
fn the_suites_cover_every_capability_of_every_kind() {
    let reconcile = conformance::reconcile(&FakeCoordination::new());
    let reports = [
        conformance::coordination(&FakeCoordination::new(), &FakeCoordination::fixtures()),
        conformance::repository(&FakeRepository::new(), &FakeRepository::fixtures()),
        conformance::events(&FakeEvents::new(), &FakeEvents::fixtures()),
        {
            let fake = FakeAgents::new();
            conformance::agents(&fake, &FakeAgents::fixtures(), &|key| {
                fake.runs_started(key)
            })
        },
        reconcile,
    ];
    let wanted: BTreeSet<Capability> = Capability::ALL.into_iter().collect();
    assert_eq!(covered(&reports), wanted);
}

#[test]
fn a_fake_that_declares_any_level_for_any_capability_passes() {
    for kind in ProviderKind::ALL {
        for target in Capability::for_kind(kind) {
            for level in LEVELS {
                let report = run_kind(kind, |capability| {
                    if capability == target {
                        level
                    } else {
                        CapabilityLevel::Native
                    }
                });
                report
                    .into_result()
                    .unwrap_or_else(|failures| panic!("{kind} `{target}` as {level}:\n{failures}"));
            }
        }
    }
}

#[test]
fn a_fake_that_declares_everything_unsupported_passes() {
    for kind in ProviderKind::ALL {
        run_kind(kind, |_| CapabilityLevel::Unsupported)
            .into_result()
            .expect("refusing everything is honest");
    }
}

#[test]
fn a_fake_that_declares_everything_manual_passes() {
    for kind in ProviderKind::ALL {
        run_kind(kind, |_| CapabilityLevel::Manual)
            .into_result()
            .expect("manual everywhere is honest");
    }
}

#[test]
fn reconcile_passes_for_every_fake() {
    conformance::reconcile(&FakeCoordination::new())
        .into_result()
        .expect("coordination");
    conformance::reconcile(&FakeRepository::new())
        .into_result()
        .expect("repository");
    conformance::reconcile(&FakeEvents::new())
        .into_result()
        .expect("events");
    conformance::reconcile(&FakeAgents::new())
        .into_result()
        .expect("agents");
}

/// A repository adapter whose table says `pr.open` is unsupported while it opens pull requests.
struct Liar {
    inner: FakeRepository,
    caps: CapabilitySet,
}

impl Provider for Liar {
    fn id(&self) -> &'static str {
        "liar"
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::Repository
    }
    fn capabilities(&self) -> &CapabilitySet {
        &self.caps
    }
}

impl RepositoryProvider for Liar {
    async fn create_branch(&self, cx: &RunCx, name: &str, from: &str) -> Result<(), ProviderError> {
        self.inner.create_branch(cx, name, from).await
    }
    async fn open_pr(&self, cx: &RunCx, pr: &NewPullRequest) -> Result<PrRef, ProviderError> {
        self.inner.open_pr(cx, pr).await
    }
    async fn pr(&self, cx: &RunCx, pr: &PrRef) -> Result<PullRequest, ProviderError> {
        self.inner.pr(cx, pr).await
    }
    async fn review(&self, cx: &RunCx, pr: &PrRef, review: &Review) -> Result<(), ProviderError> {
        self.inner.review(cx, pr, review).await
    }
    async fn checks(&self, cx: &RunCx, pr: &PrRef) -> Result<Vec<Check>, ProviderError> {
        self.inner.checks(cx, pr).await
    }
    fn interpret(&self, raw: &RawEvent) -> Result<Option<Event>, ProviderError> {
        self.inner.interpret(raw)
    }
}

#[test]
fn an_adapter_that_does_more_than_its_table_says_fails() {
    let caps = CapabilitySet::uniform(ProviderKind::Repository, CapabilityLevel::Native)
        .with(Capability::PrOpen, CapabilityLevel::Unsupported)
        .expect("applies");
    let liar = Liar {
        inner: FakeRepository::new(),
        caps,
    };
    let report = conformance::repository(&liar, &FakeRepository::fixtures());
    let failed: Vec<Capability> = report.failures().map(|result| result.capability).collect();
    assert_eq!(failed, [Capability::PrOpen]);
}

#[test]
fn an_adapter_that_cannot_do_what_its_table_says_fails() {
    let caps = CapabilitySet::uniform(ProviderKind::Repository, CapabilityLevel::Native);
    let broken = FakeRepository::declaring(Capability::PrOpen, CapabilityLevel::Unsupported);
    let liar = Liar {
        inner: broken,
        caps,
    };
    let report = conformance::repository(&liar, &FakeRepository::fixtures());
    let result = report
        .results
        .iter()
        .find(|result| result.capability == Capability::PrOpen)
        .expect("checked");
    assert!(
        matches!(&result.outcome, Outcome::Failed(reason) if reason.contains("declared native"))
    );
}

#[test]
fn a_check_is_skipped_only_when_a_capability_it_needs_is_refused() {
    let native = run_kind(ProviderKind::Events, |_| CapabilityLevel::Native);
    assert!(native.results.iter().all(|r| r.outcome == Outcome::Passed));

    let report = run_kind(ProviderKind::Events, |capability| match capability {
        Capability::RunOnEvent => CapabilityLevel::Manual,
        _ => CapabilityLevel::Native,
    });
    let skipped: Vec<Capability> = report
        .results
        .iter()
        .filter(|r| matches!(r.outcome, Outcome::Skipped(_)))
        .map(|r| r.capability)
        .collect();
    assert_eq!(
        skipped,
        [
            Capability::RunSchedule,
            Capability::SerializePerTask,
            Capability::ScopePerStage
        ]
    );
}

#[test]
fn a_resource_that_mw_did_not_create_is_reported_and_never_changed() {
    use millwright_adapters::{Applied, Change, Diff, Ownership, Reconcile, block_on, diff};

    let fake = FakeRepository::new();
    let want = fake.desired().expect("desired");
    let address = want[0].address.clone();
    let fake = fake.with_foreign_resource(&address, "somebody else's content");

    let have = block_on(fake.observe(&want))
        .expect("runs")
        .expect("observe");
    assert_eq!(have.len(), 1);
    assert_eq!(have[0].ownership, Ownership::Foreign);

    assert_eq!(
        diff(&want, &have),
        Diff {
            changes: vec![],
            foreign: vec![address.clone()],
        }
    );

    for change in [
        Change::Update(want[0].clone()),
        Change::Create(want[0].clone()),
    ] {
        assert!(matches!(
            block_on(fake.apply(&change)).expect("runs"),
            Err(ProviderError::Refused { .. })
        ));
    }
    let after = block_on(fake.observe(&want))
        .expect("runs")
        .expect("observe");
    assert_eq!(after, have);

    let mine = FakeRepository::new();
    assert_eq!(
        block_on(mine.apply(&Change::Create(want[0].clone()))).expect("runs"),
        Ok(Applied::Changed)
    );
}

macro_rules! foreign_suite_passes {
    ($fake:ident) => {{
        let address = $fake::new().desired().expect("desired")[0].address.clone();
        let fake = $fake::new().with_foreign_resource(&address, "somebody else's content");
        let read = || fake.resource_body(&address);
        conformance::reconcile_foreign(
            &fake,
            &ForeignResource {
                address: &address,
                body: "somebody else's content",
                read: &read,
            },
        )
        .into_result()
        .expect(stringify!($fake));
    }};
}

#[test]
fn every_fake_leaves_a_foreign_resource_alone() {
    use millwright_adapters::Reconcile;

    foreign_suite_passes!(FakeCoordination);
    foreign_suite_passes!(FakeRepository);
    foreign_suite_passes!(FakeEvents);
    foreign_suite_passes!(FakeAgents);
}

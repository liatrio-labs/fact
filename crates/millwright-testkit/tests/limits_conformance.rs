//! Agent limit conformance: every declared limit (`timeout`, `max-turns`, `budget`) is either
//! enforced when declared `Native` or `Emulated`, or cleanly refused when declared `Unsupported` or
//! `Manual`.

use std::future::Future;
use std::time::Duration;

use millwright_adapters::{
    AgentProvider, AgentStage, Capability, CapabilityLevel, CapabilitySet, Limits, Provider,
    ProviderError, ProviderKind, RunCx, RunStatus, Stage, TaskContext, TaskId, WriteAccess,
    block_on,
};
use millwright_testkit::FakeAgents;

#[expect(
    clippy::expect_used,
    reason = "test helper drives fake provider futures"
)]
fn drive<T>(future: impl Future<Output = T>) -> T {
    block_on(future).expect("fake provider future completes")
}

#[expect(
    clippy::expect_used,
    reason = "test helper; the three limit capabilities belong to ProviderKind::Agents"
)]
fn agent_table(
    timeout: CapabilityLevel,
    max_turns: CapabilityLevel,
    budget: CapabilityLevel,
) -> CapabilitySet {
    CapabilitySet::uniform(ProviderKind::Agents, CapabilityLevel::Native)
        .with(Capability::LimitsTimeout, timeout)
        .and_then(|s| s.with(Capability::LimitsMaxTurns, max_turns))
        .and_then(|s| s.with(Capability::LimitsBudget, budget))
        .expect("all three capabilities belong to ProviderKind::Agents")
}

fn task(id: &str, attempt: u32) -> TaskContext {
    TaskContext {
        task: TaskId::new(id),
        attempt,
    }
}

fn stage(limits: Limits) -> AgentStage {
    AgentStage {
        stage: Stage::new("coder"),
        prompt: "implement the change".to_owned(),
        limits,
    }
}

#[test]
fn every_declared_limit_is_enforced_when_native_or_emulated() {
    for level in [CapabilityLevel::Native, CapabilityLevel::Emulated] {
        let caps = agent_table(level, level, level);
        let fake = FakeAgents::with_capabilities(caps);
        let cx = RunCx::factory();

        let limits = Limits {
            timeout: Some(Duration::from_secs(600)),
            max_turns: Some(20),
            budget_cents: Some(800),
        };

        // Run 1 stays within every declared limit -> Finished.
        let ok_dispatch = fake
            .prepare(&stage(limits), &task("T-1", 1))
            .expect("limits are supported");
        assert_eq!(ok_dispatch.write_access, WriteAccess::ProposeOnly);
        assert_eq!(ok_dispatch.limits, limits);
        let run1 = drive(fake.dispatch(&cx, &ok_dispatch)).expect("dispatches");
        let s1 = fake
            .finish_with_usage(&run1, Duration::from_secs(599), Some(20), Some(800))
            .expect("run finishes");
        assert_eq!(s1, RunStatus::Finished);
        assert_eq!(drive(fake.status(&cx, &run1)), Ok(RunStatus::Finished));

        // Run 2 hits timeout -> Failed("timeout").
        let d2 = fake
            .prepare(&stage(limits), &task("T-2", 1))
            .expect("prepares");
        let run2 = drive(fake.dispatch(&cx, &d2)).expect("dispatches");
        let s2 = fake
            .finish_with_usage(&run2, Duration::from_secs(600), Some(1), Some(50))
            .expect("run finishes");
        assert_eq!(s2, RunStatus::Failed("timeout".to_owned()));
        assert_eq!(
            drive(fake.status(&cx, &run2)),
            Ok(RunStatus::Failed("timeout".to_owned()))
        );

        // Run 3 exceeds max-turns -> Failed("max-turns").
        let d3 = fake
            .prepare(&stage(limits), &task("T-3", 1))
            .expect("prepares");
        let run3 = drive(fake.dispatch(&cx, &d3)).expect("dispatches");
        let s3 = fake
            .finish_with_usage(&run3, Duration::from_secs(10), Some(21), Some(50))
            .expect("run finishes");
        assert_eq!(s3, RunStatus::Failed("max-turns".to_owned()));

        // Run 4 exceeds budget -> Failed("budget").
        let d4 = fake
            .prepare(&stage(limits), &task("T-4", 1))
            .expect("prepares");
        let run4 = drive(fake.dispatch(&cx, &d4)).expect("dispatches");
        let s4 = fake
            .finish_with_usage(&run4, Duration::from_secs(10), Some(5), Some(801))
            .expect("run finishes");
        assert_eq!(s4, RunStatus::Failed("budget".to_owned()));
        assert_eq!(
            drive(fake.status(&cx, &run4)),
            Ok(RunStatus::Failed("budget".to_owned()))
        );
    }
}

#[test]
fn unsupported_or_manual_limits_are_refused_at_prepare() {
    for (cap, limits) in [
        (
            Capability::LimitsTimeout,
            Limits {
                timeout: Some(Duration::from_secs(60)),
                ..Limits::default()
            },
        ),
        (
            Capability::LimitsMaxTurns,
            Limits {
                max_turns: Some(10),
                ..Limits::default()
            },
        ),
        (
            Capability::LimitsBudget,
            Limits {
                budget_cents: Some(500),
                ..Limits::default()
            },
        ),
    ] {
        for level in [CapabilityLevel::Unsupported, CapabilityLevel::Manual] {
            let caps = CapabilitySet::uniform(ProviderKind::Agents, CapabilityLevel::Native)
                .with(cap, level)
                .expect("applies");
            let fake = FakeAgents::with_capabilities(caps);
            assert!(!fake.capabilities().level(cap).is_available());
            let err = fake
                .prepare(&stage(limits), &task("T-1", 1))
                .expect_err("unavailable limit must be refused");
            match level {
                CapabilityLevel::Unsupported => {
                    assert!(
                        matches!(err, ProviderError::Unsupported { capability, .. } if capability == cap),
                        "unexpected error: {err:?}"
                    );
                }
                CapabilityLevel::Manual => {
                    assert!(
                        matches!(err, ProviderError::Manual { capability, .. } if capability == cap),
                        "unexpected error: {err:?}"
                    );
                }
                _ => unreachable!(),
            }
        }
    }
}

#[test]
fn provider_capability_profiles_enforce_or_refuse_each_limit() {
    let cx = RunCx::factory();

    // Cursor-like profile: emulated timeout only; turns and budget refused.
    let cursor = FakeAgents::with_capabilities(agent_table(
        CapabilityLevel::Emulated,
        CapabilityLevel::Unsupported,
        CapabilityLevel::Unsupported,
    ));
    assert!(matches!(
        cursor.prepare(
            &stage(Limits {
                max_turns: Some(10),
                ..Limits::default()
            }),
            &task("T-1", 1)
        ),
        Err(ProviderError::Unsupported {
            capability: Capability::LimitsMaxTurns,
            ..
        })
    ));
    let timeout_only = cursor
        .prepare(
            &stage(Limits {
                timeout: Some(Duration::from_secs(120)),
                ..Limits::default()
            }),
            &task("T-1", 1),
        )
        .expect("timeout is emulated");
    let run = drive(cursor.dispatch(&cx, &timeout_only)).expect("dispatches");
    assert_eq!(
        cursor.finish_with_usage(&run, Duration::from_secs(120), Some(99), Some(99_999)),
        Ok(RunStatus::Failed("timeout".to_owned()))
    );

    // Claude-like profile: native timeout & max-turns, emulated budget.
    let claude = FakeAgents::with_capabilities(agent_table(
        CapabilityLevel::Native,
        CapabilityLevel::Native,
        CapabilityLevel::Emulated,
    ));
    let full = claude
        .prepare(
            &stage(Limits {
                timeout: Some(Duration::from_secs(1800)),
                max_turns: Some(50),
                budget_cents: Some(800),
            }),
            &task("T-2", 1),
        )
        .expect("all three limits supported");
    let run = drive(claude.dispatch(&cx, &full)).expect("dispatches");
    assert_eq!(
        claude.finish_with_usage(&run, Duration::from_secs(300), Some(15), Some(842)),
        Ok(RunStatus::Failed("budget".to_owned()))
    );
}

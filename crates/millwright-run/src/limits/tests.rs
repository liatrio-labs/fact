use proptest::prelude::*;

use super::*;
use crate::{Phase, PhaseEvent, PhaseStep, step};

fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn texts<'a>(
    timeout: &'a str,
    turns: &'a str,
    budget: &'a str,
    cooldown: &'a str,
) -> LimitTexts<'a> {
    LimitTexts {
        timeout: Some(timeout),
        max_turns: Some(turns),
        budget: Some(budget),
        cooldown: Some(cooldown),
    }
}

#[test]
fn missing_keys_take_the_built_in_defaults() {
    assert_eq!(
        RunLimits::resolve(&LimitTexts::default()),
        Ok(RunLimits::default())
    );
    let limits = RunLimits::resolve(&LimitTexts {
        timeout: Some("45m"),
        ..LimitTexts::default()
    });
    assert_eq!(limits.map(|limits| limits.timeout), Ok(Some(secs(45 * 60))));
}

#[test]
fn none_removes_a_limit() {
    let limits = RunLimits::resolve(&texts("none", "none", "none", "none"));
    assert_eq!(
        limits,
        Ok(RunLimits {
            timeout: None,
            max_turns: None,
            budget: None,
            cooldown: None
        })
    );
}

#[test]
fn a_bad_value_names_its_key() {
    for (bad, key) in [
        (texts("soon", "5", "5usd", "1m"), "timeout"),
        (texts("1m", "many", "5usd", "1m"), "max-turns"),
        (texts("1m", "5", "5", "1m"), "budget"),
        (texts("1m", "5", "5usd", "1.5m"), "cooldown"),
    ] {
        assert_eq!(
            RunLimits::resolve(&bad).map_err(|error| error.key),
            Err(key)
        );
    }
}

#[test]
fn a_run_ends_at_its_deadline_not_before() {
    let limits = RunLimits::default();
    let deadline = deadline(1_000, &limits);
    assert_eq!(deadline, Some(1_000 + 1_800));
    assert!(!timed_out(deadline, 2_799));
    assert!(timed_out(deadline, 2_800));
    assert!(!timed_out(None, u64::MAX));
}

#[test]
fn breaches_come_in_a_fixed_order_with_a_reason() {
    let limits = RunLimits::resolve(&texts("10m", "5", "1usd", "1m")).unwrap_or_default();
    let usage = |elapsed, turns, cents| Usage {
        elapsed: secs(elapsed),
        turns: Some(turns),
        cost: Some(Amount::from_cents(cents)),
    };
    assert_eq!(breach(&limits, &usage(599, 5, 100)), None);
    assert_eq!(
        breach(&limits, &usage(600, 9, 900)).map(|found| found.reason()),
        Some("timeout")
    );
    assert_eq!(
        breach(&limits, &usage(1, 6, 900)).map(|found| found.reason()),
        Some("max-turns")
    );
    assert_eq!(
        breach(&limits, &usage(1, 5, 101)).map(|found| found.reason()),
        Some("budget")
    );
}

#[test]
fn unreported_usage_cannot_breach_a_limit() {
    let limits = RunLimits::default();
    assert_eq!(breach(&limits, &Usage::default()), None);
    let usage = Usage {
        elapsed: Duration::ZERO,
        turns: None,
        cost: None,
    };
    assert_eq!(breach(&limits, &usage), None);
}

#[test]
fn a_cooldown_runs_down_on_a_fake_clock() {
    let limits = RunLimits::resolve(&texts("30m", "5", "5usd", "5m")).unwrap_or_default();
    assert_eq!(cooldown_remaining(Some(1_000), &limits, 1_000), secs(300));
    assert_eq!(cooldown_remaining(Some(1_000), &limits, 1_299), secs(1));
    assert!(cooldown_over(Some(1_000), &limits, 1_300));
    assert!(cooldown_over(None, &limits, 0));
    assert!(cooldown_over(
        Some(1_000),
        &RunLimits {
            cooldown: None,
            ..limits
        },
        1_000
    ));
    // A clock that reads earlier than the recorded end (skew) leaves the cooldown, never panics.
    assert_eq!(cooldown_remaining(Some(1_000), &limits, 0), secs(1_300));
}

#[test]
fn a_cooldown_in_progress_defers_the_hooks_phase() {
    let limits = RunLimits::default();
    for (now, expected) in [
        (1_030, PhaseStep::Defer),
        (1_060, PhaseStep::Enter(Phase::Agent)),
    ] {
        let event = PhaseEvent::HooksPassed {
            cooldown_over: cooldown_over(Some(1_000), &limits, now),
        };
        assert_eq!(step(Phase::HooksBefore, event), Ok(expected), "at {now}");
    }
}

#[test]
fn intake_queues_at_capacity() {
    let limits = FactoryLimits::default();
    let at = |items_in_flight| FactoryUsage {
        items_in_flight,
        ..FactoryUsage::default()
    };
    assert_eq!(intake(&limits, &at(4)), Intake::Start);
    assert_eq!(intake(&limits, &at(5)), Intake::Queue);
    let unlimited = FactoryLimits {
        max_items_in_flight: None,
        ..limits
    };
    assert_eq!(intake(&unlimited, &at(1_000)), Intake::Start);
}

#[test]
fn factory_limits_stop_a_run_with_a_reason() {
    let limits = FactoryLimits {
        budget_per_day: Some(Amount::from_cents(10_000)),
        ..FactoryLimits::default()
    };
    let base = FactoryUsage::default();
    assert_eq!(admit_run(&limits, &base), Ok(()));
    assert_eq!(
        admit_run(
            &limits,
            &FactoryUsage {
                runs_for_item: 10,
                ..base
            }
        ),
        Err(Stop::RunsPerItem)
    );
    assert_eq!(
        admit_run(
            &limits,
            &FactoryUsage {
                runs_today: 50,
                ..base
            }
        ),
        Err(Stop::RunsPerDay)
    );
    let spent = |cents| FactoryUsage {
        spend_today: Some(Amount::from_cents(cents)),
        ..base
    };
    assert_eq!(admit_run(&limits, &spent(9_999)), Ok(()));
    assert_eq!(admit_run(&limits, &spent(10_000)), Err(Stop::BudgetPerDay));
    assert_eq!(Stop::RunsPerItem.reason(), "max-runs-per-item");
}

#[test]
fn the_budget_per_day_ignores_runs_that_report_no_cost() {
    let limits = FactoryLimits {
        budget_per_day: Some(Amount::from_cents(1)),
        ..FactoryLimits::default()
    };
    assert_eq!(admit_run(&limits, &FactoryUsage::default()), Ok(()));
}

proptest! {
    #[test]
    fn a_cooldown_never_grows_as_the_clock_advances(
        ended in 0u64..1_000_000,
        cooldown in 0u64..100_000,
        now in 0u64..2_000_000,
        later in 0u64..1_000_000,
    ) {
        let limits = RunLimits { cooldown: Some(secs(cooldown)), ..RunLimits::default() };
        let before = cooldown_remaining(Some(ended), &limits, now);
        let after = cooldown_remaining(Some(ended), &limits, now.saturating_add(later));
        prop_assert!(after <= before);
        if now >= ended {
            prop_assert!(before <= secs(cooldown));
        }
    }

    #[test]
    fn using_more_never_clears_a_breach(
        timeout in 1u64..10_000,
        turns in 1u64..1_000,
        cents in 1u64..100_000,
        elapsed in 0u64..20_000,
        used_turns in 0u64..2_000,
        spent in 0u64..200_000,
        more in 0u64..1_000,
    ) {
        let limits = RunLimits {
            timeout: Some(secs(timeout)),
            max_turns: Some(turns),
            budget: Some(Amount::from_cents(cents)),
            cooldown: None,
        };
        let usage = Usage { elapsed: secs(elapsed), turns: Some(used_turns), cost: Some(Amount::from_cents(spent)) };
        let bigger = Usage {
            elapsed: secs(elapsed + more),
            turns: Some(used_turns + more),
            cost: Some(Amount::from_cents(spent + more)),
        };
        if breach(&limits, &usage).is_some() {
            prop_assert!(breach(&limits, &bigger).is_some());
        }
    }

    #[test]
    fn no_limit_means_no_breach(elapsed in any::<u64>(), turns in any::<u64>(), cents in any::<u64>()) {
        let none = RunLimits { timeout: None, max_turns: None, budget: None, cooldown: None };
        let usage = Usage { elapsed: secs(elapsed), turns: Some(turns), cost: Some(Amount::from_cents(cents)) };
        prop_assert_eq!(breach(&none, &usage), None);
    }

    #[test]
    fn a_stricter_factory_never_admits_what_a_looser_one_refuses(
        item in 0u64..30, day in 0u64..200, cents in 0u64..100_000,
        max_item in 0u64..30, max_day in 0u64..200, max_cents in 0u64..100_000,
    ) {
        let usage = FactoryUsage { runs_for_item: item, runs_today: day, spend_today: Some(Amount::from_cents(cents)), ..FactoryUsage::default() };
        let loose = FactoryLimits {
            max_items_in_flight: None,
            max_runs_per_item: Some(max_item),
            max_runs_per_day: Some(max_day),
            budget_per_day: Some(Amount::from_cents(max_cents)),
        };
        let strict = FactoryLimits {
            max_runs_per_item: Some(max_item.saturating_sub(1)),
            max_runs_per_day: Some(max_day.saturating_sub(1)),
            budget_per_day: Some(Amount::from_cents(max_cents.saturating_sub(1))),
            ..loose
        };
        if admit_run(&loose, &usage).is_err() {
            prop_assert!(admit_run(&strict, &usage).is_err());
        }
    }
}

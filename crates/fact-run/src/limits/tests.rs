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

#[test]
fn factory_limits_resolve_defaults_none_and_bad_keys() {
    assert_eq!(
        FactoryLimits::resolve(&FactoryLimitTexts::default()),
        Ok(FactoryLimits::default())
    );
    let unlimited = FactoryLimits::resolve(&FactoryLimitTexts {
        max_items_in_flight: Some("none"),
        max_runs_per_item: Some("none"),
        max_runs_per_day: Some("none"),
        budget_per_day: Some("none"),
    });
    assert_eq!(
        unlimited,
        Ok(FactoryLimits {
            max_items_in_flight: None,
            max_runs_per_item: None,
            max_runs_per_day: None,
            budget_per_day: None,
        })
    );
    for (bad, key) in [
        (
            FactoryLimitTexts {
                max_items_in_flight: Some("many"),
                ..FactoryLimitTexts::default()
            },
            "max-items-in-flight",
        ),
        (
            FactoryLimitTexts {
                max_runs_per_item: Some(""),
                ..FactoryLimitTexts::default()
            },
            "max-runs-per-item",
        ),
        (
            FactoryLimitTexts {
                max_runs_per_day: Some("-1"),
                ..FactoryLimitTexts::default()
            },
            "max-runs-per-day",
        ),
        (
            FactoryLimitTexts {
                budget_per_day: Some("50"),
                ..FactoryLimitTexts::default()
            },
            "budget-per-day",
        ),
    ] {
        assert_eq!(
            FactoryLimits::resolve(&bad).map_err(|error| error.key),
            Err(key)
        );
    }
}

#[test]
fn amount_from_usd_handles_decimals_and_invalid_values() {
    assert_eq!(amount_from_usd(0.0), Some(Amount::from_cents(0)));
    assert_eq!(amount_from_usd(-0.0), Some(Amount::from_cents(0)));
    assert_eq!(amount_from_usd(0.29), Some(Amount::from_cents(29)));
    assert_eq!(amount_from_usd(0.1 + 0.2), Some(Amount::from_cents(30)));
    assert_eq!(amount_from_usd(8.001), Some(Amount::from_cents(801)));
    assert_eq!(
        amount_from_usd(8.000_000_001),
        Some(Amount::from_cents(801))
    );
    assert_eq!(
        amount_from_usd(0.000_000_000_1),
        Some(Amount::from_cents(1))
    );
    assert_eq!(amount_from_usd(8.42), Some(Amount::from_cents(842)));
    assert_eq!(
        amount_from_usd(100_000.01),
        Some(Amount::from_cents(10_000_001))
    );
    assert_eq!(amount_from_usd(100.0), Some(Amount::from_cents(10_000)));
    assert_eq!(amount_from_usd(-0.01), None);
    assert_eq!(amount_from_usd(f64::NAN), None);
    assert_eq!(amount_from_usd(f64::INFINITY), None);
    assert_eq!(amount_from_usd(1e30), None);
}

#[test]
fn fake_clock_runs_through_timeout_and_cooldown_queueing() {
    let limits = RunLimits::resolve(&texts("30m", "20", "8usd", "5m")).unwrap_or_default();
    let started_at = 1_000;

    assert_eq!(
        enforce_run_limits(&limits, Some(started_at), 2_799, Some(10), Some(4.5)),
        Ok(())
    );
    let hit = enforce_run_limits(&limits, Some(started_at), 2_800, Some(10), Some(4.5))
        .expect_err("deadline reached on fake clock");
    assert_eq!(hit.reason(), "timeout");
    assert_eq!(hit.summary(), "limit timeout (30m)");

    let ended_at = 2_800;
    for (now, expected) in [
        (2_800, PhaseStep::Defer),
        (3_099, PhaseStep::Defer),
        (3_100, PhaseStep::Enter(Phase::Agent)),
    ] {
        let event = PhaseEvent::HooksPassed {
            cooldown_over: cooldown_over(Some(ended_at), &limits, now),
        };
        assert_eq!(step(Phase::HooksBefore, event), Ok(expected), "at {now}");
    }
}

#[test]
fn emulated_run_limits_enforce_turns_and_budget_boundaries() {
    let limits = RunLimits::resolve(&texts("none", "12", "8usd", "none")).unwrap_or_default();
    assert_eq!(
        enforce_run_limits(&limits, Some(1_000), 10_000, Some(12), Some(8.0)),
        Ok(())
    );
    assert_eq!(
        enforce_run_limits(&limits, Some(1_000), 10_000, None, None),
        Ok(())
    );
    let turns = enforce_run_limits(&limits, Some(1_000), 10_000, Some(13), Some(8.0))
        .expect_err("over max-turns");
    assert_eq!(turns.reason(), "max-turns");
    assert_eq!(turns.summary(), "limit max-turns (12)");

    let budget = enforce_run_limits(&limits, Some(1_000), 10_000, Some(12), Some(8.001))
        .expect_err("sub-cent overrun over budget must stop the run");
    assert_eq!(budget.reason(), "budget");
    assert_eq!(budget.summary(), "limit budget (8usd)");
}

#[test]
fn factory_usage_preserves_subcent_spend_across_records() {
    use crate::time::format_utc;

    let task = |n: u64, usd| {
        let mut r = TaskRecord::new("acme", &format!("acme/web#{n}"), "planner");
        r.status = Status::Done;
        r.record_charge(10_000 + n, usd);
        r.log(&format_utc(10_000 + n), "dispatched", "");
        r
    };
    let mut tasks: Vec<TaskRecord> = (1..=3).map(|n| task(n, 0.004)).collect();
    let records: Vec<&TaskRecord> = tasks.iter().collect();
    let usage = FactoryUsage::from_records(None, &records, 10_500);
    // 3 * $0.004 = $0.012 -> ceiling is 2 cents ($0.02), not 0 cents and not 3 cents.
    assert_eq!(usage.spend_today, Some(Amount::from_cents(2)));

    let penny_budget = FactoryLimits {
        budget_per_day: Some(Amount::from_cents(1)),
        ..FactoryLimits::default()
    };
    assert_eq!(admit_run(&penny_budget, &usage), Err(Stop::BudgetPerDay));

    // Exact $0.004 + $0.006 = $0.010 -> 1 cent.
    tasks.pop();
    tasks[1] = task(2, 0.006);
    let exact_records: Vec<&TaskRecord> = tasks.iter().collect();
    let exact = FactoryUsage::from_records(None, &exact_records, 10_500);
    assert_eq!(exact.spend_today, Some(Amount::from_cents(1)));
}

#[test]
fn factory_usage_from_records_rolls_24h_window_with_fake_clock() {
    use crate::time::format_utc;

    let mut active = TaskRecord::new("acme", "acme/web#1", "coder");
    active.status = Status::Running;
    active.agent_runs = 2;
    active.record_charge(100_500, 3.50);
    active.log(&format_utc(100_000), "dispatched", "");
    active.log(&format_utc(100_500), "dispatched", "");

    let mut queued = TaskRecord::new("acme", "acme/web#2", "planner");
    queued.status = Status::Queued;
    queued.log(&format_utc(100_100), "intake", "alice");

    let mut done = TaskRecord::new("acme", "acme/web#3", "reviewer");
    done.status = Status::Done;
    done.agent_runs = 3;
    done.record_charge(50_200, 4.50);
    done.log(&format_utc(50_000), "dispatched", "");
    done.log(&format_utc(50_100), "dispatched", "");
    done.log(&format_utc(50_200), "dispatched", "");

    let mut stale = TaskRecord::new("acme", "acme/web#4", "reviewer");
    stale.status = Status::Done;
    stale.agent_runs = 10;
    stale.record_charge(10_000, 99.0);
    stale.log(&format_utc(10_000), "dispatched", "");

    let records = [&active, &queued, &done, &stale];
    let now_first = 100_600;
    let usage = FactoryUsage::from_records(Some(&active), &records, now_first);
    assert_eq!(usage.items_in_flight, 1);
    assert_eq!(usage.runs_for_item, 2);
    assert_eq!(usage.runs_today, 5);
    assert_eq!(usage.spend_today, Some(Amount::from_cents(800)));

    let limits = FactoryLimits {
        max_runs_per_day: Some(5),
        budget_per_day: Some(Amount::from_cents(800)),
        ..FactoryLimits::default()
    };
    assert_eq!(admit_run(&limits, &usage), Err(Stop::RunsPerDay));

    // After `done`'s 24h window expires, only `active` remains in the daily totals.
    let after_done = 50_200 + 86_400 + 1;
    let rolled = FactoryUsage::from_records(Some(&active), &records, after_done);
    assert_eq!(rolled.runs_today, 2);
    assert_eq!(rolled.spend_today, Some(Amount::from_cents(350)));
    assert_eq!(admit_run(&limits, &rolled), Ok(()));

    // Once all runs expire, daily counters clear completely.
    let after_all = 100_500 + 86_400 + 1;
    let empty_day = FactoryUsage::from_records(Some(&active), &records, after_all);
    assert_eq!(empty_day.runs_today, 0);
    assert_eq!(empty_day.spend_today, None);
}

#[test]
fn only_receipt_time_selects_cost_even_after_the_log_rolls_over() {
    use crate::record::MAX_EVENTS;
    use crate::time::format_utc;

    let now = 100_000;
    let mut record = TaskRecord::new("acme", "7", "reviewer");
    record.record_charge(now - DAY_SECONDS - 1, 7.0);
    record.attempt += 1;
    record.record_charge(now - DAY_SECONDS, 1.0);
    record.record_charge(now, 9.0);
    record.stage = "coder".into();
    record.attempt = 1;
    record.record_charge(now + 1, 3.0);
    for _ in 0..MAX_EVENTS {
        record.log(&format_utc(now), "commented", "alice");
    }
    let saved = serde_json::to_string(&record).expect("save receipts");
    let restored: TaskRecord = serde_json::from_str(&saved).expect("restore receipts");
    assert_eq!(record, restored);
    let usage = |at| FactoryUsage::from_records(None, &[&restored], at);
    assert_eq!(usage(now).spend_today, Some(Amount::from_cents(100)));
    assert_eq!(usage(now + 1).spend_today, Some(Amount::from_cents(300)));
    assert_eq!(usage(now + DAY_SECONDS + 2).spend_today, None);
    assert!(!usage(now).spend_incomplete);
}

#[test]
fn a_new_charge_cannot_repair_a_legacy_aggregate() {
    let mut record = TaskRecord::new("acme", "7", "coder");
    record.cost_usd_today = 7.0;
    let limits = FactoryLimits {
        budget_per_day: Some(Amount::from_cents(10_000)),
        ..FactoryLimits::default()
    };
    let usage = FactoryUsage::from_records(None, &[&record], 100_000);
    assert!(usage.spend_incomplete);
    assert_eq!(usage.spend_today, None);
    assert_eq!(admit_run(&FactoryLimits::default(), &usage), Ok(()));
    assert_eq!(admit_run(&limits, &usage), Err(Stop::IncompleteSpend));
    record.record_charge(100_000, 2.0);
    let usage = FactoryUsage::from_records(None, &[&record], 100_000);
    assert_eq!(usage.spend_today, Some(Amount::from_cents(200)));
    let stop = admit_run(&limits, &usage).expect_err("undated aggregate");
    insta::assert_snapshot!(
        stop.summary(&limits),
        @"cannot check budget-per-day because charge history is incomplete. Inspect the task records before retrying."
    );
}

#[test]
fn zero_cost_reports_do_not_crowd_out_a_paid_receipt() {
    use crate::record::MAX_CHARGES;

    let mut record = TaskRecord::new("acme", "7", "coder");
    record.record_charge(1, 7.0);
    for attempt in 2..=u32::try_from(MAX_CHARGES + 1).expect("small cap") {
        record.attempt = attempt;
        record.record_charge(u64::from(attempt), 0.0);
    }
    let usage = FactoryUsage::from_records(None, &[&record], DAY_SECONDS);
    assert_eq!(usage.spend_today, Some(Amount::from_cents(700)));
    assert!(!usage.spend_incomplete);
}

#[test]
fn losing_a_recent_receipt_holds_a_budget_until_the_charge_expires() {
    use crate::record::MAX_CHARGES;

    let mut record = TaskRecord::new("acme", "7", "coder");
    for attempt in 1..=u32::try_from(MAX_CHARGES + 1).expect("small cap") {
        record.attempt = attempt;
        record.record_charge(u64::from(attempt), 0.01);
    }
    assert_eq!(record.stages["coder"].charges.len(), MAX_CHARGES);
    let saved = serde_json::to_string(&record).expect("save receipts");
    let restored = serde_json::from_str(&saved).expect("restore receipts");
    let at_expiry = FactoryUsage::from_records(None, &[&restored], DAY_SECONDS + 1);
    assert!(at_expiry.spend_incomplete);
    let after_expiry = FactoryUsage::from_records(None, &[&restored], DAY_SECONDS + 2);
    assert!(!after_expiry.spend_incomplete);
    assert_eq!(
        after_expiry.spend_today,
        Some(Amount::from_cents(MAX_CHARGES as u64))
    );
}

#[test]
fn factory_usage_unreported_spend_and_stop_summaries() {
    use crate::time::format_utc;

    let mut zero_cost = TaskRecord::new("acme", "acme/web#5", "planner");
    zero_cost.status = Status::Running;
    zero_cost.agent_runs = 4;
    zero_cost.log(&format_utc(10_000), "intake", "alice");

    let usage = FactoryUsage::from_records(Some(&zero_cost), &[&zero_cost], 10_500);
    assert_eq!(usage.runs_today, 4);
    assert_eq!(usage.spend_today, None);

    let limits = FactoryLimits {
        budget_per_day: Some(Amount::from_cents(10_000)),
        ..FactoryLimits::default()
    };
    assert_eq!(admit_run(&limits, &usage), Ok(()));
    assert_eq!(
        Stop::RunsPerItem.summary(&limits),
        "limit max-runs-per-item (10)"
    );
    assert_eq!(
        Stop::RunsPerDay.summary(&limits),
        "limit max-runs-per-day (50)"
    );
    assert_eq!(
        Stop::BudgetPerDay.summary(&limits),
        "limit budget-per-day (100usd)"
    );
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

    #[test]
    fn advancing_clock_preserves_run_monotonicity_and_only_counts_in_window_charges(
        event_at in 100_000u64..200_000,
        runs in 0u32..20,
        cents in 0u64..50_000,
        now in 86_400u64..350_000,
        later in 0u64..200_000,
    ) {
        use crate::time::format_utc;

        let mut record = TaskRecord::new("acme", "acme/web#9", "coder");
        record.agent_runs = runs;
        #[expect(clippy::cast_precision_loss, reason = "cents <= 50_000 fits exactly in f64")]
        {
            record.record_charge(event_at, cents as f64 / 100.0);
        }
        record.log(&format_utc(event_at), "intake", "alice");

        let expected = |at| (cents > 0 && event_at <= at && at <= event_at + DAY_SECONDS)
            .then_some(Amount::from_cents(cents));
        let before = FactoryUsage::from_records(Some(&record), &[&record], now);
        let after = FactoryUsage::from_records(Some(&record), &[&record], now + later);
        prop_assert!(after.runs_today <= before.runs_today);
        prop_assert_eq!(before.spend_today, expected(now));
        prop_assert_eq!(after.spend_today, expected(now + later));
    }
}

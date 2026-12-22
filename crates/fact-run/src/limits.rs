//! Limits at run time, as pure functions of the limits, the usage so far, and a clock the
//! caller passes in (`docs/specs/0002-agent-files.md`, "Limits" and the factory `limits`).
//!
//! Times are whole seconds since the Unix epoch. The stage runner reads the clock and the task
//! record; nothing here does.

use std::fmt;
use std::time::Duration;

use fact_config::grammar::{Amount, GrammarError, format_duration, parse_amount, parse_duration};

use crate::record::{MissingCharges, TaskRecord};
use crate::status::Status;
use crate::time::parse_utc;

/// Seconds since the Unix epoch.
pub type Seconds = u64;

const DAY_SECONDS: u64 = 86_400;
const NANODOLLARS_PER_DOLLAR: u128 = 1_000_000_000;
const NANODOLLARS_PER_CENT: u128 = 10_000_000;

/// Per-run limits of one agent. `None` is the value `none`: no limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunLimits {
    pub timeout: Option<Duration>,
    pub max_turns: Option<u64>,
    pub budget: Option<Amount>,
    pub cooldown: Option<Duration>,
}

impl Default for RunLimits {
    /// The built-in defaults: `30m`, `50` turns, `5usd`, and a `1m` cooldown.
    fn default() -> Self {
        RunLimits {
            timeout: Some(Duration::from_secs(30 * 60)),
            max_turns: Some(50),
            budget: Some(Amount::from_cents(500)),
            cooldown: Some(Duration::from_secs(60)),
        }
    }
}

/// A limit that is not a valid value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitError {
    pub key: &'static str,
    pub error: GrammarError,
}

impl fmt::Display for LimitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`limits.{}` is not valid: {}", self.key, self.error)
    }
}

impl std::error::Error for LimitError {}

/// The texts of an agent's effective `limits`, where a missing key takes the built-in default.
#[derive(Debug, Clone, Copy, Default)]
pub struct LimitTexts<'a> {
    pub timeout: Option<&'a str>,
    pub max_turns: Option<&'a str>,
    pub budget: Option<&'a str>,
    pub cooldown: Option<&'a str>,
}

impl RunLimits {
    pub fn resolve(texts: &LimitTexts<'_>) -> Result<RunLimits, LimitError> {
        let defaults = RunLimits::default();
        Ok(RunLimits {
            timeout: or_default(texts.timeout, defaults.timeout, "timeout", parse_duration)?,
            max_turns: or_default(
                texts.max_turns,
                defaults.max_turns,
                "max-turns",
                parse_count,
            )?,
            budget: or_default(texts.budget, defaults.budget, "budget", parse_amount)?,
            cooldown: or_default(
                texts.cooldown,
                defaults.cooldown,
                "cooldown",
                parse_duration,
            )?,
        })
    }
}

fn or_default<T>(
    text: Option<&str>,
    default: Option<T>,
    key: &'static str,
    parse: fn(&str) -> Result<T, GrammarError>,
) -> Result<Option<T>, LimitError> {
    match text {
        None => Ok(default),
        Some("none") => Ok(None),
        Some(text) => parse(text)
            .map(Some)
            .map_err(|error| LimitError { key, error }),
    }
}

fn parse_count(text: &str) -> Result<u64, GrammarError> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(GrammarError::Malformed { hint: None });
    }
    text.parse().map_err(|_| GrammarError::Overflow)
}

/// What one run has used so far. `None` is "not reported", which no limit can act on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub elapsed: Duration,
    pub turns: Option<u64>,
    pub cost: Option<Amount>,
}

/// A limit that a run went over. The stage fails with [`Breach::reason`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Breach {
    Timeout { limit: Duration, elapsed: Duration },
    MaxTurns { limit: u64, turns: u64 },
    Budget { limit: Amount, cost: Amount },
}

impl Breach {
    /// The failure reason recorded on the stage.
    #[must_use]
    pub fn reason(&self) -> &'static str {
        match self {
            Breach::Timeout { .. } => "timeout",
            Breach::MaxTurns { .. } => "max-turns",
            Breach::Budget { .. } => "budget",
        }
    }

    /// The short human-readable summary recorded on the stage (`limit budget (8usd)`).
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Breach::Timeout { limit, .. } => format!("limit timeout ({})", format_duration(*limit)),
            Breach::MaxTurns { limit, .. } => format!("limit max-turns ({limit})"),
            Breach::Budget { limit, .. } => format!("limit budget ({limit})"),
        }
    }
}

fn nanodollars_from_usd(usd: f64) -> Option<u128> {
    if !usd.is_finite() || usd < 0.0 {
        return None;
    }
    if usd == 0.0 {
        return Some(0);
    }
    let formatted = format!("{usd:.9}");
    let (dollars, frac) = formatted.split_once('.')?;
    let dollars: u128 = dollars.parse().ok()?;
    let frac: u128 = frac.parse().ok()?;
    let total = dollars
        .checked_mul(NANODOLLARS_PER_DOLLAR)?
        .checked_add(frac)?;
    Some(total.max(1))
}

/// Converts a finite non-negative USD float to an [`Amount`] in cents, rounding any positive
/// sub-cent fraction upward so spend over a budget never rounds down into compliance. Returns
/// `None` for negative, non-finite, or overflowing values.
#[must_use]
pub fn amount_from_usd(usd: f64) -> Option<Amount> {
    let nanos = nanodollars_from_usd(usd)?;
    let cents = u64::try_from(nanos.div_ceil(NANODOLLARS_PER_CENT)).ok()?;
    Some(Amount::from_cents(cents))
}

/// Checks emulated or post-run usage against `limits`, computing elapsed wall-clock time from
/// `started_at` to `now`.
pub fn enforce_run_limits(
    limits: &RunLimits,
    started_at: Option<Seconds>,
    now: Seconds,
    turns: Option<u64>,
    cost_usd: Option<f64>,
) -> Result<(), Breach> {
    let elapsed = started_at.map_or(Duration::ZERO, |started| {
        Duration::from_secs(now.saturating_sub(started))
    });
    let usage = Usage {
        elapsed,
        turns,
        cost: cost_usd.and_then(amount_from_usd),
    };
    match breach(limits, &usage) {
        Some(found) => Err(found),
        None => Ok(()),
    }
}

/// Checks provider dispatch limits against elapsed time, turn count, and spend in cents.
pub fn enforce_adapter_limits(
    timeout: Option<Duration>,
    max_turns: Option<u32>,
    budget_cents: Option<u64>,
    elapsed: Duration,
    turns: Option<u32>,
    cost_cents: Option<u64>,
) -> Result<(), Breach> {
    let limits = RunLimits {
        timeout,
        max_turns: max_turns.map(u64::from),
        budget: budget_cents.map(Amount::from_cents),
        cooldown: None,
    };
    let usage = Usage {
        elapsed,
        turns: turns.map(u64::from),
        cost: cost_cents.map(Amount::from_cents),
    };
    match breach(&limits, &usage) {
        Some(found) => Err(found),
        None => Ok(()),
    }
}

impl fmt::Display for Breach {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Breach::Timeout { limit, elapsed } => {
                write!(
                    f,
                    "timeout: {}s used of {}s",
                    elapsed.as_secs(),
                    limit.as_secs()
                )
            }
            Breach::MaxTurns { limit, turns } => write!(f, "max-turns: {turns} used of {limit}"),
            Breach::Budget { limit, cost } => write!(f, "budget: {cost} spent of {limit}"),
        }
    }
}

/// The first limit that `usage` is over, in the order timeout, turns, budget. The timeout is
/// reached when the whole time has passed, which is the deadline; the turns and the budget are
/// the most a run may use, so a run is over them only by going past.
#[must_use]
pub fn breach(limits: &RunLimits, usage: &Usage) -> Option<Breach> {
    if let Some(limit) = limits.timeout.filter(|limit| usage.elapsed >= *limit) {
        return Some(Breach::Timeout {
            limit,
            elapsed: usage.elapsed,
        });
    }
    if let (Some(limit), Some(turns)) = (limits.max_turns, usage.turns)
        && turns > limit
    {
        return Some(Breach::MaxTurns { limit, turns });
    }
    if let (Some(limit), Some(cost)) = (limits.budget, usage.cost)
        && cost > limit
    {
        return Some(Breach::Budget { limit, cost });
    }
    None
}

/// When the agent phase must end, from when it started. `None` when there is no timeout.
#[must_use]
pub fn deadline(started_at: Seconds, limits: &RunLimits) -> Option<Seconds> {
    limits
        .timeout
        .map(|timeout| started_at.saturating_add(timeout.as_secs()))
}

/// Whether a running agent phase is past its deadline at `now`.
#[must_use]
pub fn timed_out(deadline: Option<Seconds>, now: Seconds) -> bool {
    deadline.is_some_and(|deadline| now >= deadline)
}

/// How much of the cooldown is left at `now`: the time between the end of the last run of this
/// agent on this task and the start of the next. Zero when it is over, when there was no earlier
/// run, or when there is no cooldown.
#[must_use]
pub fn cooldown_remaining(
    last_run_ended_at: Option<Seconds>,
    limits: &RunLimits,
    now: Seconds,
) -> Duration {
    match (last_run_ended_at, limits.cooldown) {
        (Some(ended), Some(cooldown)) => {
            let over_at = ended.saturating_add(cooldown.as_secs());
            Duration::from_secs(over_at.saturating_sub(now))
        }
        _ => Duration::ZERO,
    }
}

/// The value for `PhaseEvent::HooksPassed { cooldown_over }`.
#[must_use]
pub fn cooldown_over(last_run_ended_at: Option<Seconds>, limits: &RunLimits, now: Seconds) -> bool {
    cooldown_remaining(last_run_ended_at, limits, now).is_zero()
}

/// Factory-wide limits from `_factory.md`. `None` is no limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FactoryLimits {
    pub max_items_in_flight: Option<u64>,
    pub max_runs_per_item: Option<u64>,
    pub max_runs_per_day: Option<u64>,
    pub budget_per_day: Option<Amount>,
}

impl Default for FactoryLimits {
    /// The built-in defaults: 5 tasks in flight, 10 runs per task, 50 runs a day, no daily budget.
    fn default() -> Self {
        FactoryLimits {
            max_items_in_flight: Some(5),
            max_runs_per_item: Some(10),
            max_runs_per_day: Some(50),
            budget_per_day: None,
        }
    }
}

/// The texts of `_factory.md`'s `limits` section, where a missing key takes the built-in default.
#[derive(Debug, Clone, Copy, Default)]
pub struct FactoryLimitTexts<'a> {
    pub max_items_in_flight: Option<&'a str>,
    pub max_runs_per_item: Option<&'a str>,
    pub max_runs_per_day: Option<&'a str>,
    pub budget_per_day: Option<&'a str>,
}

impl FactoryLimits {
    /// Resolves `_factory.md` `limits`, substituting built-in defaults for omitted keys and `None`
    /// for `"none"`.
    pub fn resolve(texts: &FactoryLimitTexts<'_>) -> Result<FactoryLimits, LimitError> {
        let defaults = FactoryLimits::default();
        Ok(FactoryLimits {
            max_items_in_flight: or_default(
                texts.max_items_in_flight,
                defaults.max_items_in_flight,
                "max-items-in-flight",
                parse_count,
            )?,
            max_runs_per_item: or_default(
                texts.max_runs_per_item,
                defaults.max_runs_per_item,
                "max-runs-per-item",
                parse_count,
            )?,
            max_runs_per_day: or_default(
                texts.max_runs_per_day,
                defaults.max_runs_per_day,
                "max-runs-per-day",
                parse_count,
            )?,
            budget_per_day: or_default(
                texts.budget_per_day,
                defaults.budget_per_day,
                "budget-per-day",
                parse_amount,
            )?,
        })
    }
}

/// What the factory has used, read from the current task records. The limits are budgets, not
/// security controls: two tasks can race past one by one run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FactoryUsage {
    pub items_in_flight: u64,
    pub runs_for_item: u64,
    pub runs_today: u64,
    /// Reported spend today; runs whose adapter reports no cost add nothing.
    pub spend_today: Option<Amount>,
    /// The known subtotal cannot establish whether the daily budget permits another run.
    pub spend_incomplete: bool,
}

impl FactoryUsage {
    /// Computes factory-wide usage at `now` across `records`.
    ///
    /// * `items_in_flight`: tasks that are active (`Running`, `Waiting`, `Paused`, or `Failed`),
    ///   excluding finished (`Done`, `Closed`) and `Queued` tasks waiting for capacity.
    /// * `runs_for_item`: `current.agent_runs`.
    /// * `runs_today`: dispatch events, falling back to the run count for recently updated records.
    /// * `spend_today`: the sum of receipts in [`now - 86_400`, `now`], rounded up once.
    #[must_use]
    pub fn from_records(
        current: Option<&TaskRecord>,
        records: &[&TaskRecord],
        now: Seconds,
    ) -> FactoryUsage {
        let window_start = now.saturating_sub(DAY_SECONDS);
        let mut items_in_flight = 0_u64;
        let mut runs_today = 0_u64;
        let mut spend_nanos = 0_u128;
        let mut spend_incomplete = false;

        for record in records {
            if !matches!(
                record.status,
                Status::Done | Status::Closed | Status::Queued
            ) {
                items_in_flight = items_in_flight.saturating_add(1);
            }
            let last_updated = record
                .events
                .iter()
                .filter_map(|entry| parse_utc(&entry.0))
                .max();
            runs_today =
                runs_today.saturating_add(record_runs_since(record, last_updated, window_start));
            spend_incomplete |= match record.missing_charge_history() {
                Some(MissingCharges::Undated) => true,
                Some(MissingCharges::Through(at)) => at >= window_start,
                None => false,
            };
            for charge in record
                .stages
                .values()
                .flat_map(|stage| stage.charges.values())
            {
                if (window_start..=now).contains(&charge.at) {
                    if let Some(nanos) = nanodollars_from_usd(charge.usd) {
                        spend_nanos = spend_nanos.saturating_add(nanos);
                    } else {
                        spend_incomplete = true;
                    }
                }
            }
        }

        let spend_today = (spend_nanos > 0).then(|| {
            Amount::from_cents(
                u64::try_from(spend_nanos.div_ceil(NANODOLLARS_PER_CENT)).unwrap_or(u64::MAX),
            )
        });

        FactoryUsage {
            items_in_flight,
            runs_for_item: current.map_or(0, |record| u64::from(record.agent_runs)),
            runs_today,
            spend_today,
            spend_incomplete,
        }
    }
}

fn record_runs_since(
    record: &TaskRecord,
    last_updated: Option<Seconds>,
    window_start: Seconds,
) -> u64 {
    let mut has_dispatch_events = false;
    let mut windowed = 0_u64;
    for entry in &record.events {
        if matches!(entry.1.as_str(), "dispatched" | "agent_started") {
            has_dispatch_events = true;
            if parse_utc(&entry.0).is_some_and(|ts| ts >= window_start) {
                windowed = windowed.saturating_add(1);
            }
        }
    }
    if has_dispatch_events {
        windowed
    } else if last_updated.is_some_and(|ts| ts >= window_start) {
        u64::from(record.agent_runs)
    } else {
        0
    }
}

/// A new task above `max-items-in-flight` waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intake {
    Start,
    Queue,
}

/// A factory limit that stops a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    RunsPerItem,
    RunsPerDay,
    BudgetPerDay,
    IncompleteSpend,
}

impl Stop {
    /// The failure reason recorded on the task.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Stop::RunsPerItem => "max-runs-per-item",
            Stop::RunsPerDay => "max-runs-per-day",
            Stop::BudgetPerDay | Stop::IncompleteSpend => "budget-per-day",
        }
    }

    /// The short human-readable summary recorded on the stage (`limit budget-per-day (50usd)`).
    #[must_use]
    pub fn summary(self, limits: &FactoryLimits) -> String {
        match self {
            Stop::RunsPerItem => limits.max_runs_per_item.map_or_else(
                || "limit max-runs-per-item".to_owned(),
                |limit| format!("limit max-runs-per-item ({limit})"),
            ),
            Stop::RunsPerDay => limits.max_runs_per_day.map_or_else(
                || "limit max-runs-per-day".to_owned(),
                |limit| format!("limit max-runs-per-day ({limit})"),
            ),
            Stop::BudgetPerDay => limits.budget_per_day.map_or_else(
                || "limit budget-per-day".to_owned(),
                |limit| format!("limit budget-per-day ({limit})"),
            ),
            Stop::IncompleteSpend => "cannot check budget-per-day because charge history is incomplete. Inspect the task records before retrying.".to_owned(),
        }
    }
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason())
    }
}

/// Whether a new task starts or queues. The count includes tasks that are not finished.
#[must_use]
pub fn intake(limits: &FactoryLimits, usage: &FactoryUsage) -> Intake {
    match limits.max_items_in_flight {
        Some(max) if usage.items_in_flight >= max => Intake::Queue,
        _ => Intake::Start,
    }
}

/// Whether one more agent run may start, checked before the agent phase.
pub fn admit_run(limits: &FactoryLimits, usage: &FactoryUsage) -> Result<(), Stop> {
    if limits
        .max_runs_per_item
        .is_some_and(|max| usage.runs_for_item >= max)
    {
        return Err(Stop::RunsPerItem);
    }
    if limits
        .max_runs_per_day
        .is_some_and(|max| usage.runs_today >= max)
    {
        return Err(Stop::RunsPerDay);
    }
    if limits.budget_per_day.is_some() && usage.spend_incomplete {
        return Err(Stop::IncompleteSpend);
    }
    if let (Some(max), Some(spent)) = (limits.budget_per_day, usage.spend_today)
        && spent >= max
    {
        return Err(Stop::BudgetPerDay);
    }
    Ok(())
}

#[cfg(test)]
mod tests;

//! Limits at run time, as pure functions of the limits, the usage so far, and a clock the
//! caller passes in (`docs/specs/0002-agent-files.md`, "Limits" and the factory `limits`).
//!
//! Times are whole seconds since the Unix epoch. The stage runner reads the clock and the task
//! record; nothing here does.

use std::fmt;
use std::time::Duration;

use millwright_config::grammar::{Amount, GrammarError, parse_amount, parse_duration};

/// Seconds since the Unix epoch.
pub type Seconds = u64;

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

/// What the factory has used, read from the current task records. The limits are budgets, not
/// security controls: two tasks can race past one by one run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FactoryUsage {
    pub items_in_flight: u64,
    pub runs_for_item: u64,
    pub runs_today: u64,
    /// Reported spend today; runs whose adapter reports no cost add nothing.
    pub spend_today: Option<Amount>,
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
}

impl Stop {
    /// The failure reason recorded on the task.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Stop::RunsPerItem => "max-runs-per-item",
            Stop::RunsPerDay => "max-runs-per-day",
            Stop::BudgetPerDay => "budget-per-day",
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
    if let (Some(max), Some(spent)) = (limits.budget_per_day, usage.spend_today)
        && spent >= max
    {
        return Err(Stop::BudgetPerDay);
    }
    Ok(())
}

#[cfg(test)]
mod tests;

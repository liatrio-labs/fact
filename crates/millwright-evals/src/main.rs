//! CLI entrypoint for running the synthetic eval corpus offline or in CI (`mw-evals`).

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use millwright_evals::corpus::{Corpus, Suite};
use millwright_evals::harness::{EvalOptions, EvalRun, run};
use millwright_evals::report::Baseline;
use millwright_evals::runner::{Judge, RecordedAgentRunner, RecordedJudge};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SuiteArg {
    Nightly,
    Full,
}

impl From<SuiteArg> for Suite {
    fn from(value: SuiteArg) -> Self {
        match value {
            SuiteArg::Nightly => Self::Nightly,
            SuiteArg::Full => Self::Full,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "mw-evals",
    about = "Run millwright's synthetic agent evaluation harness."
)]
struct Args {
    /// Path to the eval corpus directory.
    #[arg(long, default_value = "evals")]
    corpus: PathBuf,

    /// Which suite to run (`nightly` or `full`).
    #[arg(long, value_enum, default_value_t = SuiteArg::Nightly)]
    suite: SuiteArg,

    /// Override the judge model from `corpus.yaml`.
    #[arg(long)]
    judge_model: Option<String>,

    /// Run deterministic checks only without judge scoring.
    #[arg(long)]
    no_judge: bool,

    /// Compare results against a baseline JSON file.
    #[arg(long)]
    baseline: Option<PathBuf>,

    /// Write an updated baseline JSON artifact to this path.
    #[arg(long)]
    write_baseline: Option<PathBuf>,

    /// Write the `mw.eval/v1` report JSON artifact to this path.
    #[arg(long)]
    out: Option<PathBuf>,

    /// Print the `mw.eval/v1` JSON report to stdout.
    #[arg(long)]
    json: bool,

    /// Timestamp recorded in the generated report/baseline (RFC 3339 UTC). Defaults to now.
    #[arg(long)]
    recorded_at: Option<String>,
}

fn utc_rfc3339(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs_of_day / 3_600,
        secs_of_day % 3_600 / 60,
        secs_of_day % 60,
    )
}

/// Converts days since 1970-01-01 into a proleptic Gregorian (year, month, day).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn resolve_recorded_at(explicit: Option<&str>) -> String {
    explicit.map_or_else(
        || {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| {
                    i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
                });
            utc_rfc3339(now)
        },
        str::to_owned,
    )
}

fn main() -> ExitCode {
    let args = Args::parse();
    match execute(&args) {
        Ok(passed) => {
            if passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(msg) => {
            let mut err = io::stderr().lock();
            let _ = writeln!(err, "error: {msg}");
            ExitCode::from(2)
        }
    }
}

fn execute(args: &Args) -> Result<bool, String> {
    let corpus = Corpus::load(&args.corpus).map_err(|e| e.to_string())?;
    let runner =
        RecordedAgentRunner::load_dir(&args.corpus.join("recorded")).map_err(|e| e.to_string())?;
    let recorded_judge = if args.no_judge {
        None
    } else {
        Some(
            RecordedJudge::load_dir(&args.corpus.join("recorded/judge"))
                .map_err(|e| e.to_string())?,
        )
    };
    let judge_ref = recorded_judge.as_ref().map(|judge| judge as &dyn Judge);
    let baseline = match &args.baseline {
        Some(path) => Some(Baseline::load(path).map_err(|e| e.to_string())?),
        None => None,
    };

    let options = EvalOptions {
        suite: args.suite.into(),
        judge_model: args.judge_model.clone(),
        recorded_at: resolve_recorded_at(args.recorded_at.as_deref()),
        baseline,
    };
    let eval_run = run(&corpus, &runner, judge_ref, &options).map_err(|e| e.to_string())?;
    write_artifacts(args, &eval_run)?;
    emit_output(args, &eval_run)?;
    Ok(eval_run.passed())
}

fn write_artifacts(args: &Args, eval_run: &EvalRun) -> Result<(), String> {
    if let Some(path) = &args.out {
        let json = serde_json::to_string_pretty(&eval_run.report).map_err(|e| e.to_string())?;
        fs::write(path, format!("{json}\n")).map_err(|e| e.to_string())?;
    }
    if let Some(path) = &args.write_baseline {
        let baseline = eval_run.report.to_baseline();
        let json = serde_json::to_string_pretty(&baseline).map_err(|e| e.to_string())?;
        fs::write(path, format!("{json}\n")).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn emit_output(args: &Args, eval_run: &EvalRun) -> Result<(), String> {
    let mut stdout = io::stdout().lock();
    if args.json {
        let json = serde_json::to_string_pretty(&eval_run.report).map_err(|e| e.to_string())?;
        writeln!(stdout, "{json}").map_err(|e| e.to_string())?;
    } else {
        let summary = format_summary(eval_run);
        write!(stdout, "{summary}").map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn format_summary(eval_run: &EvalRun) -> String {
    let report = &eval_run.report;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "mw-evals ({}): {} tasks, deterministic={}, judge={}",
        report.suite.as_str(),
        report.tasks.len(),
        if report.deterministic_passed {
            "pass"
        } else {
            "fail"
        },
        match report.judge_passed {
            Some(true) => "pass",
            Some(false) => "fail",
            None => "skipped",
        },
    );
    for (name, stage) in &report.stages {
        let judge_part = stage.mean_judge_score.map_or_else(
            || "judge: n/a".to_owned(),
            |score| {
                let threshold = stage.judge_threshold.unwrap_or(0.0);
                format!("judge: {score:.2} (min {threshold:.2})")
            },
        );
        let _ = writeln!(
            out,
            "  {name:<10} det={:.0}% ({} tasks) · {judge_part} · latency={:.0}ms",
            stage.deterministic_pass_rate * 100.0,
            stage.task_count,
            stage.mean_latency_ms,
        );
    }
    if let Some(cmp) = &eval_run.comparison {
        let _ = writeln!(
            out,
            "  baseline   {} ({} regressions)",
            if cmp.passed { "ok" } else { "regressed" },
            cmp.regressions.len()
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::utc_rfc3339;

    #[test]
    fn formats_epoch_and_leap_day_as_rfc3339_utc() {
        assert_eq!(utc_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc_rfc3339(1_764_720_000), "2025-12-03T00:00:00Z");
        assert_eq!(utc_rfc3339(1_764_806_399), "2025-12-03T23:59:59Z");
    }
}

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

    /// Timestamp recorded in the generated report/baseline.
    #[arg(long, default_value = "2026-12-03T00:00:00Z")]
    recorded_at: String,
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
        recorded_at: args.recorded_at.clone(),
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

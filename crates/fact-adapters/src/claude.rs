//! The `claude-code-action` agent adapter (`docs/specs/0004-providers.md#claude-code-action`).
//!
//! The action runs as one step of the stage job, so a run is the workflow run of that job and
//! the stage has its result when the step ends. This module holds what the stage job computes
//! for the step ([`inputs`]), the run-time half of the agent traits over the workflow runs of
//! the repository ([`ClaudeCodeAction`]), and what the job leaves for the finish job
//! ([`collect`]).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use serde_json::Value;

use crate::capability::{Capability, CapabilityLevel, CapabilitySet, ProviderKind};
use crate::github::GitHubClient;
use crate::http::Method;
use crate::model::{
    AgentStage, Dispatch, ProviderError, RunCx, RunRef, RunStatus, TaskContext, WriteAccess,
};
use crate::provider::{AgentProvider, Provider};

/// The adapter id.
pub const ADAPTER: &str = "claude-code-action";

/// The directory the job uploads and the finish job downloads.
pub const RESULT_DIR: &str = ".fact/result";

/// What the stage job asks the step to do.
#[derive(Debug, Clone, Copy)]
pub struct Plan<'a> {
    /// The model, or empty when the action picks.
    pub model: &'a str,
    /// The tools the agent may use, or none when the file does not restrict them.
    pub tools: &'a [String],
    /// `limits.max-turns`.
    pub max_turns: Option<u32>,
    /// `limits.budget`, in cents.
    pub budget_cents: Option<u64>,
    /// The JSON Schema of the result document.
    pub schema: &'a Value,
    /// The login of the factory's identity, for example `acme-web-factory[bot]`.
    pub factory_login: &'a str,
}

/// The values of the step's `with:` inputs that depend on the stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inputs {
    /// `claude_args`.
    pub claude_args: String,
    /// `allowed_bots`: exactly the factory's own login.
    pub allowed_bots: String,
}

/// Computes the inputs of the step.
///
/// # Errors
///
/// A factory login that is empty or that is a wildcard: the action would then run for a bot that
/// the factory does not control.
pub fn inputs(plan: &Plan<'_>) -> Result<Inputs, ProviderError> {
    let login = plan.factory_login.trim();
    if login.is_empty() || login.contains('*') {
        return Err(ProviderError::Failed {
            reason: format!("`allowed_bots` must name the factory's own login, not `{login}`"),
        });
    }
    let mut args = Vec::new();
    if !plan.model.is_empty() && !plan.model.eq_ignore_ascii_case("inherit") {
        args.push(format!("--model {}", quote(plan.model)));
    }
    if !plan.tools.is_empty() {
        args.push(format!("--allowedTools {}", quote(&plan.tools.join(","))));
    }
    if let Some(turns) = plan.max_turns {
        args.push(format!("--max-turns {turns}"));
    }
    if let Some(cents) = plan.budget_cents {
        args.push(format!("--max-budget-usd {}", dollars(cents)));
    }
    args.push(format!(
        "--json-schema {}",
        quote(
            &serde_json::to_string(plan.schema).map_err(|error| ProviderError::Failed {
                reason: error.to_string(),
            })?
        )
    ));
    Ok(Inputs {
        claude_args: args.join(" "),
        allowed_bots: login.to_owned(),
    })
}

fn dollars(cents: u64) -> String {
    let (whole, part) = (cents / 100, cents % 100);
    if part == 0 {
        whole.to_string()
    } else if part % 10 == 0 {
        format!("{whole}.{}", part / 10)
    } else {
        format!("{whole}.{part:02}")
    }
}

/// Quotes one argument the way the action reads `claude_args`: words split like a shell, and
/// single quotes keep their content as it is.
fn quote(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.-/:=,@".contains(c));
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// How the job's step ended, as the action reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conclusion {
    /// The action finished.
    Success,
    /// The action failed.
    Failure,
    /// The action reported nothing, or something else.
    Unknown,
}

impl Conclusion {
    /// Reads the action's `conclusion` output.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        match text.trim() {
            "success" => Self::Success,
            "failure" => Self::Failure,
            _ => Self::Unknown,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Unknown => "unknown",
        }
    }
}

/// Writes what the finish job reads: the conclusion and, when the action returned one, the
/// structured output. Nothing is validated here; the finish job validates the document against
/// the file's `outputs` before it applies anything.
///
/// # Errors
///
/// The directory or a file cannot be written.
pub fn collect(directory: &Path, conclusion: &str, structured_output: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(directory)?;
    std::fs::write(
        directory.join("conclusion"),
        Conclusion::parse(conclusion).name(),
    )?;
    let output = directory.join("result.json");
    if structured_output.trim().is_empty() {
        match std::fs::remove_file(&output) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        return Ok(());
    }
    std::fs::write(output, structured_output)
}

/// The capability table of this adapter.
#[must_use]
pub fn capabilities() -> CapabilitySet {
    let declared = Capability::for_kind(ProviderKind::Agents).map(|capability| {
        let level = match capability {
            Capability::Provision | Capability::DriftRead => CapabilityLevel::Unsupported,
            Capability::DispatchIdempotent | Capability::Followup => CapabilityLevel::Emulated,
            _ => CapabilityLevel::Native,
        };
        (capability, level)
    });
    CapabilitySet::new(ProviderKind::Agents, declared)
        .unwrap_or_else(|_| CapabilitySet::uniform(ProviderKind::Agents, CapabilityLevel::Native))
}

#[derive(Debug, Default)]
struct Ledger {
    runs: BTreeMap<String, RunRef>,
    started: BTreeMap<String, usize>,
    followups: Vec<(RunRef, String)>,
}

/// The agent traits over the workflow runs of one repository.
#[derive(Debug)]
pub struct ClaudeCodeAction {
    client: GitHubClient,
    owner: String,
    repo: String,
    current: Option<RunRef>,
    capabilities: CapabilitySet,
    ledger: Mutex<Ledger>,
}

impl ClaudeCodeAction {
    /// The workflow runs of `owner/repo`. `current` is the run of the job that is executing, from
    /// `GITHUB_RUN_ID`, or `None` outside a job.
    #[must_use]
    pub fn new(client: GitHubClient, owner: &str, repo: &str, current: Option<&str>) -> Self {
        Self {
            client,
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            current: current.map(RunRef::new),
            capabilities: capabilities(),
            ledger: Mutex::new(Ledger::default()),
        }
    }

    /// How many runs `dispatch` registered for `key`.
    #[must_use]
    pub fn runs_started(&self, key: &str) -> usize {
        self.ledger().started.get(key).copied().unwrap_or(0)
    }

    /// The follow-up messages that were sent, oldest first. The next attempt of the stage puts
    /// them in its prompt.
    #[must_use]
    pub fn followups(&self) -> Vec<(RunRef, String)> {
        self.ledger().followups.clone()
    }

    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn path(&self, run: &RunRef, tail: &str) -> String {
        format!(
            "/repos/{}/{}/actions/runs/{}{tail}",
            self.owner,
            self.repo,
            run.as_str()
        )
    }
}

impl Provider for ClaudeCodeAction {
    fn id(&self) -> &str {
        ADAPTER
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Agents
    }

    fn capabilities(&self) -> &CapabilitySet {
        &self.capabilities
    }
}

impl AgentProvider for ClaudeCodeAction {
    fn prepare(&self, stage: &AgentStage, task: &TaskContext) -> Result<Dispatch, ProviderError> {
        self.require(Capability::OutputsProposed)?;
        if stage.limits.timeout.is_some() {
            self.require(Capability::LimitsTimeout)?;
        }
        if stage.limits.max_turns.is_some() {
            self.require(Capability::LimitsMaxTurns)?;
        }
        if stage.limits.budget_cents.is_some() {
            self.require(Capability::LimitsBudget)?;
        }
        Ok(Dispatch {
            key: format!(
                "{}:{}:{}",
                task.task.as_str(),
                stage.stage.as_str(),
                task.attempt
            ),
            prompt: stage.prompt.clone(),
            branch: format!("fact/{}-{}", task.task.as_str(), stage.stage.as_str()).to_lowercase(),
            limits: stage.limits,
            write_access: WriteAccess::ProposeOnly,
        })
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the trait is async; this adapter registers the run of the current job in memory"
    )]
    async fn dispatch(&self, _cx: &RunCx, dispatch: &Dispatch) -> Result<RunRef, ProviderError> {
        self.require(Capability::Dispatch)?;
        if let Some(existing) = self.ledger().runs.get(&dispatch.key).cloned() {
            self.require(Capability::DispatchIdempotent)?;
            return Ok(existing);
        }
        let run = self.current.clone().ok_or_else(|| ProviderError::Failed {
            reason: "the action runs inside a workflow job, and GITHUB_RUN_ID is not set"
                .to_owned(),
        })?;
        let mut ledger = self.ledger();
        ledger.runs.insert(dispatch.key.clone(), run.clone());
        *ledger.started.entry(dispatch.key.clone()).or_default() += 1;
        Ok(run)
    }

    async fn status(&self, _cx: &RunCx, run: &RunRef) -> Result<RunStatus, ProviderError> {
        self.require(Capability::Status)?;
        let path = self.path(run, "");
        let found: Value = self
            .client
            .get_json(&path)
            .await
            .map_err(|error| failure(&error, &format!("run {}", run.as_str())))?;
        Ok(status_of(&found))
    }

    async fn cancel(&self, _cx: &RunCx, run: &RunRef) -> Result<(), ProviderError> {
        self.require(Capability::Cancel)?;
        let path = self.path(run, "/cancel");
        match self.client.request(Method::Post, &path, None).await {
            Ok(_) => Ok(()),
            Err(error) if error.status() == Some(409) => Ok(()),
            Err(error) => Err(failure(&error, &format!("run {}", run.as_str()))),
        }
    }

    async fn followup(
        &self,
        cx: &RunCx,
        run: &RunRef,
        message: &str,
    ) -> Result<RunRef, ProviderError> {
        self.require(Capability::Followup)?;
        self.status(cx, run).await?;
        self.ledger()
            .followups
            .push((run.clone(), message.to_owned()));
        Ok(run.clone())
    }
}

fn status_of(run: &Value) -> RunStatus {
    let text = |key: &str| run.get(key).and_then(Value::as_str).unwrap_or_default();
    if text("status") != "completed" {
        return RunStatus::Active;
    }
    match text("conclusion") {
        "success" => RunStatus::Finished,
        "cancelled" => RunStatus::Cancelled,
        other => RunStatus::Failed(if other.is_empty() {
            "the run ended without a conclusion".to_owned()
        } else {
            other.to_owned()
        }),
    }
}

fn failure(error: &crate::github::GitHubError, what: &str) -> ProviderError {
    if error.status() == Some(404) {
        return ProviderError::NotFound {
            what: what.to_owned(),
        };
    }
    ProviderError::Failed {
        reason: error.to_string(),
    }
}

#[cfg(test)]
mod tests;

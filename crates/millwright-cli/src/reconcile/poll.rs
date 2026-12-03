//! Asking the provider of a running stage where its agent run stands
//! (`docs/specs/0005-state-and-reconcile.md`, "Reconcile").
//!
//! `mw reconcile` asks only through [`Poll`]. [`AgentPoll`] answers it from any
//! [`AgentProvider`]. [`Providers`] is the poller of `mw reconcile`: it serves the provider that
//! the agent file of each stage names. [`NoPoll`] asks nobody.

use millwright_adapters::claude::ClaudeCodeAction;
use millwright_adapters::cursor::{CursorAgents, CursorClient};
use millwright_adapters::github::GitHubClient;
use millwright_adapters::secret::SecretString;
use millwright_adapters::{AgentProvider, ProviderError, RunCx, RunRef, RunStatus};
use millwright_config::plan::FactoryShape;
use millwright_run::reconcile::{PollTarget, Polled};

use crate::auth::AuthDeps;

const CLAUDE: &str = "claude-code-action";
const CURSOR: &str = "cursor";
const CURSOR_KEY: &str = "MW_CURSOR_API_KEY";

/// Where an agent run stands, and how to stop it.
pub(crate) trait Poll {
    /// The state of the run, or `None` when this poller cannot say: the provider is not one it
    /// serves, the provider cannot report status, or the provider does not know the run.
    async fn status(
        &self,
        cx: &RunCx,
        target: &PollTarget<'_>,
    ) -> Result<Option<Polled>, ProviderError>;

    /// Stops the run. Stopping a stopped run, or a run this poller does not serve, changes
    /// nothing.
    async fn cancel(&self, cx: &RunCx, target: &PollTarget<'_>) -> Result<(), ProviderError>;
}

/// Asks nobody. Every task keeps the decision that its deadline and its events give.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct NoPoll;

#[cfg(test)]
impl Poll for NoPoll {
    fn status(
        &self,
        _cx: &RunCx,
        _target: &PollTarget<'_>,
    ) -> impl Future<Output = Result<Option<Polled>, ProviderError>> {
        std::future::ready(Ok(None))
    }

    fn cancel(
        &self,
        _cx: &RunCx,
        _target: &PollTarget<'_>,
    ) -> impl Future<Output = Result<(), ProviderError>> {
        std::future::ready(Ok(()))
    }
}

/// The agent provider of one provider name, such as `cursor`: it serves the runs whose stage
/// record names that provider and no others.
#[derive(Debug)]
pub(crate) struct AgentPoll<'a, A> {
    /// The provider as the agent file names it.
    pub(crate) provider: &'a str,
    pub(crate) agent: &'a A,
}

impl<A: AgentProvider> Poll for AgentPoll<'_, A> {
    async fn status(
        &self,
        cx: &RunCx,
        target: &PollTarget<'_>,
    ) -> Result<Option<Polled>, ProviderError> {
        if target.provider != self.provider {
            return Ok(None);
        }
        match self.agent.status(cx, &RunRef::new(target.run)).await {
            Ok(RunStatus::Active) => Ok(Some(Polled::Active)),
            Ok(RunStatus::Finished) => Ok(Some(Polled::Finished)),
            Ok(RunStatus::Failed(why)) => Ok(Some(Polled::Failed(why))),
            Ok(RunStatus::Cancelled) => Ok(Some(Polled::Cancelled)),
            Err(
                ProviderError::Unsupported { .. }
                | ProviderError::Manual { .. }
                | ProviderError::NotFound { .. },
            ) => Ok(None),
            Err(other) => Err(other),
        }
    }

    async fn cancel(&self, cx: &RunCx, target: &PollTarget<'_>) -> Result<(), ProviderError> {
        if target.provider != self.provider {
            return Ok(());
        }
        match self.agent.cancel(cx, &RunRef::new(target.run)).await {
            Err(ProviderError::NotFound { .. }) => Ok(()),
            other => other,
        }
    }
}

/// The providers that stages name, as one poller: it picks the provider of the stage that a run
/// belongs to.
///
/// The Claude action's runs are workflow runs of the repository, which the job's token reads. A
/// Cursor run needs the API key that the agent file names, and the reconcile job holds no secret
/// unless the workflow gives it one: without the key a Cursor run gets no answer, and the task
/// keeps the decision that its deadline gives.
pub(crate) struct Providers<'a> {
    client: GitHubClient,
    owner: String,
    repo: String,
    /// Each stage that runs on Cursor, with the name of the variable that holds its key.
    cursor_keys: Vec<(String, String)>,
    deps: &'a AuthDeps,
}

impl<'a> Providers<'a> {
    pub(crate) fn new(
        client: &GitHubClient,
        owner: &str,
        repo: &str,
        shape: &FactoryShape,
        deps: &'a AuthDeps,
    ) -> Self {
        let cursor_keys = shape
            .agents
            .iter()
            .filter(|agent| agent.provider == CURSOR && !agent.automation)
            .map(|agent| {
                let name = agent
                    .credentials
                    .iter()
                    .find(|(key, _)| key == "api-key")
                    .map_or_else(|| CURSOR_KEY.to_owned(), |(_, name)| name.clone());
                (agent.id.clone(), name)
            })
            .collect();
        Self {
            client: client.duplicate(),
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            cursor_keys,
            deps,
        }
    }

    fn claude(&self) -> ClaudeCodeAction {
        ClaudeCodeAction::new(self.client.duplicate(), &self.owner, &self.repo, None)
    }

    /// The Cursor agents of the stage, when the job has the key of the stage.
    fn cursor(&self, stage: &str) -> Result<Option<CursorAgents>, ProviderError> {
        let Some((_, name)) = self.cursor_keys.iter().find(|(id, _)| id == stage) else {
            return Ok(None);
        };
        let Some(key) = self.deps.env.var(name).filter(|key| !key.trim().is_empty()) else {
            return Ok(None);
        };
        let secret = SecretString::new(key);
        let client = match self.deps.transport.clone() {
            Some(transport) => CursorClient::with_transport(secret, transport),
            None => CursorClient::new(secret).map_err(|error| ProviderError::Failed {
                reason: format!("the HTTP stack failed: {error}"),
            })?,
        };
        let url = format!("https://github.com/{}/{}", self.owner, self.repo);
        Ok(Some(CursorAgents::new(client, &url)))
    }
}

impl Poll for Providers<'_> {
    async fn status(
        &self,
        cx: &RunCx,
        target: &PollTarget<'_>,
    ) -> Result<Option<Polled>, ProviderError> {
        match target.provider {
            CLAUDE => {
                let agent = self.claude();
                AgentPoll {
                    provider: CLAUDE,
                    agent: &agent,
                }
                .status(cx, target)
                .await
            }
            CURSOR => match self.cursor(target.stage)? {
                Some(agent) => {
                    AgentPoll {
                        provider: CURSOR,
                        agent: &agent,
                    }
                    .status(cx, target)
                    .await
                }
                None => Ok(None),
            },
            _ => Ok(None),
        }
    }

    async fn cancel(&self, cx: &RunCx, target: &PollTarget<'_>) -> Result<(), ProviderError> {
        match target.provider {
            CLAUDE => {
                let agent = self.claude();
                AgentPoll {
                    provider: CLAUDE,
                    agent: &agent,
                }
                .cancel(cx, target)
                .await
            }
            CURSOR => match self.cursor(target.stage)? {
                Some(agent) => {
                    AgentPoll {
                        provider: CURSOR,
                        agent: &agent,
                    }
                    .cancel(cx, target)
                    .await
                }
                None => Ok(()),
            },
            _ => Ok(()),
        }
    }
}

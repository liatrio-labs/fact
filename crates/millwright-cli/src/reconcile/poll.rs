//! Asking the provider of a running stage where its agent run stands
//! (`docs/specs/0005-state-and-reconcile.md`, "Reconcile").
//!
//! `mw reconcile` asks only through [`Poll`]. [`AgentPoll`] answers it from any
//! [`AgentProvider`]. `mw reconcile` uses [`NoPoll`] until the stage runner hands it the
//! provider of each stage.

use millwright_adapters::{AgentProvider, ProviderError, RunCx, RunRef, RunStatus};
use millwright_run::reconcile::{PollTarget, Polled};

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
#[derive(Debug, Clone, Copy)]
pub(crate) struct NoPoll;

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
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the stage-runner wiring passes the agent provider of each stage to reconcile"
    )
)]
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

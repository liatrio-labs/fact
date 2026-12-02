//! Layer 6, semantics (`docs/specs/0002-agent-files.md`, "Validation layers"): the checks that
//! need more than the shape of one value. References resolve, secret references have the
//! reference form, and prompt bodies and hook templates compile in strict mode.
//!
//! The token-shape scan (`MW0202`) belongs to the same family but runs first, over every file,
//! because a credential that is committed must be reported even when another layer would stop
//! the run.

mod profile;
mod secrets;
mod template;
mod tokens;
mod uses;

pub(crate) use profile::unresolved_profile;
pub(crate) use tokens::scan;

use millwright_diag::Diagnostic;

use crate::agent::AgentFile;
use crate::factory::FactoryFile;
use crate::graph::Graph;
use crate::inherit::EffectiveAgent;

/// Layer 6 over the parsed files, once the graph rules pass.
#[must_use]
pub(crate) fn check(
    agents: &[AgentFile],
    effective: &[EffectiveAgent],
    factory: Option<&FactoryFile>,
    graph: &Graph,
) -> Vec<Diagnostic> {
    let mut findings = Vec::new();
    if let Some(factory) = factory {
        findings.extend(secrets::check_factory(factory));
    }
    for agent in agents {
        findings.extend(secrets::check_agent(agent));
    }
    for (agent, settings) in agents.iter().zip(effective) {
        findings.extend(template::check_agent(agent, settings, graph, effective));
    }
    if let Some(factory) = factory {
        findings.extend(template::check_factory(factory));
    }
    findings
}

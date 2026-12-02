//! Layer 7 of `mw validate`, the security lint (`docs/specs/0007-security.md`).
//!
//! The lint reads a factory that passed layers 1 to 6 and reports the designs that are unsafe
//! by themselves: the lethal trifecta in one agent, an intake that trusts anyone, a prompt that
//! renders untrusted text, and the settings that remove a limit or a guard. Every finding has
//! a code `MW-S0nn` that `mw explain` documents.
//!
//! A team can accept a risk under `security.accept` in `_factory.md`, with a reason and an
//! expiry date. While the acceptance holds, the finding it covers is left out of the report and
//! listed in [`Outcome::accepted`] instead.
//!
//! These rules need only the files, plus two facts that the files do not state: who can see the
//! repository and today's date. The caller supplies them in a [`Context`]. Rules that need to
//! ask GitHub (`MW-S009`, `MW-S010`, `MW-S017`) are not here. `MW-S014` reads only the
//! reference, `scope: org-all`, so it is here.

mod accept;
mod context;
mod legs;
mod org_secrets;
mod prompt;
mod settings;
mod stage;
mod world;

use millwright_diag::Diagnostic;

pub use accept::Accepted;
pub use context::{Context, Visibility};

use crate::agent::AgentFile;
use crate::factory::FactoryFile;
use crate::graph::Graph;
use crate::inherit::EffectiveAgent;
use crate::policy::Facts;
use world::{Raised, World};

/// Which legs of the lethal trifecta an agent file has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentLegs {
    /// The agent id.
    pub agent: String,
    /// Whether it reads untrusted input.
    pub untrusted: bool,
    /// Whether it can read private data.
    pub private: bool,
    /// Whether it can communicate outside the repository.
    pub external: bool,
}

/// What the lint found.
#[derive(Debug, Default)]
pub struct Outcome {
    /// The findings, with the ones that an acceptance covers left out.
    pub findings: Vec<Diagnostic>,
    /// The acceptances in force, with how many findings each one covered.
    pub accepted: Vec<Accepted>,
    /// The legs of each agent, in file name order.
    pub legs: Vec<AgentLegs>,
}

/// Runs the lint over a factory that passed the earlier layers.
#[must_use]
pub(crate) fn run(
    agents: &[AgentFile],
    effective: &[EffectiveAgent],
    factory: Option<&FactoryFile>,
    graph: &Graph,
    facts: &Facts,
    context: Context,
) -> Outcome {
    let world = World::new(agents, effective, factory, graph, facts, context);
    let legs = legs::compute(&world);

    let mut raised: Vec<Raised> = Vec::new();
    raised.extend(legs::check(&world, &legs));
    raised.extend(settings::intake_permission(&world));
    raised.extend(settings::comment_sources(&world));
    raised.extend(settings::bot_wildcards(&world));
    raised.extend(stage::untrusted_code_with_secrets(&world));
    raised.extend(stage::unused_secrets(&world));
    raised.extend(settings::setup_actions(&world));
    raised.extend(stage::unguarded_pull_requests(&world));
    raised.extend(prompt::unmarked_text(&world));
    raised.extend(stage::unbounded_limits(&world));
    raised.extend(settings::run_cap(&world));
    raised.extend(stage::protected_labels(&world));
    raised.extend(stage::direct_writers(&world));
    raised.extend(org_secrets::org_wide(&world));

    let mut acceptances = accept::read(&world, context.today);
    let mut findings = Vec::new();
    for finding in raised {
        if !acceptances.covers(&finding, context.today) {
            findings.push(finding.diagnostic);
        }
    }
    findings.append(&mut acceptances.findings);

    Outcome {
        findings,
        accepted: acceptances.in_force(context.today),
        legs: world
            .members()
            .filter_map(|member| {
                let found = legs.get(&member.agent.id)?;
                Some(AgentLegs {
                    agent: member.agent.id.clone(),
                    untrusted: !found.untrusted.is_empty(),
                    private: !found.private.is_empty(),
                    external: !found.external.is_empty(),
                })
            })
            .collect(),
    }
}

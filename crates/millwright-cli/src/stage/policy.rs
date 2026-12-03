//! The re-check of the org policy that `mw run stage` makes before a stage starts
//! (`docs/specs/0008-guardrails.md`). It reads the policy that `millwright.lock` records and
//! evaluates it against the factory files of the job's commit, so a factory that was changed
//! without `mw apply` stops here. It is defense in depth: the required check on the code host is
//! the enforcement.

use millwright_diag::Severity;

use super::{PhaseRunArgs, StageEnv};
use crate::lockfile::{self, OnDisk};
use crate::policy;

/// The reason that a stage fails with when the policy is broken.
const REASON: &str = "policy";

/// `Err` with the summary of the stage when the recorded policy is read and broken. A factory
/// with no recorded policy, one applied with `--ignore-policy`, a policy that is not covering the
/// factory, and a policy that cannot be read all pass: the last because the token of a job reaches
/// only the factory repository, so the file of an organization repository may be out of reach.
pub(super) fn recheck(ctx: &PhaseRunArgs<'_>, env: &StageEnv<'_>) -> Result<(), String> {
    let Some(facts) = ctx.facts else {
        return Ok(());
    };
    let Ok(OnDisk::Found { lock, .. }) = lockfile::read(&ctx.found.dir) else {
        return Ok(());
    };
    let Some(recorded) = lock.policy.filter(|policy| !policy.ignored) else {
        return Ok(());
    };
    let Some(source) = recorded.source else {
        return Ok(());
    };
    let mut global = ctx.global.clone();
    global.repo = Some(format!("{}/{}", ctx.repo.owner(), ctx.repo.name()));
    let (outcome, _) = policy::evaluate_factory(
        &ctx.found.dir,
        facts,
        Some(&source),
        false,
        &global,
        ctx.deps,
        Some(env.client),
    );
    summary_of(&outcome.findings)
}

fn summary_of(findings: &[millwright_diag::Diagnostic]) -> Result<(), String> {
    let broken: Vec<&str> = findings
        .iter()
        .filter(|finding| finding.severity() == Severity::Error)
        .map(millwright_diag::Diagnostic::summary)
        .collect();
    if broken.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{REASON}: the factory breaks the org policy ({}); fix it and run `mw apply`",
        broken.join("; ")
    ))
}

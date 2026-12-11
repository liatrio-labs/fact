//! Layer 8: evaluates a policy against the facts of a factory. A pure function: the date, the
//! repository, and the `fact` versions come in as arguments.

use fact_diag::{Diagnostic, Severity, codes};
use semver::Version;

use super::date::Date;
use super::facts::{Facts, Seen};
use super::model::{Field, Observed, Policy, Rule, Scope, Stance, Waiver};
use super::repo::RepoName;

/// What the evaluation needs to know about the world.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    /// The repository that holds the factory directory, when fact knows it.
    pub home: Option<&'a RepoName>,
    /// The repositories that the factory targets besides the home repository.
    pub targets: &'a [RepoName],
    /// Today, in UTC.
    pub today: Date,
    /// The running `fact`.
    pub fact: &'a Version,
    /// The `fact` version that `fact.lock` records, when there is a lock.
    pub lock: Option<&'a Version>,
}

/// The outcome of evaluating one policy.
#[derive(Debug, Default)]
pub struct Evaluation {
    /// Whether the policy covers the factory. A policy that does not cover it adds no findings.
    pub covered: bool,
    /// The findings: version, expired waivers, and rule violations.
    pub findings: Vec<Diagnostic>,
    /// The waivers that are honored for this factory today.
    pub waivers: Vec<Waiver>,
}

/// Evaluates `policy` against `facts`.
#[must_use]
pub fn evaluate(policy: &Policy, facts: &Facts, context: &Context<'_>) -> Evaluation {
    let repos: Vec<RepoName> = context
        .home
        .into_iter()
        .chain(context.targets)
        .cloned()
        .collect();
    if !policy.covers(&repos) {
        return Evaluation::default();
    }
    let mine: Vec<&Waiver> = policy
        .waivers
        .iter()
        .filter(|waiver| context.home == Some(&waiver.repo))
        .collect();

    let mut findings = version_findings(policy, context);
    findings.extend(
        mine.iter()
            .filter(|waiver| !waiver.is_live(context.today))
            .map(|waiver| expired(policy, waiver)),
    );
    for rule in &policy.rules {
        for (agent, seen) in observations(rule.field, facts) {
            if rule.test.holds(&seen.value) || is_waived(&mine, rule, agent, context.today) {
                continue;
            }
            findings.push(violation(policy, facts, rule, agent, &seen, context.today));
        }
    }
    Evaluation {
        covered: true,
        findings,
        waivers: mine
            .into_iter()
            .filter(|waiver| waiver.is_live(context.today))
            .cloned()
            .collect(),
    }
}

fn observations(field: Field, facts: &Facts) -> Vec<(Option<&str>, Seen)> {
    match field.scope() {
        Scope::Factory => vec![(None, facts.budget_per_day.clone())],
        Scope::Agent => facts
            .agents
            .iter()
            .map(|agent| {
                let seen = match field {
                    Field::AgentProvider => &agent.provider,
                    Field::AgentModel => &agent.model,
                    _ => &agent.budget,
                };
                (Some(agent.id.as_str()), seen.clone())
            })
            .collect(),
        Scope::Graph => facts
            .agents
            .iter()
            .filter_map(|agent| {
                let request = agent.pull_request.as_ref()?;
                let seen = Seen {
                    value: Observed::Bool(request.guarded),
                    at: Some(request.at.clone()),
                    unwritten: false,
                };
                Some((Some(agent.id.as_str()), seen))
            })
            .collect(),
    }
}

fn is_waived(waivers: &[&Waiver], rule: &Rule, agent: Option<&str>, today: Date) -> bool {
    waivers.iter().any(|waiver| {
        waiver.rule == rule.id
            && waiver.is_live(today)
            && waiver
                .agent
                .as_deref()
                .is_none_or(|waived| Some(waived) == agent)
    })
}

fn version_findings(policy: &Policy, context: &Context<'_>) -> Vec<Diagnostic> {
    let Some((requirement, range)) = &policy.fact_version else {
        return Vec::new();
    };
    [("the running fact", Some(context.fact)), ("fact.lock", context.lock)]
        .into_iter()
        .filter_map(|(what, version)| Some((what, version?)))
        .filter(|(_, version)| !requirement.matches(version))
        .map(|(what, version)| {
            policy
                .source
                .finding(
                    &codes::MW0506,
                    format!(
                        "{what} is {version}, which is outside {}/fact-version {requirement}",
                        policy.name
                    ),
                    range.clone(),
                )
                .help("install a version in the range (`fact self update`), or ask the policy owner to widen it")
        })
        .collect()
}

fn expired(policy: &Policy, waiver: &Waiver) -> Diagnostic {
    let scope = waiver
        .agent
        .as_ref()
        .map_or_else(String::new, |agent| format!(" and agent `{agent}`"));
    policy
        .source
        .finding(
            &codes::MW0504,
            format!(
                "the waiver of {}/{} for {}{scope} expired on {}",
                policy.name, waiver.rule, waiver.repo, waiver.expires
            ),
            waiver.at.clone(),
        )
        .note("an expired waiver is not honored, so the rule is checked again")
        .help("fix the violation, or ask the policy owner for a new waiver with a new expiry")
}

fn violation(
    policy: &Policy,
    facts: &Facts,
    rule: &Rule,
    agent: Option<&str>,
    seen: &Seen,
    today: Date,
) -> Diagnostic {
    let subject = agent.map_or_else(|| "the factory".to_owned(), |agent| format!("`{agent}`"));
    let severity = rule.stance.severity(today);
    let mut finding = Diagnostic::new(
        &codes::MW0500,
        format!("{subject} breaks policy rule {}/{}", policy.name, rule.id),
    )
    .with_severity(severity);
    if let Some(place) = &seen.at {
        finding = finding.at(facts.location(place, &rule.test.requirement()));
    }
    let default = if seen.unwritten && seen.value != Observed::Unset {
        " (the built-in default)"
    } else {
        ""
    };
    finding = finding
        .note(format!(
            "`{}` is {}{default}",
            rule.field.name(),
            seen.value
        ))
        .note(format!("policy {}", policy.source.path));
    if severity == Severity::Warning {
        finding = finding.note(match rule.stance {
            Stance::EnforceFrom(date) => format!("a warning until {date}; an error from that day"),
            _ => "a warning only: the rule has `mode: warn`".to_owned(),
        });
    }
    finding
        .help("change the setting, or ask the policy owner for a waiver (see the policy's notes)")
}

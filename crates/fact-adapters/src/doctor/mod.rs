//! The checks of `fact doctor` (`docs/specs/0003-cli-ux.md`, "`fact doctor`").
//!
//! A check is one line with a status and, when it is not `ok`, a fix. This module holds the
//! neutral types and the checks that need no remote system. The GitHub checks are in
//! [`github`]. They are pure functions over the state that [`state`] reads, so the same input
//! always gives the same lines.

pub mod codeowners;
pub mod fnmatch;
pub mod github;
pub mod state;

use serde::Serialize;

/// The result of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// The check passed.
    Ok,
    /// The factory works, and a person should look.
    Warn,
    /// The factory cannot work until the problem is fixed.
    Fail,
    /// The check did not run, for example under `--offline`.
    Skip,
}

impl Status {
    /// The word that the human output shows.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "fail",
            Self::Skip => "skip",
        }
    }
}

/// One line of the doctor report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    /// A stable id, for example `github.branch-rules`. Scripts can match on it.
    pub id: &'static str,
    /// The result.
    pub status: Status,
    /// One line that names the thing that was checked.
    pub summary: String,
    /// Facts that explain the line, one on each line.
    pub notes: Vec<String>,
    /// What to do, one step on each line. Empty for an `ok` check.
    pub fix: Vec<String>,
    /// The security lint rule behind the line, for example `MW-S009`.
    pub rule: Option<&'static str>,
}

impl Check {
    fn new(id: &'static str, status: Status, summary: impl Into<String>) -> Self {
        Self {
            id,
            status,
            summary: summary.into(),
            notes: Vec::new(),
            fix: Vec::new(),
            rule: None,
        }
    }

    /// A passed check.
    #[must_use]
    pub fn ok(id: &'static str, summary: impl Into<String>) -> Self {
        Self::new(id, Status::Ok, summary)
    }

    /// A check that found something to look at.
    #[must_use]
    pub fn warn(id: &'static str, summary: impl Into<String>) -> Self {
        Self::new(id, Status::Warn, summary)
    }

    /// A check that found a problem that stops the factory.
    #[must_use]
    pub fn fail(id: &'static str, summary: impl Into<String>) -> Self {
        Self::new(id, Status::Fail, summary)
    }

    /// A check that did not run.
    #[must_use]
    pub fn skip(id: &'static str, summary: impl Into<String>) -> Self {
        Self::new(id, Status::Skip, summary)
    }

    /// Adds one line that explains the result.
    #[must_use]
    pub fn note(mut self, line: impl Into<String>) -> Self {
        self.notes.push(line.into());
        self
    }

    /// Adds one line of advice.
    #[must_use]
    pub fn fix(mut self, line: impl Into<String>) -> Self {
        self.fix.push(line.into());
        self
    }

    /// Names the security lint rule that the line reports.
    #[must_use]
    pub const fn rule(mut self, rule: &'static str) -> Self {
        self.rule = Some(rule);
        self
    }
}

/// The checks of one `fact doctor` run, in the order that they print.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    /// The checks.
    pub checks: Vec<Check>,
}

impl Report {
    /// How many checks have `status`.
    #[must_use]
    pub fn count(&self, status: Status) -> usize {
        self.checks
            .iter()
            .filter(|check| check.status == status)
            .count()
    }

    /// Whether any check failed. `fact doctor` exits non-zero then.
    #[must_use]
    pub fn has_failure(&self) -> bool {
        self.count(Status::Fail) > 0
    }
}

/// How far the adapter of one agent enforces a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitSupport {
    /// The vendor enforces it.
    Native,
    /// fact enforces it with a deadline or with checks on reported usage.
    Emulated,
    /// Nothing enforces it.
    Unsupported,
}

/// A limit that an agent file sets, and how far its adapter enforces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitUse {
    /// The key under `limits`, for example `max-turns`.
    pub name: String,
    /// The enforcement.
    pub support: LimitSupport,
}

/// The kind of a secret reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReferenceKind {
    /// `{ secret: NAME }`.
    Secret,
    /// `{ variable: NAME }`.
    Variable,
}

/// The `scope` of a secret reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReferenceScope {
    /// No `scope` was written, so either store may hold the value.
    Unspecified,
    /// The repository store.
    Repo,
    /// The organization store.
    Org,
}

/// A secret or variable that an agent file names. It never holds the value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Reference {
    /// Secret or variable.
    pub kind: ReferenceKind,
    /// The name.
    pub name: String,
    /// The scope that the file wrote.
    pub scope: ReferenceScope,
}

/// What `fact doctor` needs to know about one agent after inheritance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentNeeds {
    /// The agent id.
    pub id: String,
    /// The provider name.
    pub provider: String,
    /// Whether the provider pushes with its own GitHub identity.
    pub pushes_with_own_identity: bool,
    /// Whether the agent has an `open-pr` output.
    pub opens_pull_request: bool,
    /// The limits that the team set.
    pub limits: Vec<LimitUse>,
    /// The secrets and variables that it names.
    pub references: Vec<Reference>,
}

/// What `fact doctor` needs to know about the factory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactoryNeeds {
    /// The factory directory as a path in the repository, for example `.fact/agents`.
    pub directory: String,
    /// The agents, in file name order.
    pub agents: Vec<AgentNeeds>,
    /// Token-only mode: pull requests are opened with the job's own `GITHUB_TOKEN`.
    pub token_only: bool,
}

/// The check on the limits of every agent. It needs no remote system. `fact validate` already
/// rejects a limit that a provider cannot enforce (`MW0415`), so the warning is a second line
/// of defence. The line also names the limits that fact enforces itself with a deadline.
#[must_use]
pub fn check_limits(factory: &FactoryNeeds) -> Check {
    let listed = |support: LimitSupport| -> Vec<(&AgentNeeds, &LimitUse)> {
        factory
            .agents
            .iter()
            .flat_map(|agent| agent.limits.iter().map(move |limit| (agent, limit)))
            .filter(|(_, limit)| limit.support == support)
            .collect()
    };
    let gaps: Vec<String> = listed(LimitSupport::Unsupported)
        .into_iter()
        .map(|(agent, limit)| {
            format!(
                "{} cannot enforce `{}` for `{}`",
                agent.provider, limit.name, agent.id
            )
        })
        .collect();
    if !gaps.is_empty() {
        return Check::warn("limits", format!("limits: {}", gaps.join("; "))).fix(
            "remove the limit, or choose a provider that enforces it (`fact validate` reports MW0415)",
        );
    }
    let emulated: Vec<String> = listed(LimitSupport::Emulated)
        .into_iter()
        .map(|(agent, limit)| format!("{} for {}", limit.name, agent.id))
        .collect();
    if emulated.is_empty() {
        return Check::ok(
            "limits",
            "limits: every limit that an agent sets is enforced by its adapter",
        );
    }
    Check::ok(
        "limits",
        format!(
            "limits: every limit that an agent sets is enforced by its adapter (emulated by fact: {})",
            emulated.join(", ")
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, provider: &str, limits: &[(&str, LimitSupport)]) -> AgentNeeds {
        AgentNeeds {
            id: id.to_owned(),
            provider: provider.to_owned(),
            pushes_with_own_identity: false,
            opens_pull_request: false,
            limits: limits
                .iter()
                .map(|(name, support)| LimitUse {
                    name: (*name).to_owned(),
                    support: *support,
                })
                .collect(),
            references: Vec::new(),
        }
    }

    fn factory(agents: Vec<AgentNeeds>) -> FactoryNeeds {
        FactoryNeeds {
            directory: ".fact/agents".to_owned(),
            agents,
            token_only: false,
        }
    }

    #[test]
    fn limits_are_ok_when_every_set_limit_is_enforced() {
        let check = check_limits(&factory(vec![agent(
            "coder",
            "claude-code-action",
            &[
                ("timeout", LimitSupport::Native),
                ("budget", LimitSupport::Emulated),
            ],
        )]));
        assert_eq!(check.status, Status::Ok);
        assert_eq!(check.fix.len(), 0);
    }

    #[test]
    fn emulated_limits_are_named_on_the_ok_line() {
        let check = check_limits(&factory(vec![
            agent("builder", "cursor", &[("timeout", LimitSupport::Emulated)]),
            agent("fixer", "cursor", &[("timeout", LimitSupport::Emulated)]),
        ]));
        assert_eq!(check.status, Status::Ok);
        assert_eq!(
            check.summary,
            "limits: every limit that an agent sets is enforced by its adapter (emulated by fact: timeout for builder, timeout for fixer)"
        );
    }

    #[test]
    fn limits_warn_for_each_limit_that_nothing_enforces() {
        let check = check_limits(&factory(vec![agent(
            "builder",
            "cursor",
            &[
                ("timeout", LimitSupport::Emulated),
                ("max-turns", LimitSupport::Unsupported),
                ("budget", LimitSupport::Unsupported),
            ],
        )]));
        assert_eq!(check.status, Status::Warn);
        assert_eq!(
            check.summary,
            "limits: cursor cannot enforce `max-turns` for `builder`; cursor cannot enforce `budget` for `builder`"
        );
        assert_eq!(check.fix.len(), 1);
    }

    #[test]
    fn a_report_counts_each_status() {
        let report = Report {
            checks: vec![
                Check::ok("a", "a"),
                Check::warn("b", "b"),
                Check::fail("c", "c"),
                Check::skip("d", "d"),
            ],
        };
        assert_eq!(report.count(Status::Ok), 1);
        assert_eq!(report.count(Status::Skip), 1);
        assert!(report.has_failure());
        assert!(!Report::default().has_failure());
    }
}

//! The parsed org policy (`docs/specs/0008-guardrails.md`). Every type here is already valid:
//! a rule's operator fits its field, and a date is a real date.

use std::fmt;
use std::ops::Range;

use fact_diag::Severity;
use semver::VersionReq;

use super::date::Date;
use super::repo::{RepoGlob, RepoName};
use crate::grammar::Amount;
use crate::source::Source;

/// The fields that a v0.1 rule may test. The list is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// `agent.provider`.
    AgentProvider,
    /// `agent.model`.
    AgentModel,
    /// `agent.limits.budget`.
    AgentBudget,
    /// `factory.limits.budget-per-day`.
    FactoryBudgetPerDay,
    /// `graph.approval-after-open-pr`.
    GraphApprovalAfterOpenPr,
}

/// What kind of value a field holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Text.
    Text,
    /// An amount in US dollars, or `none`.
    Amount,
    /// `true` or `false`.
    Bool,
}

/// What a field is evaluated on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Each agent file.
    Agent,
    /// The factory settings, once.
    Factory,
    /// Each agent file that opens a pull request, on the flow graph.
    Graph,
}

impl Field {
    /// Every field.
    pub const ALL: [Self; 5] = [
        Self::AgentProvider,
        Self::AgentModel,
        Self::AgentBudget,
        Self::FactoryBudgetPerDay,
        Self::GraphApprovalAfterOpenPr,
    ];

    /// The field with this name, as written in a policy file.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.name() == name)
    }

    /// The name, as written in a policy file.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AgentProvider => "agent.provider",
            Self::AgentModel => "agent.model",
            Self::AgentBudget => "agent.limits.budget",
            Self::FactoryBudgetPerDay => "factory.limits.budget-per-day",
            Self::GraphApprovalAfterOpenPr => "graph.approval-after-open-pr",
        }
    }

    /// The kind of value.
    #[must_use]
    pub const fn kind(self) -> Kind {
        match self {
            Self::AgentProvider | Self::AgentModel => Kind::Text,
            Self::AgentBudget | Self::FactoryBudgetPerDay => Kind::Amount,
            Self::GraphApprovalAfterOpenPr => Kind::Bool,
        }
    }

    /// What the field is evaluated on.
    #[must_use]
    pub const fn scope(self) -> Scope {
        match self {
            Self::AgentProvider | Self::AgentModel | Self::AgentBudget => Scope::Agent,
            Self::FactoryBudgetPerDay => Scope::Factory,
            Self::GraphApprovalAfterOpenPr => Scope::Graph,
        }
    }
}

/// The value of a field in a factory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observed {
    /// Nothing sets it, not even a built-in default.
    Unset,
    /// A text value.
    Text(String),
    /// An amount.
    Amount(Amount),
    /// A limit written as `none`.
    Unbounded,
    /// A yes or no.
    Bool(bool),
}

impl fmt::Display for Observed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unset => formatter.write_str("not set"),
            Self::Text(text) => formatter.write_str(text),
            Self::Amount(amount) => write!(formatter, "{amount}"),
            Self::Unbounded => formatter.write_str("none"),
            Self::Bool(value) => write!(formatter, "{value}"),
        }
    }
}

/// What `equals` compares with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operand {
    /// Text.
    Text(String),
    /// An amount.
    Amount(Amount),
    /// A yes or no.
    Bool(bool),
}

/// The one operator of a rule, with its operand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Test {
    /// The value equals the operand.
    Equals(Operand),
    /// The text is one of these.
    In(Vec<String>),
    /// The text is none of these.
    NotIn(Vec<String>),
    /// The amount is at most this. `none` fails.
    AtMost(Amount),
    /// The amount is at least this. `none` passes.
    AtLeast(Amount),
    /// The field is set.
    Required,
}

impl Test {
    /// Whether `seen` passes. A field that is not set fails every operator except `not-in`.
    #[must_use]
    pub fn holds(&self, seen: &Observed) -> bool {
        match (self, seen) {
            (Self::Required, Observed::Unset) => false,
            (Self::Equals(Operand::Text(want)), Observed::Text(have)) => want == have,
            (Self::Equals(Operand::Amount(want)), Observed::Amount(have)) => want == have,
            (Self::Equals(Operand::Bool(want)), Observed::Bool(have)) => want == have,
            (Self::In(list), Observed::Text(have)) => list.contains(have),
            (Self::NotIn(list), Observed::Text(have)) => !list.contains(have),
            (Self::Required | Self::NotIn(_), _) | (Self::AtLeast(_), Observed::Unbounded) => true,
            (Self::AtMost(cap), Observed::Amount(have)) => have <= cap,
            (Self::AtLeast(floor), Observed::Amount(have)) => have >= floor,
            _ => false,
        }
    }

    /// What the rule asks for, in words, for the label of a finding.
    #[must_use]
    pub fn requirement(&self) -> String {
        match self {
            Self::Equals(Operand::Text(text)) => format!("must be {text}"),
            Self::Equals(Operand::Amount(amount)) => format!("must be {amount}"),
            Self::Equals(Operand::Bool(value)) => format!("must be {value}"),
            Self::In(list) => format!("must be one of {}", list.join(", ")),
            Self::NotIn(list) => format!("must not be one of {}", list.join(", ")),
            Self::AtMost(cap) => format!("at most {cap} allowed"),
            Self::AtLeast(floor) => format!("at least {floor} required"),
            Self::Required => "must be set".to_owned(),
        }
    }
}

/// When a rule counts as an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stance {
    /// Always an error.
    Enforce,
    /// Always a warning.
    Warn,
    /// A warning before this date, an error from it.
    EnforceFrom(Date),
}

impl Stance {
    /// The severity of a violation on `today`.
    #[must_use]
    pub fn severity(self, today: Date) -> Severity {
        match self {
            Self::Enforce => Severity::Error,
            Self::EnforceFrom(date) if today >= date => Severity::Error,
            Self::Warn | Self::EnforceFrom(_) => Severity::Warning,
        }
    }
}

/// One rule of the policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// The unique id.
    pub id: String,
    /// The field that the rule tests.
    pub field: Field,
    /// The operator and its operand.
    pub test: Test,
    /// When a violation is an error.
    pub stance: Stance,
}

/// An exception to one rule, for one repository, and maybe one agent file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiver {
    /// The id of the rule that it excuses.
    pub rule: String,
    /// The repository that holds the factory.
    pub repo: RepoName,
    /// The agent file, when the waiver covers one.
    pub agent: Option<String>,
    /// Why, and who agreed. Never empty.
    pub reason: String,
    /// The last day that the waiver is honored, in UTC.
    pub expires: Date,
    /// Where the waiver is written, as a byte range in the policy file.
    pub at: Range<usize>,
}

impl Waiver {
    /// Whether the waiver is honored on `today`. It expires the day after `expires`.
    #[must_use]
    pub fn is_live(&self, today: Date) -> bool {
        today <= self.expires
    }
}

/// Which factories a policy covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliesTo {
    /// Repositories that are covered.
    pub repos: Vec<RepoGlob>,
    /// Repositories that are not, even when `repos` matches.
    pub exclude: Vec<RepoGlob>,
    /// A selector that the code host adapter evaluates. Not evaluated locally: fact applies the
    /// policy rather than skip a factory that it cannot check.
    pub custom_properties: Vec<(String, Vec<String>)>,
}

impl AppliesTo {
    /// Whether the repository is selected by `repos` and not by `exclude`.
    #[must_use]
    pub fn selects(&self, repo: &RepoName) -> bool {
        self.repos.iter().any(|glob| glob.matches(repo))
            && !self.exclude.iter().any(|glob| glob.matches(repo))
    }
}

/// A parsed policy file.
#[derive(Debug)]
pub struct Policy {
    /// The file, for the spans of findings. Its path is the label that findings show.
    pub source: Source,
    /// The policy name.
    pub name: String,
    /// The required `fact` versions, and where they are written.
    pub fact_version: Option<(VersionReq, Range<usize>)>,
    /// Which factories it covers.
    pub applies_to: AppliesTo,
    /// The rules, in file order.
    pub rules: Vec<Rule>,
    /// The waivers, in file order.
    pub waivers: Vec<Waiver>,
}

impl Policy {
    /// Whether a factory with these repositories is covered. The first is the repository that
    /// holds the factory directory, and the rest are its targets. A factory with no known
    /// repository is covered: the floor does not depend on a remote name that fact cannot read.
    #[must_use]
    pub fn covers(&self, repos: &[RepoName]) -> bool {
        repos.is_empty() || repos.iter().any(|repo| self.applies_to.selects(repo))
    }

    /// The rule with this id.
    #[must_use]
    pub fn rule(&self, id: &str) -> Option<&Rule> {
        self.rules.iter().find(|rule| rule.id == id)
    }
}

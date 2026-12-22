//! What `fact init` writes, as types that cannot hold a combination that fact rejects. Pure: no
//! prompts and no files.

use std::fmt;

use fact_config::policy::RepoName;

use crate::cli::{AgentProvider, Events, StageMarker, Template};

const MAX_LABEL_LENGTH: usize = 50;
const MAX_NAME_LENGTH: usize = 32;
const DEFAULT_LABEL: &str = "factory";
const DEFAULT_NAME: &str = "factory";

/// One stage of a starter pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Planner,
    Coder,
    Reviewer,
}

impl Role {
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Planner => "planner",
            Self::Coder => "coder",
            Self::Reviewer => "reviewer",
        }
    }
}

/// The stages of a template, in flow order.
pub(super) fn roles(template: Template) -> &'static [Role] {
    match template {
        Template::Standard => &[Role::Planner, Role::Coder, Role::Reviewer],
        Template::CodeReview => &[Role::Coder, Role::Reviewer],
        Template::Minimal => &[Role::Coder],
    }
}

/// Why the answers cannot make a factory. Each one names the flag to change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Problem {
    /// Cursor cannot restrict what it writes, so it cannot plan or review.
    CursorCannotPlanOrReview,
    /// `--stage-marker project-field` needs a project number that init does not ask for.
    ProjectFieldNeedsAProject,
    /// The intake label is not a usable GitHub label.
    BadLabel(&'static str),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CursorCannotPlanOrReview => f.write_str(
                "`cursor` cannot plan or review: it can always push a branch, so every Cursor agent must declare `open-pr`",
            ),
            Self::ProjectFieldNeedsAProject => f.write_str(
                "`--stage-marker project-field` needs a project owner and number, which `fact init` does not write",
            ),
            Self::BadLabel(why) => write!(f, "the intake label {why}"),
        }
    }
}

impl Problem {
    pub(super) fn help(&self) -> &'static str {
        match self {
            Self::CursorCannotPlanOrReview => {
                "add `--agent claude-managed` so Claude plans and reviews and Cursor codes, or use `--template minimal`"
            }
            Self::ProjectFieldNeedsAProject => {
                "use `--stage-marker label`, or set `project-tool.project` in `_factory.md` yourself after init"
            }
            Self::BadLabel(_) => {
                "pass `--intake-label` with 1 to 50 characters and no control characters"
            }
        }
    }
}

/// Everything the files depend on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Choices {
    pub(super) template: Template,
    /// The provider of the coder.
    pub(super) coder: AgentProvider,
    /// The provider that plans and reviews.
    pub(super) claude: AgentProvider,
    pub(super) events: Events,
    pub(super) label: String,
    pub(super) repo: Option<RepoName>,
    pub(super) name: String,
}

impl Choices {
    #[cfg(test)]
    pub(super) fn new(
        template: Template,
        agents: &[AgentProvider],
        label: Option<&str>,
        marker: Option<StageMarker>,
        repo: Option<RepoName>,
    ) -> Result<Self, Problem> {
        Self::with_events(template, agents, label, marker, repo, Events::GithubActions)
    }

    pub(super) fn with_events(
        template: Template,
        agents: &[AgentProvider],
        label: Option<&str>,
        marker: Option<StageMarker>,
        repo: Option<RepoName>,
        events: Events,
    ) -> Result<Self, Problem> {
        if matches!(marker, Some(StageMarker::ProjectField)) {
            return Err(Problem::ProjectFieldNeedsAProject);
        }
        let (coder, claude) = providers_for(template, agents, events)?;
        let label = label.map_or_else(|| Ok(DEFAULT_LABEL.to_owned()), valid_label)?;
        let name = repo
            .as_ref()
            .map_or_else(|| DEFAULT_NAME.to_owned(), |repo| factory_name(repo.name()));
        Ok(Self {
            template,
            coder,
            claude,
            events,
            label,
            repo,
            name,
        })
    }

    pub(super) fn uses(&self, provider: AgentProvider) -> bool {
        let plans_or_reviews = roles(self.template).iter().any(|role| *role != Role::Coder);
        self.coder == provider || (plans_or_reviews && provider == self.claude)
    }
}

/// `--agent` names the providers in use, as `(coder, planner and reviewer)`. Claude Managed
/// Agents is the default. Cursor, when named, codes. With both Claude providers named, Managed
/// Agents plans and reviews and claude-code-action codes.
fn providers_for(
    template: Template,
    agents: &[AgentProvider],
    events: Events,
) -> Result<(AgentProvider, AgentProvider), Problem> {
    if events == Events::CursorAutomations {
        return Ok((AgentProvider::Cursor, AgentProvider::Cursor));
    }
    let named = |provider| agents.contains(&provider);
    let cursor = named(AgentProvider::Cursor);
    let action = named(AgentProvider::Claude);
    let managed = named(AgentProvider::ClaudeManaged);
    let needs_claude = roles(template).iter().any(|role| *role != Role::Coder);
    if cursor && needs_claude && !action && !managed {
        return Err(Problem::CursorCannotPlanOrReview);
    }
    let claude = if action && !managed {
        AgentProvider::Claude
    } else {
        AgentProvider::ClaudeManaged
    };
    let coder = if cursor {
        AgentProvider::Cursor
    } else if action {
        AgentProvider::Claude
    } else {
        claude
    };
    Ok((coder, claude))
}

pub(super) fn valid_label(label: &str) -> Result<String, Problem> {
    let label = label.trim();
    if label.is_empty() {
        Err(Problem::BadLabel("is empty"))
    } else if label.chars().count() > MAX_LABEL_LENGTH {
        Err(Problem::BadLabel("is longer than 50 characters"))
    } else if label.chars().any(char::is_control) {
        Err(Problem::BadLabel("has a control character"))
    } else {
        Ok(label.to_owned())
    }
}

/// A factory name from a repository name: lowercase letters, digits, and `-`, starting with a
/// letter, at most 32 characters (spec 0002).
pub(super) fn factory_name(repo_name: &str) -> String {
    let mapped: String = repo_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = mapped.trim_matches('-');
    let named = if trimmed.starts_with(|c: char| c.is_ascii_lowercase()) {
        trimmed.to_owned()
    } else if trimmed.is_empty() {
        DEFAULT_NAME.to_owned()
    } else {
        format!("factory-{trimmed}")
    };
    let cut: String = named.chars().take(MAX_NAME_LENGTH).collect();
    cut.trim_end_matches('-').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(text: &str) -> Option<RepoName> {
        RepoName::parse(text)
    }

    fn choose(template: Template, agents: &[AgentProvider]) -> Result<Choices, Problem> {
        Choices::new(template, agents, None, None, repo("acme/web"))
    }

    #[test]
    fn claude_managed_is_the_default_and_names_the_factory_after_the_repository() {
        let choices = choose(Template::Standard, &[]).expect("choices");
        assert_eq!(choices.coder, AgentProvider::ClaudeManaged);
        assert_eq!(choices.claude, AgentProvider::ClaudeManaged);
        assert!(!choices.uses(AgentProvider::Claude));
        assert_eq!(choices.name, "web");
        assert_eq!(choices.label, "factory");
    }

    #[test]
    fn cursor_codes_when_claude_plans_and_reviews() {
        let both = [AgentProvider::Claude, AgentProvider::Cursor];
        let choices = choose(Template::Standard, &both).expect("choices");
        assert!(matches!(choices.coder, AgentProvider::Cursor));
        assert!(choices.uses(AgentProvider::Claude));
        assert!(choices.uses(AgentProvider::Cursor));
    }

    #[test]
    fn claude_code_action_does_every_stage_when_it_is_the_claude_that_is_named() {
        let choices = choose(Template::Standard, &[AgentProvider::Claude]).expect("choices");
        assert_eq!(choices.coder, AgentProvider::Claude);
        assert_eq!(choices.claude, AgentProvider::Claude);
        assert!(!choices.uses(AgentProvider::ClaudeManaged));

        let both = [AgentProvider::ClaudeManaged, AgentProvider::Claude];
        let choices = choose(Template::Standard, &both).expect("choices");
        assert_eq!(choices.coder, AgentProvider::Claude);
        assert_eq!(choices.claude, AgentProvider::ClaudeManaged);
    }

    #[test]
    fn cursor_codes_when_claude_managed_plans_and_reviews() {
        let both = [AgentProvider::ClaudeManaged, AgentProvider::Cursor];
        let choices = choose(Template::CodeReview, &both).expect("choices");
        assert_eq!(choices.coder, AgentProvider::Cursor);
        assert!(choices.uses(AgentProvider::ClaudeManaged));
        assert!(!choices.uses(AgentProvider::Claude));
    }

    #[test]
    fn cursor_alone_can_only_code() {
        let cursor = [AgentProvider::Cursor];
        assert_eq!(
            choose(Template::Standard, &cursor),
            Err(Problem::CursorCannotPlanOrReview)
        );
        assert_eq!(
            choose(Template::CodeReview, &cursor),
            Err(Problem::CursorCannotPlanOrReview)
        );
        let minimal = choose(Template::Minimal, &cursor).expect("choices");
        assert!(minimal.uses(AgentProvider::Cursor));
        assert!(!minimal.uses(AgentProvider::Claude));
        assert!(!minimal.uses(AgentProvider::ClaudeManaged));
    }

    #[test]
    fn a_project_field_marker_is_refused_with_the_way_out() {
        let result = Choices::new(
            Template::Standard,
            &[],
            None,
            Some(StageMarker::ProjectField),
            None,
        );
        assert_eq!(result, Err(Problem::ProjectFieldNeedsAProject));
    }

    #[test]
    fn labels_are_trimmed_and_checked() {
        let label = |text: &str| Choices::new(Template::Minimal, &[], Some(text), None, None);
        assert_eq!(label("  ship it ").expect("label").label, "ship it");
        assert!(label("").is_err());
        assert!(label("   ").is_err());
        assert!(label(&"x".repeat(51)).is_err());
        assert!(label("two\nlines").is_err());
        assert!(label(&"x".repeat(50)).is_ok());
    }

    #[test]
    fn factory_names_follow_the_name_grammar() {
        assert_eq!(factory_name("web"), "web");
        assert_eq!(factory_name("My_Web.App"), "my-web-app");
        assert_eq!(factory_name("2fast"), "factory-2fast");
        assert_eq!(factory_name("---"), "factory");
        assert_eq!(factory_name(&"a".repeat(40)).len(), 32);
        assert_eq!(
            factory_name(&format!("{}-", "a".repeat(31))),
            "a".repeat(31)
        );
    }

    #[test]
    fn a_missing_repository_gives_the_default_name() {
        let choices = Choices::new(Template::Minimal, &[], None, None, None).expect("choices");
        assert_eq!(choices.name, "factory");
    }
}

//! The starter files, as text. Pure: the same choices give the same bytes.

use std::fmt::Write;

use crate::cli::{AgentProvider, Events, Template};

use super::choices::{Choices, Role, roles};

pub(super) const FACTORY_FILE: &str = "_factory.md";
pub(super) const README_FILE: &str = "README.md";

/// One file to write, named relative to the factory directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Generated {
    pub(super) name: String,
    pub(super) text: String,
    /// What the file is for, in a few words.
    pub(super) about: String,
}

/// `_factory.md`, one file for each stage, and the README, in that order.
pub(super) fn render(choices: &Choices) -> Vec<Generated> {
    let mut files = vec![Generated {
        name: FACTORY_FILE.to_owned(),
        text: factory_file(choices),
        about: "project tool, profiles, safe default limits".to_owned(),
    }];
    for role in roles(choices.template) {
        files.push(Generated {
            name: format!("{}.md", role.id()),
            text: agent_file(choices, *role),
            about: agent_about(choices, *role),
        });
    }
    files.push(Generated {
        name: README_FILE.to_owned(),
        text: readme(choices),
        about: "how the factory runs".to_owned(),
    });
    files
}

fn provider_of(choices: &Choices, role: Role) -> AgentProvider {
    match role {
        Role::Coder => choices.coder,
        Role::Planner | Role::Reviewer => choices.claude,
    }
}

fn profile_name(provider: AgentProvider) -> &'static str {
    match provider {
        AgentProvider::ClaudeManaged => "claude-managed",
        AgentProvider::Claude => "claude",
        AgentProvider::Cursor => "cursor",
    }
}

fn factory_file(choices: &Choices) -> String {
    let repository = choices.repo.as_ref().map_or_else(String::new, |repo| {
        format!("\nrepository:\n  provider: github\n  repo: {repo}\n")
    });
    let mut profiles = String::new();
    if choices.uses(AgentProvider::ClaudeManaged) {
        profiles.push_str(
            "  claude-managed:\n    provider: claude-managed\n    model: sonnet\n    limits: { budget: 5usd }\n",
        );
    }
    if choices.uses(AgentProvider::Claude) {
        profiles.push_str(
            "  claude:\n    provider: claude-code-action\n    model: sonnet\n    auth:\n      anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }\n    limits: { max-turns: 50, budget: 5usd }\n",
        );
    }
    if choices.uses(AgentProvider::Cursor) {
        if choices.events == Events::CursorAutomations {
            profiles.push_str("  cursor:\n    provider: cursor\n    model: composer-2\n");
        } else {
            profiles.push_str(
                "  cursor:\n    provider: cursor\n    model: composer-2\n    auth:\n      api-key: { secret: FACT_CURSOR_API_KEY }\n",
            );
        }
    }
    let events_provider = match choices.events {
        Events::GithubActions => "github-actions",
        Events::CursorAutomations => "cursor-automations",
    };
    format!(
        "---\nversion: 1\nname: {name}\n\nproject-tool:\n  provider: github-issues\n  intake:\n    label: {label}\n    require-permission: triage\n  stage-marker: label\n  comments:\n    include-from: collaborators\n{repository}\nevents:\n  provider: {events_provider}\n\nprofiles:\n{profiles}\ndefaults:\n  limits: {{ timeout: 30m, cooldown: 1m }}\n\nlimits:\n  max-items-in-flight: 3\n  max-runs-per-item: 10\n  max-runs-per-day: 50\n  budget-per-day: 100usd\n---\n{description}\n",
        name = choices.name,
        label = yaml_text(&choices.label),
        description = factory_description(choices),
    )
}

fn factory_description(choices: &Choices) -> String {
    let flow = match choices.template {
        Template::Standard => {
            "The planner writes a spec on the task. A maintainer approves it with `/fact approve`. The coder opens a draft pull request, and the reviewer reviews it. A maintainer merges."
        }
        Template::CodeReview => {
            "The coder opens a draft pull request for the task. The reviewer reviews it. A maintainer merges."
        }
        Template::Minimal => {
            "The coder opens a draft pull request for the task. A maintainer reviews and merges it."
        }
    };
    format!(
        "The {} factory. Add the `{}` label to an issue to start it.\n\n{flow}",
        choices.name, choices.label
    )
}

fn agent_about(choices: &Choices, role: Role) -> String {
    let outputs = match role {
        Role::Planner => "outputs: comment",
        Role::Coder => "outputs: open-pr, comment",
        Role::Reviewer => "outputs: review, comment",
    };
    let gate = match (role, choices.template) {
        (Role::Coder, Template::Standard) => " · approval before",
        (Role::Reviewer, _) | (Role::Coder, Template::Minimal) => " · approval after (merge)",
        _ => "",
    };
    format!("{outputs}{gate}")
}

fn agent_file(choices: &Choices, role: Role) -> String {
    let provider = provider_of(choices, role);
    let profile = profile_name(provider);
    let tools = match (provider, role) {
        (AgentProvider::Cursor, _) => String::new(),
        (_, Role::Coder) => "tools: [Read, Edit, Write, Grep, Glob, Bash]\n".to_owned(),
        _ => "tools: [Read, Grep, Glob]\n".to_owned(),
    };
    let head = match role {
        Role::Planner => {
            "description: Write a spec with acceptance criteria for the task.\nintent: >\n  Turn a task into a spec that a coder can implement without asking questions,\n  so a maintainer approves one clear plan before any code is written.\n"
        }
        Role::Coder => match choices.template {
            Template::Standard => {
                "description: Implement the approved spec and open a draft pull request.\nintent: >\n  Turn an approved spec into the smallest change that meets its acceptance\n  criteria, with tests, so a maintainer reviews one focused pull request.\n"
            }
            Template::CodeReview | Template::Minimal => {
                "description: Implement the task and open a draft pull request.\nintent: >\n  Turn a task into the smallest change that does what it asks, with tests,\n  so a maintainer reviews one focused pull request.\n"
            }
        },
        Role::Reviewer => {
            "description: Review the pull request and approve it or ask for changes.\nintent: >\n  Check the pull request against what was asked and approve it or request\n  specific changes. A person still merges.\n"
        }
    };
    let rest = match role {
        Role::Planner => "trigger: intake\ncontext: [task]\noutputs:\n  comment: { max: 1 }\n",
        Role::Coder => coder_rest(choices.template),
        Role::Reviewer => {
            "trigger: coder.done\ncontext: [handoffs, pr-diff]\noutputs:\n  review: { max: 1 }\n  comment: { max: 1 }\napproval:\n  after:\n    wait-for: pr-merged\n"
        }
    };
    format!(
        "---\n{head}profile: {profile}\n{tools}{rest}---\n{}",
        body(choices.template, role)
    )
}

fn coder_rest(template: Template) -> &'static str {
    match template {
        Template::Standard => {
            "trigger:\n  - planner.done\n  - { on: reviewer.changes-requested, max-loops: 2 }\ncontext: [handoffs, task]\noutputs:\n  open-pr: { max: 1, draft: true }\n  comment: { max: 1 }\napproval:\n  before:\n    wait-for: command\n"
        }
        Template::CodeReview => {
            "trigger:\n  - intake\n  - { on: reviewer.changes-requested, max-loops: 2 }\ncontext: [task]\noutputs:\n  open-pr: { max: 1, draft: true }\n  comment: { max: 1 }\n"
        }
        Template::Minimal => {
            "trigger: intake\ncontext: [task]\noutputs:\n  open-pr: { max: 1, draft: true }\n  comment: { max: 1 }\napproval:\n  after:\n    wait-for: pr-merged\n"
        }
    }
}

fn body(template: Template, role: Role) -> &'static str {
    match (role, template) {
        (Role::Planner, _) => include_str!("prompts/planner.md"),
        (Role::Coder, Template::Standard) => include_str!("prompts/coder-planned.md"),
        (Role::Coder, Template::CodeReview) => include_str!("prompts/coder.md"),
        (Role::Coder, Template::Minimal) => include_str!("prompts/minimal-coder.md"),
        (Role::Reviewer, Template::Standard) => include_str!("prompts/reviewer-planned.md"),
        (Role::Reviewer, _) => include_str!("prompts/reviewer.md"),
    }
}

fn readme(choices: &Choices) -> String {
    let mut files = String::from(
        "- `_factory.md`: the project tool, the profiles, and the limits. Every agent file inherits from it.\n",
    );
    for role in roles(choices.template) {
        let _ = writeln!(
            files,
            "- `{}.md`: {}",
            role.id(),
            agent_about(choices, *role)
        );
    }
    format!(
        "# {name} factory\n\nThis directory defines the software factory. Each Markdown file is one agent. The frontmatter is its settings. The body is its prompt. `fact` reads the files and infers the flow.\n\n{files}\n## Run it\n\n1. Check the files: `fact validate`.\n2. See what would change: `fact plan`.\n3. Make it real: `fact apply`.\n4. Start a task: add the `{label}` label to an issue.\n\nSee the flow with `fact graph`. A person always merges.\n{credentials}",
        name = choices.name,
        label = choices.label,
        credentials = credentials(choices),
    )
}

fn credentials(choices: &Choices) -> String {
    let mut text = String::from(
        "\n## GitHub App\n\nWorkflow jobs authenticate to GitHub via the `fact` GitHub App using GitHub Actions OIDC (no private key or GitHub secret required). Install the app on your repository at <https://github.com/apps/fact/installations/new>. `fact apply` creates the `fact-agents` GitHub environment restricted to your default branch.\n",
    );
    if choices.uses(AgentProvider::ClaudeManaged) {
        text.push_str(
            "\n## Claude Managed Agents\n\nThe `claude-managed` stages run as Claude Managed Agents sessions. Their jobs sign in to the Claude API with the GitHub OIDC token of the `fact-agents` environment, so there is no Anthropic API key to store. `fact apply` creates one agent for each stage, the environment the sessions run in, and the `fact-agents` GitHub environment.\n\n`fact plan` prints the workload identity issuer and rule to add in the Claude Console. Put the rule id and your organization id in `identities.anthropic` in `_factory.md`:\n\n```yaml\nidentities:\n  anthropic:\n    federation-rule: fdrl_...\n    organization: <organization uuid>\n```\n\nThen `fact apply` sets the Actions variables that the jobs read.\n",
        );
    }
    let secret = if choices.uses(AgentProvider::Claude) {
        Some("FACT_ANTHROPIC_API_KEY")
    } else if choices.uses(AgentProvider::Cursor) {
        Some("FACT_CURSOR_API_KEY")
    } else {
        None
    };
    if let Some(secret) = secret {
        let _ = write!(
            text,
            "\n## Secrets\n\nAgent credentials are references, such as `{{ secret: {secret} }}`. Set the value with `fact secrets set NAME`. Never write a value in these files.\n"
        );
    }
    text
}

/// A YAML scalar for text that a person typed. Plain when that is safe, else double-quoted.
fn yaml_text(text: &str) -> String {
    let plain = text
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
        && !matches!(
            text.to_ascii_lowercase().as_str(),
            "null" | "true" | "false" | "yes" | "no" | "on" | "off" | "y" | "n" | "~"
        );
    if plain {
        return text.to_owned();
    }
    let mut quoted = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_text_quotes_what_yaml_would_misread() {
        assert_eq!(yaml_text("factory"), "factory");
        assert_eq!(yaml_text("good-first_issue.v2"), "good-first_issue.v2");
        assert_eq!(yaml_text("ship it"), "\"ship it\"");
        assert_eq!(yaml_text("a: b"), "\"a: b\"");
        assert_eq!(yaml_text("#hash"), "\"#hash\"");
        assert_eq!(yaml_text("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(yaml_text("back\\slash"), "\"back\\\\slash\"");
        for word in ["true", "No", "null", "~", "1", "1e3", "0x1", "2fast"] {
            assert!(yaml_text(word).starts_with('"'), "{word}");
        }
    }
}

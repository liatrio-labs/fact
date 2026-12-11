//! The questions of `fact init`. This is the one place that draws prompts. cliclack writes them to
//! stderr, so stdout stays for results.

use std::io;

use cliclack::{confirm, input, intro, log, note, outro, outro_cancel, select};

use crate::cli::{AgentProvider, Template};

use super::choices::{Role, roles, valid_label};

/// What the person already said on the command line. Only the rest is asked.
#[derive(Debug, Default)]
pub(super) struct Known {
    pub(super) template: Option<Template>,
    pub(super) agents: Vec<AgentProvider>,
    pub(super) label: Option<String>,
}

/// The answers, with every question either asked or already known.
#[derive(Debug)]
pub(super) struct Answers {
    pub(super) template: Template,
    pub(super) agents: Vec<AgentProvider>,
    pub(super) label: Option<String>,
}

/// Whether the person pressed Ctrl-C.
pub(super) fn cancelled(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Interrupted
}

pub(super) fn ask(heading: &str, detected: &str, known: Known) -> io::Result<Answers> {
    intro(heading)?;
    log::info(detected)?;
    let template = match known.template {
        Some(template) => template,
        None => select("Which pipeline do you want to start from?")
            .item(
                Template::Standard,
                "Plan → Code → Review → Human merge",
                "recommended",
            )
            .item(Template::CodeReview, "Code → Review → Human merge", "")
            .item(
                Template::Minimal,
                "Minimal: one agent, then human merge",
                "",
            )
            .interact()?,
    };
    let agents = if known.agents.is_empty() {
        providers_in_use(template, coder_provider(template)?)
    } else {
        known.agents
    };
    let label = match known.label {
        Some(label) => Some(label),
        None => Some(
            input("Which label starts the factory?")
                .default_input("factory")
                .validate(|text: &String| valid_label(text).map(|_| ()).map_err(|p| p.to_string()))
                .interact::<String>()?,
        ),
    };
    Ok(Answers {
        template,
        agents,
        label,
    })
}

/// The providers that a coder choice puts to work. Claude plans and reviews, so Cursor as the
/// coder brings Claude Managed Agents along when the template has those stages.
fn providers_in_use(template: Template, coder: AgentProvider) -> Vec<AgentProvider> {
    let others = roles(template).iter().any(|role| *role != Role::Coder);
    if coder == AgentProvider::Cursor && others {
        vec![AgentProvider::ClaudeManaged, coder]
    } else {
        vec![coder]
    }
}

/// Claude plans and reviews. The question is who writes code, so Cursor can join without
/// taking over the other stages.
fn coder_provider(template: Template) -> io::Result<AgentProvider> {
    let others = roles(template).iter().any(|role| *role != Role::Coder);
    let cursor_hint = if others {
        "Claude still plans and reviews"
    } else {
        ""
    };
    let question = if others {
        "Which agent should write code?"
    } else {
        "Which agent should do the work?"
    };
    select(question)
        .item(
            AgentProvider::ClaudeManaged,
            "Claude (Managed Agents)",
            "recommended, no API key",
        )
        .item(AgentProvider::Claude, "Claude (claude-code-action)", "")
        .item(AgentProvider::Cursor, "Cursor (cloud agents)", cursor_hint)
        .interact()
}

/// Whether to replace files that exist with other content.
pub(super) fn confirm_overwrite(names: &[String]) -> io::Result<bool> {
    confirm(format!(
        "{} already exist{} with other content. Overwrite?",
        names.join(", "),
        if names.len() == 1 { "s" } else { "" }
    ))
    .initial_value(false)
    .interact()
}

pub(super) fn finish(dir: &str, lines: &[String], next: &str) -> io::Result<()> {
    let count = lines.len();
    note(
        format!("{count} file{} in {dir}", if count == 1 { "" } else { "s" }),
        lines.join("\n"),
    )?;
    outro(next)
}

pub(super) fn stop(why: &str) {
    outro_cancel(why).ok();
}

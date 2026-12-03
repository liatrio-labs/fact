//! Cursor automation mode, the parts that `mw apply` and `mw run stage` share: the body of an
//! agent file, its prompt rendered with static values only, and the settings to enter in Cursor
//! (`docs/specs/0004-providers.md#cursor-automation-mode`).

use millwright_adapters::cursor::automation::{Settings, settings};
use millwright_config::frontmatter;
use millwright_config::plan::{AgentShape, FactoryShape};
use millwright_config::policy::RepoName;
use minijinja::{Environment, UndefinedBehavior};

use crate::validate::Discovered;

const FUEL: u64 = 100_000;

pub(crate) fn body_of(found: &Discovered, id: &str) -> Result<String, String> {
    let source = found
        .files
        .iter()
        .find(|file| {
            std::path::Path::new(&file.path)
                .file_stem()
                .and_then(|stem| stem.to_str())
                == Some(id)
        })
        .ok_or_else(|| format!("agent file for `{id}` not found"))?;
    let split = frontmatter::split(&source.text).map_err(|err| format!("{err:?}"))?;
    Ok(split.body.to_owned())
}

pub(crate) fn render_static(
    template_text: &str,
    factory: &str,
    agent: &AgentShape,
) -> Result<String, String> {
    let mut env = Environment::new();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_fuel(Some(FUEL));
    env.add_filter("untrusted", |value: minijinja::Value| value);
    let compiled = env
        .template_from_str(template_text)
        .map_err(|error| error.to_string())?;
    let context = minijinja::context! {
        factory => minijinja::context! { name => factory },
        stage => minijinja::context! {
            id => agent.id.as_str(),
            description => agent.description.as_str(),
            intent => agent.intent.as_str(),
        },
    };
    compiled.render(context).map_err(|error| error.to_string())
}

pub(crate) fn settings_of(
    found: &Discovered,
    shape: &FactoryShape,
    repo: &RepoName,
) -> Result<Vec<Settings>, String> {
    let factory = shape.name.as_deref().unwrap_or("factory");
    shape
        .agents
        .iter()
        .filter(|agent| agent.automation)
        .map(|agent| {
            let body = body_of(found, &agent.id)?;
            let rendered = render_static(&body, factory, agent).map_err(|error| {
                format!(
                    "the prompt of `{}` may use only `factory.*` and `stage.*`: {error}",
                    agent.id
                )
            })?;
            Ok(settings(factory, &agent.id, &repo.to_string(), &rendered))
        })
        .collect()
}

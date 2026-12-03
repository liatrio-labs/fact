//! The checks of the agent vendors: whether the key of a Cursor agent is accepted, and whether
//! the model that the agent file names is one that the key may use
//! (`docs/specs/0003-cli-ux.md`, "`mw doctor`").
//!
//! The key comes from the environment of the command, under the name that the agent file gives
//! it. Doctor holds no secret store, so a key that is not in the environment is skipped, not
//! failed: the check of the secret in the repository says whether it exists.

use millwright_adapters::cursor::CursorClient;
use millwright_adapters::doctor::Check;
use millwright_adapters::secret::SecretString;
use millwright_config::Resolved;
use millwright_config::inherit::{EffectiveAgent, Plain, Value};

use crate::auth::AuthDeps;

const CURSOR: &str = "cursor";
const DEFAULT_KEY: &str = "MW_CURSOR_API_KEY";
/// How many of the offered models a failing line names.
const SHOWN: usize = 6;

/// One line for the key of each Cursor agent, and one more for its model when the key works.
pub(super) fn checks(resolved: &Resolved, deps: &AuthDeps) -> Vec<Check> {
    let Some(shape) = resolved.shape.as_ref() else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for agent in shape
        .agents
        .iter()
        .filter(|agent| agent.provider == CURSOR && !agent.automation)
    {
        let name = agent
            .credentials
            .iter()
            .find(|(key, _)| key == "api-key")
            .map_or_else(|| DEFAULT_KEY.to_owned(), |(_, name)| name.clone());
        let model = resolved
            .agents
            .iter()
            .find(|effective| effective.id == agent.id)
            .and_then(model_of);
        lines.extend(one(&agent.id, &name, model.as_deref(), deps));
    }
    lines
}

fn model_of(agent: &EffectiveAgent) -> Option<String> {
    match agent.get("model").map(|setting| &setting.value) {
        Some(Value::Plain(Plain::Text(text))) if text != "inherit" => Some(text.clone()),
        _ => None,
    }
}

fn one(id: &str, name: &str, model: Option<&str>, deps: &AuthDeps) -> Vec<Check> {
    let Some(key) = deps.env.var(name).filter(|key| !key.trim().is_empty()) else {
        return vec![
            Check::skip(
                "agent.key",
                format!(
                    "{id}: the Cursor key `{name}` is not in this environment, so it was not tried"
                ),
            )
            .fix(format!(
                "run `{name}=<key> mw doctor` to check the key and the model"
            )),
        ];
    };
    let secret = SecretString::new(key);
    let client = match deps.transport.clone() {
        Some(transport) => CursorClient::with_transport(secret, transport),
        None => match CursorClient::new(secret) {
            Ok(client) => client,
            Err(error) => {
                return vec![
                    Check::fail(
                        "agent.key",
                        format!("{id}: cannot start the HTTP client for Cursor"),
                    )
                    .note(error.to_string()),
                ];
            }
        },
    };
    let offered = match millwright_adapters::http::block_on(client.models()) {
        Ok(Ok(models)) => models,
        Ok(Err(error)) => {
            return vec![
                Check::fail("agent.key", format!("{id}: Cursor did not accept `{name}`"))
                    .note(error.to_string())
                    .fix(format!("set a valid key with `mw secrets set {name}`")),
            ];
        }
        Err(error) => {
            return vec![
                Check::fail("agent.key", format!("{id}: the check did not run"))
                    .note(error.to_string()),
            ];
        }
    };
    let mut lines = vec![Check::ok(
        "agent.key",
        format!("{id}: Cursor accepts `{name}`"),
    )];
    match model {
        None => {}
        Some(model) if offered.iter().any(|offered| offered == model) => lines.push(Check::ok(
            "agent.model",
            format!("{id}: Cursor offers the model `{model}`"),
        )),
        Some(model) => {
            let shown: Vec<&str> = offered.iter().take(SHOWN).map(String::as_str).collect();
            lines.push(
                Check::fail(
                    "agent.model",
                    format!("{id}: Cursor does not offer the model `{model}`"),
                )
                .note(format!("offered: {}", shown.join(", ")))
                .fix("set `model:` in the agent file to one that Cursor offers, or `inherit`"),
            );
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;

    use clap::Parser;
    use millwright_adapters::doctor::Status;
    use millwright_adapters::http::HttpTransport;
    use millwright_config::resolve;
    use millwright_testkit::cursor::FakeCursor;

    use super::*;
    use crate::cli::Cli;
    use crate::testing::{self, Env};

    const KEY: &str = "cursor-key-1";

    fn factory(model: Option<&str>) -> PathBuf {
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("mw-vendor-{}-{id}", std::process::id()));
        let agents = root.join(".millwright/agents");
        fs::create_dir_all(&agents).expect("directory");
        fs::write(
            agents.join("_factory.md"),
            "---\nversion: 1\nname: acme-web\n---\nThe web factory.\n",
        )
        .expect("factory");
        let model = model.map_or_else(String::new, |model| format!("model: {model}\n"));
        fs::write(
            agents.join("builder.md"),
            format!(
                "---\ndescription: Build it.\nprovider: cursor\n{model}auth:\n  api-key: {{ secret: MW_CURSOR_API_KEY }}\ntrigger: intake\noutputs:\n  open-pr: {{ max: 1 }}\nlimits: {{ timeout: 45m }}\napproval:\n  after:\n    wait-for: pr-merged\n---\nBuild {{{{ item.title }}}}.\n"
            ),
        )
        .expect("agent");
        root
    }

    fn lines(model: Option<&str>, key: Option<&str>) -> Vec<(Status, String)> {
        let root = factory(model);
        let cli = Cli::try_parse_from(["mw", "--directory", &root.display().to_string(), "doctor"])
            .expect("parses");
        let found = crate::validate::find(&cli.global).expect("found");
        let resolved = resolve(&found.files);
        let cursor = FakeCursor::new(KEY);
        let mut deps = testing::deps(true, Some(Arc::new(cursor) as Arc<dyn HttpTransport>));
        let mut vars = BTreeMap::from([("GH_TOKEN".to_owned(), testing::fake_token())]);
        if let Some(key) = key {
            vars.insert("MW_CURSOR_API_KEY".to_owned(), key.to_owned());
        }
        deps.env = Arc::new(Env(vars));
        checks(&resolved, &deps)
            .into_iter()
            .map(|check| (check.status, check.summary))
            .collect()
    }

    #[test]
    fn a_key_that_is_not_in_the_environment_is_skipped() {
        let found = lines(Some("composer-2"), None);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, Status::Skip);
        assert!(found[0].1.contains("MW_CURSOR_API_KEY"), "{found:?}");
    }

    #[test]
    fn a_key_that_cursor_accepts_and_a_model_it_offers_pass() {
        let found = lines(Some("composer-2"), Some(KEY));
        let statuses: Vec<Status> = found.iter().map(|line| line.0).collect();
        assert_eq!(statuses, [Status::Ok, Status::Ok], "{found:?}");
    }

    #[test]
    fn a_model_that_cursor_does_not_offer_fails_and_names_the_offered_ones() {
        let found = lines(Some("gpt-nope"), Some(KEY));
        assert_eq!(found[0].0, Status::Ok);
        assert_eq!(found[1].0, Status::Fail, "{found:?}");
        assert!(found[1].1.contains("gpt-nope"), "{found:?}");
    }

    #[test]
    fn a_key_that_cursor_refuses_fails_and_no_model_is_judged() {
        let found = lines(Some("composer-2"), Some("another-key"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, Status::Fail);
    }

    #[test]
    fn an_agent_with_no_model_gets_only_the_key_line() {
        let found = lines(None, Some(KEY));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, Status::Ok);
    }
}

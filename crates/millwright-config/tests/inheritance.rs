//! Layer 4: the effective settings of the agents in a factory, and the laws of the merge.

use std::path::Path;

use millwright_config::discover::{FACTORY_DIR, read_factory_dir};
use millwright_config::inherit::{Layer, Origin, Plain, ProfileUse, Setting, Value, merge};
use millwright_config::{SourceFile, resolve};
use proptest::prelude::*;

fn load(case: &str) -> Result<Vec<SourceFile>, String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/factories/valid")
        .join(case)
        .join(FACTORY_DIR);
    read_factory_dir(&dir, FACTORY_DIR).map_err(|error| error.to_string())
}

#[test]
fn effective_settings_show_where_each_value_came_from() {
    let resolved = resolve(&load("inheritance").expect("the fixture directory reads"));
    assert!(
        resolved.report.findings.is_empty(),
        "unexpected findings: {:?}",
        resolved
            .report
            .findings
            .iter()
            .map(|finding| finding.code().id)
            .collect::<Vec<_>>()
    );
    let rendered = resolved
        .agents
        .iter()
        .map(millwright_config::inherit::EffectiveAgent::render)
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!(rendered);
}

#[test]
fn null_removes_the_inherited_profile_and_limit() {
    let resolved = resolve(&load("null-removes").expect("the fixture directory reads"));
    assert!(
        resolved.report.findings.is_empty(),
        "{:?}",
        resolved.report.findings
    );
    let agent = resolved.agents.first().expect("one agent resolves");
    assert_eq!(agent.profile, ProfileUse::None);
    assert!(
        agent.get("model").is_none(),
        "the profile's model still applied"
    );
    let limits = agent.get("limits").expect("max-turns is still set");
    let Value::Map(inner) = &limits.value else {
        panic!("limits stays a map");
    };
    assert!(inner.iter().all(|setting| setting.key != "timeout"));
    assert!(inner.iter().any(|setting| setting.key == "max-turns"));
}

#[test]
fn a_missing_layer_leaves_the_built_in_defaults() {
    let resolved = resolve(&load("minimal").expect("the fixture directory reads"));
    let agent = resolved.agents.first().expect("one agent resolves");
    let timeout = agent
        .get("limits")
        .map(|limits| &limits.value)
        .and_then(|value| match value {
            Value::Map(inner) => inner.iter().find(|setting| setting.key == "timeout"),
            Value::Plain(_) => None,
        })
        .expect("the built-in timeout is present");
    assert_eq!(timeout.origin.layer, Layer::Builtin);
    assert_eq!(timeout.value, Value::Plain(Plain::Text("30m".to_owned())));
}

fn origin(layer: Layer) -> Origin {
    Origin {
        layer,
        path: "f.md".to_owned(),
        line: 1,
        column: 1,
        range: 0..0,
    }
}

fn plain() -> impl Strategy<Value = Plain> {
    prop_oneof![
        Just(Plain::Null),
        any::<bool>().prop_map(Plain::Bool),
        (0u32..100).prop_map(|number| Plain::Number(number.to_string())),
        "[a-z]{1,4}".prop_map(Plain::Text),
        prop::collection::vec("[a-z]{1,3}".prop_map(Plain::Text), 0..3).prop_map(Plain::List),
    ]
}

fn settings(layer: &Layer) -> impl Strategy<Value = Vec<Setting>> {
    let leaf = {
        let layer = layer.clone();
        (plain()).prop_map(move |value| (Value::Plain(value), origin(layer.clone())))
    };
    let inner = {
        let layer = layer.clone();
        prop::collection::btree_map("[a-d]", plain(), 0..4).prop_map(move |map| {
            let entries = map
                .into_iter()
                .map(|(key, value)| Setting {
                    key,
                    value: Value::Plain(value),
                    origin: origin(layer.clone()),
                })
                .collect();
            (Value::Map(entries), origin(layer.clone()))
        })
    };
    prop::collection::btree_map("[a-f]", prop_oneof![leaf, inner], 0..6).prop_map(|map| {
        map.into_iter()
            .map(|(key, (value, origin))| Setting { key, value, origin })
            .collect()
    })
}

fn find<'a>(settings: &'a [Setting], key: &str) -> Option<&'a Setting> {
    settings.iter().find(|setting| setting.key == key)
}

proptest! {
    #[test]
    fn a_later_layer_always_wins(base in settings(&Layer::Defaults), over in settings(&Layer::Agent)) {
        let merged = merge(base, over.clone());
        for setting in &over {
            match &setting.value {
                Value::Plain(Plain::Null) => prop_assert!(find(&merged, &setting.key).is_none()),
                Value::Plain(_) => {
                    let found = find(&merged, &setting.key).expect("the key is kept");
                    prop_assert_eq!(&found.value, &setting.value);
                    prop_assert_eq!(&found.origin.layer, &Layer::Agent);
                }
                Value::Map(inner) => {
                    let found = find(&merged, &setting.key).expect("the key is kept");
                    let Value::Map(have) = &found.value else {
                        return Err(TestCaseError::fail("a map stays a map"));
                    };
                    for leaf in inner {
                        if leaf.value == Value::Plain(Plain::Null) {
                            prop_assert!(find(have, &leaf.key).is_none());
                        } else {
                            prop_assert_eq!(&find(have, &leaf.key).expect("kept").value, &leaf.value);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn keys_only_the_base_has_stay_as_they_were(
        base in settings(&Layer::Defaults),
        over in settings(&Layer::Agent),
    ) {
        let merged = merge(base.clone(), over.clone());
        for setting in &base {
            if find(&over, &setting.key).is_none() {
                prop_assert_eq!(find(&merged, &setting.key), Some(setting));
            }
        }
    }

    #[test]
    fn merging_nothing_changes_nothing(base in settings(&Layer::Defaults)) {
        prop_assert_eq!(merge(base.clone(), Vec::new()), base);
    }

    #[test]
    fn merging_the_same_layer_twice_is_the_same_as_once(
        base in settings(&Layer::Defaults),
        over in settings(&Layer::Agent),
    ) {
        let once = merge(base, over.clone());
        prop_assert_eq!(merge(once.clone(), over), once);
    }
}

const INHERITABLE: &[&str] = &[
    "model: base-model\n",
    "tools: [Read]\n",
    "context: [task]\n",
    "limits: { timeout: 5m }\n",
    "provider: cursor\n",
];

fn factory_with(defaults: &[usize], profile: &[usize]) -> String {
    let block = |picks: &[usize], indent: &str| -> String {
        let mut text = String::new();
        for pick in picks {
            text.push_str(indent);
            text.push_str(INHERITABLE[*pick % INHERITABLE.len()]);
        }
        text
    };
    let mut seen = Vec::new();
    let unique = |picks: &[usize], seen: &mut Vec<usize>| -> Vec<usize> {
        let mut kept = Vec::new();
        for pick in picks {
            let pick = pick % INHERITABLE.len();
            if !kept.contains(&pick) && !seen.contains(&pick) {
                kept.push(pick);
            }
        }
        seen.extend(kept.iter().copied());
        kept
    };
    let defaults = unique(defaults, &mut seen);
    let mut profile_seen = Vec::new();
    let profile = unique(profile, &mut profile_seen);
    format!(
        "---\nversion: 1\ndefaults:\n  profile: p\n{}profiles:\n  p:\n    x-pad: 1\n{}---\nShared.\n",
        block(&defaults, "  "),
        block(&profile, "    ")
    )
}

proptest! {
    #[test]
    fn the_agent_files_key_wins_and_outputs_are_never_inherited(
        defaults in prop::collection::vec(0usize..5, 0..5),
        profile in prop::collection::vec(0usize..5, 0..5),
    ) {
        let files = vec![
            SourceFile {
                path: ".millwright/agents/_factory.md".to_owned(),
                text: factory_with(&defaults, &profile),
            },
            SourceFile {
                path: ".millwright/agents/coder.md".to_owned(),
                text: "---\ndescription: Do it.\nprovider: claude-code-action\nmodel: agent-model\ntrigger: intake\n---\nGo.\n".to_owned(),
            },
        ];
        let resolved = resolve(&files);
        prop_assert!(resolved.report.findings.is_empty(), "findings: {:?}", resolved.report.findings.iter().map(|f| f.code().id).collect::<Vec<_>>());
        let agent = resolved.agents.first().expect("the agent resolves");
        let model = agent.get("model").expect("model is set");
        prop_assert_eq!(&model.value, &Value::Plain(Plain::Text("agent-model".to_owned())));
        prop_assert_eq!(&model.origin.layer, &Layer::Agent);
        let provider = agent.get("provider").expect("provider is set");
        prop_assert_eq!(&provider.origin.layer, &Layer::Agent);
        prop_assert!(agent.get("outputs").is_none());
    }
}

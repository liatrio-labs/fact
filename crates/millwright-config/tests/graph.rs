//! Properties of the flow graph (`docs/specs/0009-testing-and-evals.md`): inference does not
//! depend on the order of the files, a cycle without `max-loops` always fails, bounding any
//! edge of a cycle fixes it, and two stages with one trigger always race.

use millwright_config::{Resolved, SourceFile, resolve};
use millwright_diag::{Style, human};
use proptest::prelude::*;

const FACTORY: &str = "---\nversion: 1\nname: demo\ndefaults:\n  limits: { timeout: 20m, max-turns: 40, budget: 5usd }\n---\nShared settings.\n";

fn file(name: &str, text: String) -> SourceFile {
    SourceFile {
        path: format!(".millwright/agents/{name}.md"),
        text,
    }
}

fn agent(trigger: &str, extra: &str) -> String {
    format!(
        "---\ndescription: Do it.\nprovider: claude-code-action\ntrigger: {trigger}\n{extra}---\nGo.\n"
    )
}

fn factory() -> SourceFile {
    file("_factory", FACTORY.to_owned())
}

fn count(resolved: &Resolved, code: &str) -> usize {
    resolved
        .report
        .findings
        .iter()
        .filter(|finding| finding.code().id == code)
        .count()
}

fn rendered(resolved: &Resolved) -> Vec<String> {
    let mut lines: Vec<String> = resolved
        .report
        .findings
        .iter()
        .map(|finding| human(finding, Style::Plain))
        .collect();
    lines.sort();
    lines
}

/// One trigger written from a kind and a target agent number, among `agents` agents.
fn trigger_text(kind: u8, target: usize, agents: usize) -> String {
    let to = target % agents;
    match kind {
        0 => "intake".to_owned(),
        1 => format!("a{to}.done"),
        2 => format!("a{to}.failed"),
        3 => format!("{{ on: a{to}.done, max-loops: 2 }}"),
        4 => "ghost.done".to_owned(),
        _ => format!("a{to}.changes-requested"),
    }
}

fn random_factory() -> impl Strategy<Value = (Vec<SourceFile>, Vec<u32>)> {
    (2usize..6)
        .prop_flat_map(|agents| {
            let one = (
                prop::collection::vec((0u8..6, 0usize..6), 1..3),
                any::<bool>(),
                any::<bool>(),
            );
            (Just(agents), prop::collection::vec(one, agents))
        })
        .prop_flat_map(|(agents, specs)| {
            let mut files = vec![factory()];
            for (index, (triggers, reviews, gated)) in specs.iter().enumerate() {
                let list: Vec<String> = triggers
                    .iter()
                    .map(|(kind, target)| trigger_text(*kind, *target, agents))
                    .collect();
                let mut extra = String::new();
                if *reviews {
                    extra.push_str("outputs:\n  review: { max: 1 }\n");
                }
                if *gated {
                    extra.push_str("approval:\n  after: { wait-for: command }\n");
                }
                files.push(file(
                    &format!("a{index}"),
                    agent(&format!("[{}]", list.join(", ")), &extra),
                ));
            }
            let keys = prop::collection::vec(any::<u32>(), files.len());
            (Just(files), keys)
        })
}

fn in_order(files: &[SourceFile], keys: &[u32]) -> Vec<SourceFile> {
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by_key(|index| keys.get(*index).copied().unwrap_or_default());
    order
        .into_iter()
        .filter_map(|index| files.get(index).cloned())
        .collect()
}

#[test]
fn a_factory_with_no_agents_has_no_intake() {
    for files in [Vec::new(), vec![factory()]] {
        let resolved = resolve(&files);
        assert_eq!(count(&resolved, "MW0401"), 1);
        assert_eq!(resolved.report.findings.len(), 1);
    }
}

proptest! {
    #[test]
    fn inference_and_findings_do_not_depend_on_file_order((files, keys) in random_factory()) {
        let shuffled = in_order(&files, &keys);
        let first = resolve(&files);
        let second = resolve(&shuffled);
        prop_assert!(first.graph.is_some(), "{:?}", rendered(&first));
        prop_assert_eq!(&first.graph, &second.graph);
        prop_assert_eq!(rendered(&first), rendered(&second));
    }

    #[test]
    fn a_cycle_without_max_loops_always_fails_and_any_bound_fixes_it(
        ring in 1usize..6,
        bounded in 0usize..6,
    ) {
        let bounded = bounded % ring;
        let trigger = |index: usize, bound: bool| {
            let from = if index == 0 { ring - 1 } else { index - 1 };
            let edge = if bound {
                format!("{{ on: r{from}.done, max-loops: 2 }}")
            } else {
                format!("r{from}.done")
            };
            if index == 0 {
                format!("[entry.done, {edge}]")
            } else {
                edge
            }
        };
        let build = |bound: Option<usize>| {
            let mut files = vec![factory(), file("entry", agent("intake", ""))];
            for index in 0..ring {
                files.push(file(
                    &format!("r{index}"),
                    agent(&trigger(index, bound == Some(index)), ""),
                ));
            }
            files
        };

        let open = resolve(&build(None));
        prop_assert_eq!(count(&open, "MW0406"), 1, "{:?}", rendered(&open));
        prop_assert_eq!(open.report.errors(), 1);

        let closed = resolve(&build(Some(bounded)));
        prop_assert_eq!(count(&closed, "MW0406"), 0, "{:?}", rendered(&closed));
        prop_assert_eq!(closed.report.errors(), 0, "{:?}", rendered(&closed));
    }

    #[test]
    fn stages_with_one_trigger_always_race(followers in 2usize..6) {
        let mut files = vec![factory(), file("entry", agent("intake", ""))];
        for index in 0..followers {
            files.push(file(&format!("f{index}"), agent("entry.done", "")));
        }
        let resolved = resolve(&files);
        prop_assert_eq!(count(&resolved, "MW0404"), followers - 1);
        prop_assert_eq!(resolved.report.errors(), followers - 1);
    }

    #[test]
    fn exactly_one_intake_is_required(intakes in 0usize..5) {
        let mut files = vec![factory()];
        for index in 0..4 {
            let trigger = if index < intakes {
                "intake".to_owned()
            } else {
                "{ command: \"/mw go\" }".to_owned()
            };
            files.push(file(&format!("s{index}"), agent(&trigger, "")));
        }
        let resolved = resolve(&files);
        let expected = if intakes == 1 { 0 } else { intakes.saturating_sub(1).max(usize::from(intakes == 0)) };
        prop_assert_eq!(count(&resolved, "MW0401"), expected, "{:?}", rendered(&resolved));
    }
}

fn canonical(agents: &[(&str, String)]) -> String {
    let mut files = vec![factory()];
    files.extend(agents.iter().map(|(name, text)| file(name, text.clone())));
    resolve(&files)
        .graph
        .map_or_else(|| "no graph".to_owned(), |graph| graph.canonical())
}

#[test]
fn the_canonical_graph_ignores_prompts_and_spacing_and_follows_triggers() {
    let base = canonical(&[
        ("planner", agent("intake", "")),
        ("coder", agent("planner.done", "")),
    ]);
    let edited = canonical(&[
        (
            "planner",
            agent("intake", "").replace("Go.", "Go,   carefully.\n\nTwice."),
        ),
        ("coder", agent("planner.done", "")),
    ]);
    assert!(base.starts_with("stage "), "{base}");
    assert_eq!(base, edited);
    let retriggered = canonical(&[
        ("planner", agent("intake", "")),
        ("coder", agent("planner.failed", "")),
    ]);
    assert_ne!(base, retriggered);
}

proptest! {
    #[test]
    fn any_prompt_gives_the_same_canonical_graph(prompt in "[a-zA-Z][a-zA-Z0-9 .,\\n]{0,80}") {
        let with = |body: &str| {
            canonical(&[
                ("planner", agent("intake", "").replace("Go.", body)),
                ("coder", agent("planner.done", "")),
            ])
        };
        prop_assert_eq!(with("Go."), with(&prompt));
    }
}

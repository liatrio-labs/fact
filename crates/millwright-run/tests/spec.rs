//! The state machines and the diagrams in docs/specs/0005-state-and-reconcile.md must agree:
//! every edge in a diagram is an edge in the code and the other way round.

use std::collections::BTreeSet;
use std::path::PathBuf;

use millwright_run::PhaseEvent;
use millwright_run::{Phase, PhaseStep, Status, TaskEvent, next_status, step};

type Edge = (String, String);

fn diagram(containing: &str) -> BTreeSet<Edge> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/specs/0005-state-and-reconcile.md");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        match (&mut current, line.trim_end()) {
            (None, "```mermaid") => current = Some(String::new()),
            (Some(block), "```") => {
                blocks.push(std::mem::take(block));
                current = None;
            }
            (Some(block), line) => {
                block.push_str(line);
                block.push('\n');
            }
            (None, _) => {}
        }
    }
    let block = blocks
        .into_iter()
        .find(|block| block.contains(containing))
        .unwrap_or_default();
    block
        .lines()
        .filter_map(|line| {
            let (from, rest) = line.trim().split_once(" --> ")?;
            let to = rest.split(':').next()?.trim();
            Some((from.trim().to_owned(), to.to_owned()))
        })
        .collect()
}

#[test]
fn the_status_machine_is_the_status_diagram() {
    let mut code = BTreeSet::new();
    for from in std::iter::once(None).chain(Status::ALL.map(Some)) {
        for event in TaskEvent::ALL {
            if let Ok(to) = next_status(from, event) {
                code.insert((
                    from.map_or("[*]", Status::as_str).to_owned(),
                    to.as_str().to_owned(),
                ));
            }
        }
    }
    for status in Status::ALL
        .into_iter()
        .filter(|status| status.is_terminal())
    {
        code.insert((status.as_str().to_owned(), "[*]".to_owned()));
    }

    let spec = diagram("queued");
    assert!(!spec.is_empty(), "the status diagram was not found");
    assert_eq!(
        code, spec,
        "left is the code, right is docs/specs/0005-state-and-reconcile.md"
    );
}

#[test]
fn the_phase_machine_is_the_phase_diagram() {
    let name = |phase: Phase| phase.as_str().replace('.', "_");
    let mut code = BTreeSet::new();
    for approval_before in [true, false] {
        code.insert(("[*]".to_owned(), name(Phase::start(approval_before))));
    }
    for phase in Phase::ALL {
        for event in PhaseEvent::ALL {
            match step(phase, event) {
                Ok(PhaseStep::Enter(next)) => {
                    code.insert((name(phase), name(next)));
                }
                Ok(PhaseStep::Finish(_)) => {
                    code.insert((name(phase), "[*]".to_owned()));
                }
                Ok(PhaseStep::Defer) | Err(_) => {}
            }
        }
    }

    let spec = diagram("approval_before");
    assert!(!spec.is_empty(), "the phase diagram was not found");
    assert_eq!(
        code, spec,
        "left is the code, right is docs/specs/0005-state-and-reconcile.md"
    );
}

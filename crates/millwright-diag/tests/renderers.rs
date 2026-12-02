//! Snapshots of each renderer. Read every changed snapshot before you accept it.

use millwright_diag::{Diagnostic, Location, SourceSpan, Style, codes, github, human, json};

const CODER_MD: &str = "---\ndescription: Writes the code.\nintent: Turn the spec into a change.\n---\n\nYou write code.\n\nTrigger:\n  - planer.done\n";

fn unknown_agent() -> Diagnostic {
    let span = CODER_MD
        .find("planer.done")
        .map(|start| start..start + "planer.done".len())
        .unwrap_or_default();
    Diagnostic::new(&codes::MW0402, "unknown agent `planer` in trigger")
        .at(Location::Source(
            SourceSpan::new(".millwright/agents/coder.md", CODER_MD, span)
                .labelled("no agent file `planer.md`"),
        ))
        .help("did you mean `planner.done`? (.millwright/agents/planner.md)")
}

fn cycle_warning() -> Diagnostic {
    Diagnostic::new(
        &codes::MW0412,
        "trigger cycle coder → reviewer → coder has an agent without team-set limits",
    )
    .note("reviewer.md and _factory.md set no `limits`; built-in defaults apply")
    .help("set `limits` in reviewer.md, or `defaults.limits` in _factory.md")
}

fn remote_error() -> Diagnostic {
    Diagnostic::new(
        &codes::MW1103,
        "the factory app cannot add labels to acme/web",
    )
    .at(Location::Remote {
        resource: "stage review, item #36".to_owned(),
        request: "POST /repos/acme/web/issues/36/labels".to_owned(),
    })
    .note("GitHub answered 403 \"Resource not accessible by integration\"")
    .help("run `mw plan` to see the permission change, then `mw apply`")
}

fn hostile() -> Diagnostic {
    let source = "name: a\nvalue: 100%\n";
    Diagnostic::new(&codes::MW0410, "unknown key `a`:\nsecond line, with 100%")
        .at(Location::Source(SourceSpan::new(
            "dir,one:two.md",
            source,
            0..4,
        )))
        .help("did you mean `name`?")
}

#[test]
fn human_source_error() {
    insta::assert_snapshot!(human(&unknown_agent(), Style::Plain));
}

#[test]
fn human_warning_without_location() {
    insta::assert_snapshot!(human(&cycle_warning(), Style::Plain));
}

#[test]
fn human_remote_error() {
    insta::assert_snapshot!(human(&remote_error(), Style::Plain));
}

#[test]
fn human_plain_output_has_no_escape_codes() {
    for diagnostic in [unknown_agent(), cycle_warning(), remote_error()] {
        assert!(!human(&diagnostic, Style::Plain).contains('\u{1b}'));
    }
}

#[test]
fn human_styled_output_has_escape_codes() {
    assert!(human(&unknown_agent(), Style::Styled).contains('\u{1b}'));
}

#[test]
fn json_source_error() {
    insta::assert_snapshot!(to_pretty(&unknown_agent()));
}

#[test]
fn json_warning_has_null_location() {
    insta::assert_snapshot!(to_pretty(&cycle_warning()));
}

#[test]
fn json_remote_error() {
    insta::assert_snapshot!(to_pretty(&remote_error()));
}

#[test]
fn github_source_error() {
    insta::assert_snapshot!(github(&unknown_agent()));
}

#[test]
fn github_warning_without_location() {
    insta::assert_snapshot!(github(&cycle_warning()));
}

#[test]
fn github_escapes_data_and_properties() {
    insta::assert_snapshot!(github(&hostile()));
}

fn to_pretty(diagnostic: &Diagnostic) -> String {
    serde_json::to_string_pretty(&json(diagnostic)).unwrap_or_default()
}

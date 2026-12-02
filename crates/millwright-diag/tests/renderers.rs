//! Snapshots of each renderer. Read every changed snapshot before you accept it.

use millwright_diag::{
    Diagnostic, Location, SHAPES, Severity, Shape, SourceSpan, Style, codes, github, human,
    human_wrapped, json,
};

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

const FAKE_TOKEN: &str = "ghp_FAKE0000000000000000000000000000000";

fn leaked_token() -> Diagnostic {
    let source = format!("---\ndescription: Calls the API.\napi-key: {FAKE_TOKEN}\n---\n");
    let start = source.find(FAKE_TOKEN).unwrap_or_default();
    Diagnostic::new(
        &codes::MW0202,
        format!("found a token ({FAKE_TOKEN}) in a file"),
    )
    .at(Location::Source(
        SourceSpan::new(
            ".millwright/agents/coder.md",
            source,
            start..start + FAKE_TOKEN.len(),
        )
        .labelled(format!("value {FAKE_TOKEN}")),
    ))
    .note(format!("the value starts with {FAKE_TOKEN}"))
    .help("use a secret reference: `api-key: { secret: MW_API_KEY }`")
}

#[test]
fn human_redacts_tokens_and_keeps_the_underline_aligned() {
    let rendered = human(&leaked_token(), Style::Plain);
    assert!(!rendered.contains("FAKE"), "{rendered}");
    insta::assert_snapshot!(rendered);
}

#[test]
fn json_redacts_tokens() {
    let rendered = to_pretty(&leaked_token());
    assert!(!rendered.contains("FAKE"), "{rendered}");
    insta::assert_snapshot!(rendered);
}

#[test]
fn github_redacts_tokens() {
    let rendered = github(&leaked_token());
    assert!(!rendered.contains("FAKE"), "{rendered}");
    insta::assert_snapshot!(rendered);
}

#[test]
fn remote_locations_are_redacted() {
    let diagnostic = Diagnostic::new(&codes::MW1103, "request failed").at(Location::Remote {
        resource: "stage review".to_owned(),
        request: format!("GET /repos/acme/web?access_token={FAKE_TOKEN}"),
    });
    for rendered in [
        human(&diagnostic, Style::Plain),
        github(&diagnostic),
        to_pretty(&diagnostic),
    ] {
        assert!(!rendered.contains("FAKE"), "{rendered}");
    }
}

fn fake_token(shape: &Shape) -> String {
    format!(
        "{}{}",
        shape.prefix,
        "FAKE0".repeat(shape.minimum.div_ceil(5) + 1)
    )
}

fn leak_of(token: &str) -> Diagnostic {
    let source = format!("---\ndescription: Calls the API.\napi-key: {token}\n---\n");
    let start = source.find(token).unwrap_or_default();
    Diagnostic::new(&codes::MW0202, format!("found {token} in a file"))
        .at(Location::Source(
            SourceSpan::new(
                ".millwright/agents/coder.md",
                source,
                start..start + token.len(),
            )
            .labelled(token.to_owned()),
        ))
        .note(format!("starts with {token}"))
        .help(format!("remove {token}"))
}

#[test]
fn every_known_token_shape_is_redacted_by_every_renderer() {
    for shape in SHAPES {
        let diagnostic = leak_of(&fake_token(shape));
        for (name, rendered) in [
            ("human", human(&diagnostic, Style::Plain)),
            ("json", to_pretty(&diagnostic)),
            ("github", github(&diagnostic)),
        ] {
            assert!(
                !rendered.contains("FAKE"),
                "{} leaks through the {name} renderer: {rendered}",
                shape.prefix
            );
            assert!(rendered.contains(shape.prefix), "{name}: {rendered}");
        }
    }
}

#[test]
fn a_pem_private_key_is_redacted_by_every_renderer() {
    let dashes = "-".repeat(5);
    let key = format!(
        "{dashes}BEGIN PRIVATE KEY{dashes}\nFAKEFAKEFAKEFAKE\n{dashes}END PRIVATE KEY{dashes}"
    );
    let diagnostic = Diagnostic::new(&codes::MW0202, format!("found a key:\n{key}"))
        .note(format!("the file holds {key}"))
        .help(format!("remove {key}"));
    for (name, rendered) in [
        ("human", human(&diagnostic, Style::Plain)),
        ("json", to_pretty(&diagnostic)),
        ("github", github(&diagnostic)),
    ] {
        assert!(!rendered.contains("FAKE"), "{name}: {rendered}");
        assert!(rendered.contains("BEGIN PRIVATE KEY"), "{name}: {rendered}");
    }
}

const CURSOR_AGENT: &str = "---\ndescription: Writes the code.\nprovider: cursor\nlimits: { max-turns: 10 }\n---\n\nYou write code.\n";

const LONG_HELP: &str = "remove `max-turns`, or choose a provider that enforces it; `claude-code-action` enforces every limit";

fn long_lines() -> Diagnostic {
    let start = CURSOR_AGENT.find("max-turns").unwrap_or_default();
    Diagnostic::new(&codes::MW0415, "`cursor` cannot enforce `limits.max-turns`")
        .at(Location::Source(SourceSpan::new(
            ".millwright/agents/coder.md",
            CURSOR_AGENT,
            start..start + "max-turns".len(),
        )))
        .note("the limit comes from this agent file, so the team set it on purpose and expects it to hold")
        .help(LONG_HELP)
}

#[test]
fn human_wraps_notes_and_help_at_width_100() {
    insta::assert_snapshot!(human_wrapped(&long_lines(), Style::Plain, Some(100)));
}

#[test]
fn human_keeps_lines_whole_without_a_width() {
    let rendered = human_wrapped(&long_lines(), Style::Plain, None);
    assert!(rendered.contains(LONG_HELP), "{rendered}");
    assert_eq!(rendered, human(&long_lines(), Style::Plain));
}

#[test]
fn wrapped_text_never_breaks_inside_a_word_and_fits_the_width() {
    let expected: Vec<String> = long_lines()
        .notes()
        .iter()
        .map(String::to_owned)
        .chain([
            LONG_HELP.to_owned(),
            "for the long form, run `mw explain MW0415`".to_owned(),
        ])
        .collect();
    for width in 40..=120 {
        let rendered = human_wrapped(&long_lines(), Style::Plain, Some(width));
        let mut messages: Vec<String> = Vec::new();
        for line in rendered
            .lines()
            .skip_while(|line| !line.contains("= note:"))
        {
            assert!(line.chars().count() <= width, "width {width}: {line:?}");
            match line.split_once("= ") {
                Some((_, rest)) if line.trim_start().starts_with("= ") => {
                    let text = rest.split_once(": ").map_or(rest, |(_, text)| text);
                    messages.push(text.to_owned());
                }
                _ => {
                    if let Some(last) = messages.last_mut() {
                        last.push(' ');
                        last.push_str(line.trim());
                    }
                }
            }
        }
        assert_eq!(messages, expected, "width {width}");
    }
}

#[test]
fn human_wraps_a_long_title_under_its_first_word() {
    let diagnostic = Diagnostic::new(
        &codes::MW0502,
        "cannot read the policy `acme/.github//millwright/policy.md`: mw is offline and nothing is cached",
    )
    .with_severity(Severity::Warning)
    .help("run `mw validate` online once");
    let rendered = human_wrapped(&diagnostic, Style::Plain, Some(80));
    assert!(
        rendered.lines().all(|line| line.chars().count() <= 80),
        "{rendered}"
    );
    insta::assert_snapshot!(rendered);
}

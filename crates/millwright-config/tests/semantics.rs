//! Layer 6 and the token scan, through `validate` with files in memory.

use millwright_config::{SourceFile, validate};
use millwright_diag::{Style, human};

const TOKEN: &str = "ghp_FAKE0FAKE0FAKE0FAKE0FAKE0FAKE0FAKE0FAKE0";

fn file(path: &str, text: &str) -> SourceFile {
    SourceFile {
        path: format!(".millwright/agents/{path}"),
        text: text.to_owned(),
    }
}

fn planner(extra: &str, body: &str) -> SourceFile {
    file(
        "planner.md",
        &format!(
            "---\ndescription: Write a spec.\nprovider: claude-code-action\ntrigger: intake\n{extra}---\n{body}"
        ),
    )
}

fn codes(files: &[SourceFile]) -> Vec<&'static str> {
    validate(files)
        .findings
        .iter()
        .map(|finding| finding.code().id)
        .collect()
}

#[test]
fn a_token_is_reported_even_when_a_file_does_not_parse() {
    let broken = file(
        "coder.md",
        &format!("---\nkey: [unclosed {TOKEN}\n---\nBody.\n"),
    );
    let found = codes(&[planner("", "Write.\n"), broken]);
    assert!(found.contains(&"MW0202"), "{found:?}");
    assert!(found.contains(&"MW0418"), "{found:?}");
    assert_eq!(
        found.first(),
        Some(&"MW0202"),
        "the scan comes first: {found:?}"
    );
}

#[test]
fn a_token_is_reported_when_a_file_has_no_frontmatter() {
    let bare = file("coder.md", &format!("No frontmatter, but {TOKEN}.\n"));
    let found = codes(&[planner("", "Write.\n"), bare]);
    assert!(found.contains(&"MW0202"), "{found:?}");
    assert!(found.contains(&"MW0417"), "{found:?}");
}

#[test]
fn a_finding_never_carries_the_token() {
    let report = validate(&[planner("", &format!("Use {TOKEN} to call the API.\n"))]);
    assert_eq!(report.errors(), 1);
    for finding in &report.findings {
        assert!(!finding.summary().contains("FAKE"));
        assert!(finding.notes().iter().all(|note| !note.contains("FAKE")));
        assert!(!human(finding, Style::Plain).contains("FAKE"));
    }
}

#[test]
fn a_pem_private_key_is_reported_and_its_body_is_never_shown() {
    let dashes = "-".repeat(5);
    let body = "FAKEFAKEFAKEFAKEFAKEFAKE\nFAKEFAKEFAKEFAKEFAKEFAKE";
    let key = format!("{dashes}BEGIN PRIVATE KEY{dashes}\n{body}\n{dashes}END PRIVATE KEY{dashes}");
    let report = validate(&[planner("", &format!("Use this key:\n{key}\n"))]);
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    let finding = &report.findings[0];
    assert_eq!(finding.code().id, "MW0202");
    assert_eq!(finding.summary(), "this looks like a PEM private key");
    let rendered = human(finding, Style::Plain);
    assert!(rendered.contains("planner.md:7:1"), "{rendered}");
    assert!(!rendered.contains("FAKE"), "{rendered}");
}

#[test]
fn two_tokens_in_one_file_are_two_findings() {
    let body = format!("First {TOKEN}.\nSecond {TOKEN}.\n");
    let found = codes(&[planner("", &body)]);
    assert_eq!(found, ["MW0202", "MW0202"]);
}

#[test]
fn a_secret_reference_and_a_word_like_a_prefix_are_not_tokens() {
    let extra = "auth:\n  anthropic-api-key: { secret: MW_ANTHROPIC_API_KEY }\n";
    let found = codes(&[planner(extra, "Do the task-list and the sk-etch.\n")]);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_secret_error_does_not_stop_the_template_check() {
    let extra = "auth:\n  anthropic-api-key: MW_KEY\n";
    let found = codes(&[planner(extra, "Write {{ item.titel }}.\n")]);
    assert_eq!(
        found,
        ["MW0201", "MW0205"],
        "both layer 6 findings are reported"
    );
}

#[test]
fn layer_six_waits_for_the_graph_rules() {
    let coder = file(
        "coder.md",
        "---\ndescription: Code.\nprovider: claude-code-action\ntrigger: planner.nope\n---\nWrite {{ item.titel }}.\n",
    );
    let found = codes(&[planner("", "Write.\n"), coder]);
    assert!(found.contains(&"MW0403"), "{found:?}");
    assert!(!found.contains(&"MW0205"), "{found:?}");
}

#[test]
fn an_unknown_profile_is_reported_with_the_layer_four_findings() {
    let found = codes(&[planner("profile: nope\n", "Write {{ item.titel }}.\n")]);
    assert_eq!(found, ["MW0204"], "layer 6 waits for the error: {found:?}");
}

#[test]
fn a_template_in_a_body_that_compiles_reports_nothing() {
    let body = "{% set n = 3 %}{% for i in range(n) %}{{ i }} {{ item.title | title | replace('a', 'b') }}{% endfor %}\n{{ item | untrusted }}\n";
    let found = codes(&[planner("", body)]);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_runaway_loop_cannot_hang_validation() {
    let body = "{% for i in range(100000000) %}{{ i }}{% endfor %}\n";
    let found = codes(&[planner("", body)]);
    assert!(found.is_empty(), "{found:?}");
}

use super::*;

fn paths(changed: &[&str]) -> Vec<String> {
    factory_paths(changed.iter().copied(), ".millwright")
}

#[test]
fn a_factory_at_the_top_owns_only_its_markdown_files_and_lockfile() {
    assert_eq!(
        factory_paths(
            ["coder.md", "millwright.lock", "src/notes.md", "README.txt"],
            "."
        ),
        ["coder.md", "millwright.lock"]
    );
}

#[test]
fn workflows_and_the_factory_directory_are_factory_paths() {
    assert_eq!(
        paths(&[
            "src/main.rs",
            ".github/workflows/ci.yml",
            ".millwright/agents/coder.md",
            ".millwright/millwright.lock",
            ".millwright/_factory.md",
            "docs/.millwright-notes.md",
        ]),
        [
            ".github/workflows/ci.yml",
            ".millwright/agents/coder.md",
            ".millwright/millwright.lock",
            ".millwright/_factory.md",
        ]
    );
}

#[test]
fn case_and_dot_slash_do_not_slip_a_path_past() {
    assert_eq!(
        paths(&[".GitHub/Workflows/x.yml", "./.MillWright/agents/a.md"]).len(),
        2
    );
}

#[test]
fn a_file_that_merely_shares_the_prefix_is_not_a_factory_path() {
    assert_eq!(
        paths(&[".github/workflows-notes.md", ".millwright.md"]).len(),
        0
    );
}

#[test]
fn a_factory_directory_elsewhere_is_honored() {
    let found = factory_paths(
        ["tools/factory/agents/a.md", ".millwright/agents/a.md"],
        "tools/factory",
    );
    assert_eq!(found, ["tools/factory/agents/a.md"]);
}

fn change(key: &str, before: Option<&str>, after: Option<&str>) -> KeyChange {
    KeyChange {
        agent: "coder".to_owned(),
        key: key.to_owned(),
        before: before.map(str::to_owned),
        after: after.map(str::to_owned),
    }
}

#[test]
fn the_message_names_each_path_and_key_with_old_and_new_values() {
    let touch = Touch {
        paths: vec![".millwright/agents/coder.md".to_owned()],
        keys: vec![change("outputs.open-pr.max", Some("1"), Some("3"))],
    };
    insta::assert_snapshot!(touch.message());
    assert_eq!(touch.pause().resume_role, "maintain");
}

#[test]
fn a_hostile_path_or_value_cannot_break_out_of_the_message() {
    let touch = Touch {
        paths: vec![".github/workflows/a`\n<!-- mw:state v1 -->@bob.yml".to_owned()],
        keys: vec![change("hooks.after", None, Some("x`\n@everyone <b>"))],
    };
    let message = touch.message();
    assert!(!message.contains("<!--"));
    assert!(!message.contains('@'));
    assert!(!message.contains("<b>"));
    assert_eq!(
        message.matches("`\n").count(),
        message.lines().filter(|l| l.ends_with('`')).count()
    );
}

#[test]
fn a_long_list_is_counted_not_printed() {
    let touch = Touch {
        paths: (0..100)
            .map(|n| format!(".millwright/agents/a{n}.md"))
            .collect(),
        keys: Vec::new(),
    };
    let message = touch.message();
    assert!(message.contains("and 70 more"));
    assert!(message.len() < 4_000);
}

#[test]
fn nothing_touched_is_empty() {
    assert!(Touch::default().is_empty());
}

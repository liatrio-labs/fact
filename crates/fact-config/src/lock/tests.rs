use proptest::prelude::*;

use super::*;

fn sample() -> Lock {
    Lock {
        fact_version: "0.1.0".to_owned(),
        adapters: BTreeMap::from([
            (
                "github-actions".to_owned(),
                BTreeMap::from([("generator".to_owned(), Setting::Int(1))]),
            ),
            (
                "github-issues".to_owned(),
                BTreeMap::from([(
                    "api".to_owned(),
                    Setting::Text("rest-2022-11-28".to_owned()),
                )]),
            ),
        ]),
        actions: BTreeMap::from([(
            "actions/checkout".to_owned(),
            ActionPin {
                reference: "v7.0.1".to_owned(),
                sha: "3d3c42e5aac5ba805825da76410c181273ba90b1".to_owned(),
            },
        )]),
        files: BTreeMap::from([
            ("_factory.md".to_owned(), "sha256:1a".to_owned()),
            ("coder.md".to_owned(), "sha256:5d".to_owned()),
            ("planner.md".to_owned(), "sha256:77".to_owned()),
        ]),
        graph: "sha256:e4".to_owned(),
        policy: None,
    }
}

#[test]
fn the_text_of_a_lock_is_pinned() {
    insta::assert_snapshot!("render", sample().render());
}

#[test]
fn a_lock_reads_back_as_written() {
    let lock = sample();
    assert_eq!(Lock::parse(&lock.render()), Ok(lock));
}

#[test]
fn the_same_lock_always_renders_to_the_same_bytes() {
    assert_eq!(sample().render(), sample().render());
}

#[test]
fn a_lock_without_files_or_actions_is_valid() {
    let lock = Lock {
        fact_version: "1.0.0".to_owned(),
        adapters: BTreeMap::new(),
        actions: BTreeMap::new(),
        files: BTreeMap::new(),
        graph: "sha256:00".to_owned(),
        policy: None,
    };
    assert_eq!(Lock::parse(&lock.render()), Ok(lock));
}

#[test]
fn a_lock_with_a_policy_table_round_trips_and_diffs() {
    let mut lock = sample();
    lock.policy = Some(PolicyLock {
        source: Some("acme/.github//fact/policy.md".to_owned()),
        commit: Some("3f2a91c0d4e5b6a7980123456789abcdef012345".to_owned()),
        digest: Some("sha256:b7d2".to_owned()),
        ignored: true,
    });
    let rendered = lock.render();
    assert!(rendered.contains("[policy]"), "{rendered}");
    assert!(rendered.contains("ignored = true"), "{rendered}");
    assert_eq!(Lock::parse(&rendered), Ok(lock.clone()));

    let mut updated = lock.clone();
    updated.policy.as_mut().expect("policy").digest = Some("sha256:dead".to_owned());
    let diff = updated.differences(&lock);
    assert!(diff.policy);
    assert_eq!(diff.reasons(), vec!["the org policy changed"]);

    let empty_policy = format!("{}\n[policy]\n", sample().render());
    assert_eq!(
        Lock::parse(&empty_policy),
        Err(LockError::Shape("policy".to_owned()))
    );
    let bad_key = format!("{}\n[policy]\nunknown = \"x\"\n", sample().render());
    assert_eq!(
        Lock::parse(&bad_key),
        Err(LockError::Shape("policy.unknown".to_owned()))
    );
}

#[test]
fn a_lock_that_is_not_toml_says_so() {
    let error = Lock::parse("this is = = not toml").expect_err("not TOML");
    assert!(matches!(error, LockError::Syntax(_)), "{error:?}");
}

#[test]
fn a_lock_of_another_version_is_refused_with_the_version() {
    let text = sample()
        .render()
        .replace("lock_version = 1", "lock_version = 2");
    assert_eq!(Lock::parse(&text), Err(LockError::Version(2)));
}

#[test]
fn a_lock_without_a_table_names_it() {
    let text = sample().render().replace("[graph]", "[other]");
    assert_eq!(
        Lock::parse(&text),
        Err(LockError::Shape("graph.digest".to_owned()))
    );
}

#[test]
fn nothing_differs_from_itself() {
    assert!(sample().differences(&sample()).is_empty());
    assert_eq!(sample().differences(&sample()).reasons().len(), 0);
}

#[test]
fn differences_name_each_kind_of_change() {
    let found = sample();
    let mut wanted = sample();
    wanted
        .files
        .insert("coder.md".to_owned(), "sha256:new".to_owned());
    wanted
        .files
        .insert("reviewer.md".to_owned(), "sha256:r".to_owned());
    wanted.files.remove("planner.md");
    wanted.graph = "sha256:other".to_owned();
    wanted.fact_version = "0.1.1".to_owned();
    wanted.actions.get_mut("actions/checkout").expect("pin").sha = "f".repeat(40);
    let differences = found.differences(&found);
    assert!(differences.is_empty());
    insta::assert_debug_snapshot!("reasons", wanted.differences(&found).reasons());
}

proptest! {
    #[test]
    fn any_change_to_a_digest_shows_in_the_differences(
        path in "[a-z_]{1,8}\\.md",
        old in "sha256:[0-9a-f]{8}",
        new in "sha256:[0-9a-f]{8}",
    ) {
        prop_assume!(old != new);
        let mut found = sample();
        found.files.insert(path.clone(), old);
        let mut wanted = found.clone();
        wanted.files.insert(path.clone(), new);
        let differences = wanted.differences(&found);
        prop_assert!(!differences.is_empty());
        prop_assert_eq!(differences.files, vec![FileDifference::Changed(path)]);
    }

    #[test]
    fn any_lock_reads_back_as_written(
        files in proptest::collection::btree_map(".{1,12}", ".{0,20}", 0..6),
        version in "[0-9]{1,3}\\.[0-9]{1,3}\\.[0-9]{1,3}",
    ) {
        let mut lock = sample();
        lock.files = files;
        lock.fact_version = version;
        prop_assert_eq!(Lock::parse(&lock.render()), Ok(lock));
    }
}

#[test]
fn a_lock_without_a_format_version_or_for_another_one_is_refused() {
    let text = sample().render();
    let without = text.replace("format_version = 1\n", "");
    assert_eq!(
        Lock::parse(&without),
        Err(LockError::Shape("format_version".to_owned()))
    );
    let other = text.replace("format_version = 1", "format_version = 2");
    assert_eq!(Lock::parse(&other), Err(LockError::Format(2)));
}

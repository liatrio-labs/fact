use super::*;

fn spec() -> FactorySpec {
    FactorySpec {
        name: "acme-web".to_owned(),
        fact_version: "0.0.23".to_owned(),
        runner: vec!["ubuntu-latest".to_owned()],
        reconcile_every_minutes: Some(30),
        digest: "sha256:aa".to_owned(),
        directory: ".fact/agents".to_owned(),
        job_token: false,
        broker_url: crate::broker::DEFAULT_BROKER_URL.to_owned(),
        broker_audience: crate::broker::DEFAULT_BROKER_URL.to_owned(),
        agent_environment: "fact-agents".to_owned(),
        anthropic_variables: Vec::new(),
    }
}

fn stage(id: &str) -> Stage {
    Stage {
        id: id.to_owned(),
        source: format!(".fact/agents/{id}.md"),
        source_digest: format!("sha256:{id}"),
        provider: Provider::ClaudeCodeAction,
        timeout_minutes: 45,
        secrets: vec!["FACT_ANTHROPIC_API_KEY".to_owned()],
        credentials: vec![(
            "anthropic-api-key".to_owned(),
            "FACT_ANTHROPIC_API_KEY".to_owned(),
        )],
        prepare_secrets: Vec::new(),
        prepare_variables: Vec::new(),
        finish_secrets: Vec::new(),
        finish_variables: Vec::new(),
        label: Some(format!("fact:stage:{id}")),
        prepare: BTreeSet::from(["issues:write".to_owned()]),
        finish: BTreeSet::from(["issues:write".to_owned(), "contents:write".to_owned()]),
        agent: BTreeSet::new(),
    }
}

#[test]
fn every_pin_is_a_full_commit_sha() {
    for pin in render::pins_used() {
        assert_eq!(pin.sha.len(), 40, "{}", pin.action);
        assert!(
            pin.sha.chars().all(|c| c.is_ascii_hexdigit()),
            "{}",
            pin.action
        );
        assert_ne!(pin.tag, "");
    }
}

#[test]
fn generating_twice_gives_the_same_bytes() {
    let stages = [stage("planner"), stage("coder")];
    assert_eq!(
        generate(&spec(), &stages).expect("generates"),
        generate(&spec(), &stages).expect("generates")
    );
}

#[test]
fn one_workflow_per_stage_plus_signal_and_reconcile() {
    let stages = [stage("planner"), stage("coder")];
    let names: Vec<String> = generate(&spec(), &stages)
        .expect("generates")
        .into_iter()
        .map(|workflow| workflow.name)
        .collect();
    assert_eq!(
        names,
        [
            "fact-signal",
            "fact-stage-planner",
            "fact-stage-coder",
            "fact-reconcile"
        ]
    );
}

#[test]
fn reconcile_off_writes_no_reconcile_workflow() {
    let mut off = spec();
    off.reconcile_every_minutes = None;
    let names: Vec<String> = generate(&off, &[stage("coder")])
        .expect("generates")
        .into_iter()
        .map(|workflow| workflow.name)
        .collect();
    assert_eq!(names, ["fact-signal", "fact-stage-coder"]);
}

#[test]
fn a_value_that_could_change_the_workflow_is_refused() {
    for bad in ["x ${{ secrets.A }}", "a\nb", "", "a b", "a/b"] {
        let mut hostile = stage("coder");
        hostile.id = bad.to_owned();
        assert!(
            generate(&spec(), &[hostile]).is_err(),
            "an id of {bad:?} is refused"
        );
    }
    let mut hostile = stage("coder");
    hostile.label = Some("fact:${{ github.token }}".to_owned());
    assert!(generate(&spec(), &[hostile]).is_err());
    let mut hostile = spec();
    hostile.name = "acme web".to_owned();
    assert!(generate(&hostile, &[stage("coder")]).is_err());
}

#[test]
fn a_label_with_a_quote_stays_one_string_in_the_expression() {
    let mut odd = stage("coder");
    odd.label = Some("it's".to_owned());
    let text = &generate(&spec(), &[odd]).expect("generates")[1].text;
    assert!(text.contains("== 'it''s'"), "{text}");
}

#[test]
fn the_header_names_the_factory_stage_source_and_digest() {
    let workflows = generate(&spec(), &[stage("coder")]).expect("generates");
    let coder = &workflows[1];
    let found = header(&coder.text).expect("a header");
    assert_eq!(found.factory, "acme-web");
    assert_eq!(found.digest, "sha256:coder");
    assert!(
        coder
            .text
            .contains("stage=coder source=.fact/agents/coder.md")
    );
    assert_eq!(header("name: x\n"), None);
}

#[test]
fn no_job_has_more_than_its_stage_allows() {
    let stages = [stage("planner"), stage("coder")];
    let workflows = generate(&spec(), &stages).expect("generates");
    assert_eq!(excess(&workflows, &stages, false), []);
}

#[test]
fn every_job_can_read_attestations_and_mint_broker_tokens() {
    let stages = [stage("coder")];
    let workflows = generate(&spec(), &stages).expect("generates");
    for workflow in &workflows {
        let granted = workflow
            .text
            .lines()
            .filter(|line| {
                line.trim()
                    == "permissions: { attestations: read, contents: read, id-token: write }"
            })
            .count();
        assert_eq!(granted, workflow.jobs.len(), "{}", workflow.name);
        for job in &workflow.jobs {
            assert_eq!(
                job.token.get("attestations").map(String::as_str),
                Some("read"),
                "{} {}",
                workflow.name,
                job.id
            );
            assert_eq!(
                job.token.get("id-token").map(String::as_str),
                Some("write"),
                "{} {}",
                workflow.name,
                job.id
            );
        }
    }
}

#[test]
fn write_access_to_attestations_is_reported() {
    let stages = [stage("coder")];
    let mut workflows = generate(&spec(), &stages).expect("generates");
    workflows[0].jobs[0]
        .token
        .insert("attestations".to_owned(), "write".to_owned());
    let found = excess(&workflows, &stages, false);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].scope, "attestations");
    assert_eq!(found[0].has, "write");
    assert_eq!(found[0].allowed, "read");
}

#[test]
fn a_job_with_broader_permissions_than_its_stage_is_reported() {
    let stages = [stage("coder")];
    let mut workflows = generate(&spec(), &stages).expect("generates");
    let agent = workflows[1]
        .jobs
        .iter_mut()
        .find(|job| job.kind == JobKind::Agent)
        .expect("an agent job");
    agent.token.insert("issues".to_owned(), "write".to_owned());
    let found = excess(&workflows, &stages, false);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].job, "agent");
    assert_eq!(found[0].scope, "issues");
    assert_eq!(found[0].allowed, "none");

    let prepare = workflows[1]
        .jobs
        .iter_mut()
        .find(|job| job.kind == JobKind::Prepare)
        .expect("a prepare job");
    prepare
        .token
        .insert("pull_requests".to_owned(), "write".to_owned());
    assert_eq!(excess(&workflows, &stages, false).len(), 2);
}

#[test]
fn a_stage_that_may_write_lets_its_own_job_write_and_no_other() {
    let stages = [stage("coder")];
    let mut workflows = generate(&spec(), &stages).expect("generates");
    for job in &mut workflows[1].jobs {
        job.token.insert("issues".to_owned(), "write".to_owned());
    }
    let jobs: Vec<String> = excess(&workflows, &stages, false)
        .into_iter()
        .map(|found| found.job)
        .collect();
    assert_eq!(jobs, ["agent"]);
}

fn file(workflow: &Workflow) -> FoundFile {
    FoundFile {
        name: workflow.name.clone(),
        text: workflow.text.clone(),
    }
}

#[test]
fn a_missing_file_is_created_and_a_current_one_is_left_alone() {
    let wanted = generate(&spec(), &[stage("coder")]).expect("generates");
    let none = compare("acme-web", &wanted, &[]);
    assert_eq!(none.changes.len(), 3);
    assert!(
        none.changes
            .iter()
            .all(|change| change.action == Action::Create)
    );
    let all: Vec<FoundFile> = wanted.iter().map(file).collect();
    let same = compare("acme-web", &wanted, &all);
    assert_eq!(same.changes.len(), 0);
    assert_eq!(same.unchanged.len(), 3);
}

#[test]
fn a_file_that_changed_with_its_source_is_a_config_update_and_a_hand_edit_is_drift() {
    let wanted = generate(&spec(), &[stage("coder")]).expect("generates");
    let mut edited = file(&wanted[1]);
    edited.text.push_str("# hand edit\n");
    let drift = compare("acme-web", &wanted, &[edited]);
    let change = drift
        .changes
        .iter()
        .find(|change| change.address.name() == "fact-stage-coder")
        .expect("a change");
    assert_eq!(
        (change.action, change.reason),
        (Action::Update, Reason::Drift)
    );

    let mut older = stage("coder");
    older.source_digest = "sha256:older".to_owned();
    let before = generate(&spec(), &[older]).expect("generates");
    let config = compare("acme-web", &wanted, &[file(&before[1])]);
    let change = config
        .changes
        .iter()
        .find(|change| change.address.name() == "fact-stage-coder")
        .expect("a change");
    assert_eq!(
        (change.action, change.reason),
        (Action::Update, Reason::Config)
    );
}

#[test]
fn a_file_mw_did_not_write_is_adopted_not_overwritten_and_other_factories_are_foreign() {
    let wanted = generate(&spec(), &[stage("coder")]).expect("generates");
    let theirs = FoundFile {
        name: "fact-signal".to_owned(),
        text: "name: mine\n".to_owned(),
    };
    let plan = compare("acme-web", &wanted, &[theirs]);
    let change = plan
        .changes
        .iter()
        .find(|change| change.address.name() == "fact-signal")
        .expect("a change");
    assert_eq!(
        (change.action, change.reason),
        (Action::Adopt, Reason::Unowned)
    );

    let other = generate(
        &FactorySpec {
            name: "other".to_owned(),
            ..spec()
        },
        &[],
    )
    .expect("generates");
    let plan = compare("acme-web", &wanted, &[file(&other[0])]);
    let change = plan
        .changes
        .iter()
        .find(|change| change.address.name() == "fact-signal")
        .expect("a change");
    assert_eq!(change.action, Action::Adopt);
}

#[test]
fn a_file_the_factory_no_longer_wants_is_deleted_only_when_it_is_ours() {
    let both = generate(&spec(), &[stage("planner"), stage("coder")]).expect("generates");
    let now = generate(&spec(), &[stage("coder")]).expect("generates");
    let mut found: Vec<FoundFile> = both.iter().map(file).collect();
    found.push(FoundFile {
        name: "fact-custom".to_owned(),
        text: "name: custom\n".to_owned(),
    });
    let plan = compare("acme-web", &now, &found);
    let deleted: Vec<&str> = plan
        .changes
        .iter()
        .filter(|change| change.action == Action::Delete)
        .map(|change| change.address.name())
        .collect();
    assert_eq!(deleted, ["fact-stage-planner"]);
    assert_eq!(plan.not_managed.len(), 1);
}

#[test]
fn a_digest_is_sha256_and_sixty_four_hex_digits() {
    let digest = text_digest("x");
    assert!(digest.starts_with("sha256:"));
    assert_eq!(digest.len(), 7 + 64);
    assert_eq!(factory_digest(&[("a", "1")]), factory_digest(&[("a", "1")]));
    assert_ne!(factory_digest(&[("a", "1")]), factory_digest(&[("a", "2")]));
}

fn cron_line(minutes: u32) -> String {
    let mut wanted = spec();
    wanted.reconcile_every_minutes = Some(minutes);
    let workflows = generate(&wanted, &[]).expect("generates");
    let reconcile = workflows
        .iter()
        .find(|workflow| workflow.name == "fact-reconcile")
        .expect("reconcile exists");
    reconcile
        .text
        .lines()
        .find(|line| line.contains("- cron:"))
        .expect("a schedule")
        .trim()
        .to_owned()
}

#[test]
fn a_cadence_cron_cannot_say_runs_less_often_never_more_often() {
    for (minutes, cron) in [
        (5, "- cron: \"*/5 * * * *\""),
        (30, "- cron: \"*/30 * * * *\""),
        (60, "- cron: \"0 * * * *\""),
        (240, "- cron: \"0 */4 * * *\""),
        (1440, "- cron: \"0 0 * * *\""),
    ] {
        assert_eq!(cron_line(minutes), cron, "{minutes}m is exact");
    }
    for (minutes, cron, says) in [
        (7, "*/10 * * * *", "every 10m"),
        (45, "0 * * * *", "every 1h"),
        (90, "0 */2 * * *", "every 2h"),
        (300, "0 */6 * * *", "every 6h"),
        (3000, "0 0 * * *", "every 24h"),
    ] {
        let line = cron_line(minutes);
        assert!(line.contains(&format!("\"{cron}\"")), "{minutes}m: {line}");
        assert!(line.contains(says), "{minutes}m: {line}");
    }
}

#[test]
fn the_claude_action_gets_the_secret_the_file_names() {
    let mut named = stage("coder");
    named.secrets = vec!["TEAM_LLM_KEY".to_owned(), "MCP_TOKEN".to_owned()];
    named.credentials = vec![("anthropic-api-key".to_owned(), "TEAM_LLM_KEY".to_owned())];
    let workflows = generate(&spec(), &[named]).expect("generates");
    let text = &workflows
        .iter()
        .find(|workflow| workflow.name == "fact-stage-coder")
        .expect("stage workflow")
        .text;
    assert!(text.contains("anthropic_api_key: ${{ secrets.TEAM_LLM_KEY }}"));
    assert!(!text.contains("FACT_ANTHROPIC_API_KEY"));
    assert!(
        text.contains("MCP_TOKEN: ${{ secrets.MCP_TOKEN }}"),
        "a secret the action does not take directly reaches the fact step"
    );
    assert!(
        !text.contains("TEAM_LLM_KEY: ${{"),
        "the key goes to the action and not to the environment"
    );
}

#[test]
fn hook_secrets_reach_only_the_job_that_runs_the_hook() {
    let mut hooked = stage("coder");
    hooked.prepare_secrets = vec!["PREFLIGHT_TOKEN".to_owned()];
    hooked.finish_secrets = vec!["NOTIFY_TOKEN".to_owned()];
    let workflows = generate(&spec(), &[hooked]).expect("generates");
    let text = &workflows
        .iter()
        .find(|workflow| workflow.name == "fact-stage-coder")
        .expect("stage workflow")
        .text;
    let agent_at = text.find("\n  agent:").expect("agent job");
    let finish_at = text.find("\n  finish:").expect("finish job");
    let preflight = text.find("PREFLIGHT_TOKEN: ${{").expect("prepare secret");
    let notify = text.find("NOTIFY_TOKEN: ${{").expect("finish secret");
    assert!(preflight < agent_at, "the prepare secret is in prepare");
    assert!(notify > finish_at, "the finish secret is in finish");
}

#[test]
fn hook_variables_reach_only_the_job_that_runs_the_hook() {
    let mut hooked = stage("coder");
    hooked.prepare_variables = vec!["PREFLIGHT_URL".to_owned()];
    hooked.finish_variables = vec!["NOTIFY_URL".to_owned()];
    let workflows = generate(&spec(), &[hooked]).expect("generates");
    let text = &workflows
        .iter()
        .find(|workflow| workflow.name == "fact-stage-coder")
        .expect("stage workflow")
        .text;
    let agent_at = text.find("\n  agent:").expect("agent job");
    let finish_at = text.find("\n  finish:").expect("finish job");
    let preflight = text
        .find("PREFLIGHT_URL: ${{ vars.PREFLIGHT_URL }}")
        .expect("prepare variable");
    let notify = text
        .find("NOTIFY_URL: ${{ vars.NOTIFY_URL }}")
        .expect("finish variable");
    assert!(preflight < agent_at, "the prepare variable is in prepare");
    assert!(notify > finish_at, "the finish variable is in finish");
}

#[test]
fn the_forwarding_workflow_is_the_same_bytes_every_time_and_holds_no_token() {
    let first = generate_forward(&spec(), "acme/factory").expect("generates");
    assert_eq!(
        first,
        generate_forward(&spec(), "acme/factory").expect("generates")
    );
    assert_eq!(first.name, "fact-forward");
    assert_eq!(first.path, ".github/workflows/fact-forward.yml");
    assert_eq!(first.jobs.len(), 1);
    assert_eq!(
        first.jobs[0].token.get("id-token").map(String::as_str),
        Some("write")
    );
    assert!(first.text.contains("permissions: {}"));
    assert!(!first.text.contains("actions/checkout"));
    assert!(first.text.contains("fact run forward --home acme/factory"));
    assert!(!first.text.contains("FACT_APP_ID"));
    assert!(!first.text.contains("FACT_APP_PRIVATE_KEY"));
    insta::assert_snapshot!("forward_workflow", first.text);
}

#[test]
fn a_forwarding_job_never_exceeds_the_token_ceiling() {
    let forward = generate_forward(&spec(), "acme/factory").expect("generates");
    assert_eq!(excess(&[forward], &[], spec().job_token), []);
}

#[test]
fn the_home_repository_goes_into_the_workflow_only_when_it_is_a_plain_name() {
    for bad in [
        "",
        "acme",
        "acme/",
        "/factory",
        "a/b c",
        "a/b;rm",
        "a/${{ x }}",
        "a/b/c",
    ] {
        assert!(
            generate_forward(&spec(), bad).is_err(),
            "{bad:?} must not reach a script"
        );
    }
    assert!(generate_forward(&spec(), "acme/factory.v2_x-1").is_ok());
}

#[test]
fn a_changed_home_repository_is_an_update_of_the_forwarding_file_and_not_an_adoption() {
    let wanted = [generate_forward(&spec(), "acme/factory").expect("generates")];
    let moved = generate_forward(&spec(), "acme/home").expect("generates");
    let plan = compare("acme-web", &wanted, &[file(&moved)]);
    assert_eq!(plan.changes.len(), 1);
    assert_eq!(plan.changes[0].action, Action::Update);
    assert_eq!(plan.not_managed, Vec::new());
}

#[test]
fn an_unreadable_target_is_blocked_whether_or_not_forwarding_is_wanted() {
    let target = target::Target {
        repository: "acme/api".to_owned(),
        read: target::Read::Unreadable {
            reason: "no access".to_owned(),
        },
    };
    let wanted = generate_forward(&spec(), "acme/factory").expect("generates");
    for wanted in [Some(&wanted), None] {
        let plan = target::plan("acme-web", &target, wanted);
        assert_eq!(plan.changes.len(), 1);
        assert_eq!(plan.changes[0].action, Action::Blocked);
        assert!(plan.changes[0].why[0].contains("acme/api cannot be read: no access"));
    }
}

/// The `uses:` of each step that has an id, in one workflow.
fn step_uses(text: &str) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(id) = line.strip_prefix("- id: ") {
            current = Some(id.trim().to_owned());
        } else if line.starts_with("- ") {
            current = None;
        } else if let (Some(id), Some(uses)) = (&current, line.strip_prefix("uses: ")) {
            found.insert(id.clone(), uses.to_owned());
        }
    }
    found
}

#[test]
fn no_generated_step_passes_a_token_through_a_step_output() {
    let mut reader = stage("reviewer");
    reader.agent = BTreeSet::from(["actions:read".to_owned(), "checks:read".to_owned()]);
    let stages = [stage("planner"), stage("coder"), reader];
    for job_token in [false, true] {
        let spec = FactorySpec {
            job_token,
            ..spec()
        };
        for workflow in generate(&spec, &stages).expect("generates") {
            let text = &workflow.text;
            assert!(
                !text.contains("GITHUB_OUTPUT"),
                "{} writes to GITHUB_OUTPUT",
                workflow.path
            );
            let uses = step_uses(text);
            for (at, _) in text.match_indices(".outputs.token") {
                let id = text[..at]
                    .rsplit("steps.")
                    .next()
                    .expect("a step reference");
                let action = uses.get(id).map_or("", String::as_str);
                assert!(
                    action.starts_with("actions/create-github-app-token@"),
                    "{} reads a token from step `{id}`, which is not the app token action",
                    workflow.path
                );
            }
        }
    }
}

#[test]
fn broker_mode_mints_read_only_tokens_in_agent_jobs_with_no_repo_secrets() {
    let workflows = generate(&spec(), &[stage("coder"), stage("reviewer")]).expect("generates");
    for workflow in &workflows {
        assert!(!workflow.text.contains("FACT_APP_ID"), "{}", workflow.name);
        assert!(
            !workflow.text.contains("FACT_APP_PRIVATE_KEY"),
            "{}",
            workflow.name
        );
        assert!(
            !workflow.text.contains("create-github-app-token"),
            "{}",
            workflow.name
        );
        assert!(
            workflow.text.contains("environment: fact-agents"),
            "{}",
            workflow.name
        );
        assert!(
            workflow
                .text
                .contains("FACT_TOKEN_FILE: ${{ runner.temp }}/fact-token"),
            "{}",
            workflow.name
        );
    }
    let coder = workflows
        .iter()
        .find(|w| w.name == "fact-stage-coder")
        .expect("coder workflow");
    let agent = &coder.text[coder.text.find("\n  agent:").expect("agent")
        ..coder.text.find("\n  finish:").expect("finish")];
    assert!(agent.contains("run: fact run token --read-only"), "{agent}");
    let finish = &coder.text[coder.text.find("\n  finish:").expect("finish")..];
    assert!(finish.contains("run: fact run token\n"), "{finish}");
}

fn managed_stage(id: &str) -> Stage {
    Stage {
        provider: Provider::ClaudeManaged,
        secrets: Vec::new(),
        credentials: Vec::new(),
        ..stage(id)
    }
}

#[test]
fn a_claude_managed_agent_job_runs_in_its_environment_with_an_oidc_token_and_no_key() {
    for job_token in [false, true] {
        let spec = FactorySpec {
            job_token,
            anthropic_variables: vec!["ANTHROPIC_WORKSPACE_ID".to_owned()],
            ..spec()
        };
        let stages = [managed_stage("coder")];
        let workflows = generate(&spec, &stages).expect("generates");
        let coder = workflows
            .iter()
            .find(|workflow| workflow.name == "fact-stage-coder")
            .expect("the stage workflow");
        let text = &coder.text;
        let agent = &text[text.find("\n  agent:").expect("an agent job")
            ..text.find("\n  finish:").expect("a finish job")];
        assert!(agent.contains("    environment: fact-agents "), "{agent}");
        assert!(agent.contains("id-token: write"), "{agent}");
        assert!(
            agent
                .contains("ANTHROPIC_FEDERATION_RULE_ID: ${{ vars.ANTHROPIC_FEDERATION_RULE_ID }}")
        );
        assert!(agent.contains("ANTHROPIC_ORGANIZATION_ID: ${{ vars.ANTHROPIC_ORGANIZATION_ID }}"));
        assert!(agent.contains("ANTHROPIC_WORKSPACE_ID: ${{ vars.ANTHROPIC_WORKSPACE_ID }}"));
        assert!(agent.contains(
            "ANTHROPIC_IDENTITY_TOKEN_FILE: ${{ runner.temp }}/fact-anthropic-identity.jwt"
        ));
        assert!(!agent.contains("ANTHROPIC_API_KEY"), "{agent}");
        assert!(!agent.contains("agent-token"), "{agent}");
        assert!(!agent.contains("claude-code-action"), "{agent}");
        assert!(!text.contains("GITHUB_OUTPUT"));
        if job_token {
            let prepare = &text[..text.find("\n  agent:").expect("an agent job")];
            assert!(
                !prepare.contains("id-token"),
                "in token-only mode only the managed agent job asks for OIDC"
            );
        }
        assert_eq!(excess(&workflows, &stages, job_token), []);
        let job = coder
            .jobs
            .iter()
            .find(|job| job.kind == JobKind::Agent)
            .expect("agent job");
        assert_eq!(job.token.get("id-token").map(String::as_str), Some("write"));
    }
    let token_only = FactorySpec {
        job_token: true,
        ..spec()
    };
    let plain = generate(&token_only, &[stage("coder")]).expect("generates");
    assert!(
        plain
            .iter()
            .all(|workflow| !workflow.text.contains("id-token"))
    );
    assert!(
        plain
            .iter()
            .all(|workflow| !workflow.text.contains("environment:"))
    );
}

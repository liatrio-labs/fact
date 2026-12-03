//! The GitHub checks of `mw doctor`, and the repository-state lint rules `MW-S009`
//! (branch protection), `MW-S010` (CODEOWNERS), and `MW-S017` (push ruleset)
//! (`docs/specs/0007-security.md`).
//!
//! Every function here is pure. It reads a [`RepoState`] that [`super::state`] collected and
//! the facts of the factory, and it returns lines. Nothing here calls GitHub.

use std::collections::{BTreeMap, BTreeSet};

use super::codeowners::Codeowners;
use super::fnmatch;
use super::state::{
    ActionsSettings, BranchRules, CodeownersFile, Probe, PushRuleset, RepoState, RuleSource,
    StoreNames, TokenPermissions,
};
use super::{
    AgentNeeds, Check, FactoryNeeds, Reference, ReferenceKind, ReferenceScope, check_limits,
};
use crate::github::{AuthIdentity, RepoRole, RepositoryInfo};

/// The workflow directory that the push ruleset must protect.
const WORKFLOWS: &str = ".github/workflows";
/// A file that stands for the generated workflows when CODEOWNERS is checked.
const SAMPLE_WORKFLOW: &str = ".github/workflows/mw-agent.yml";
/// A file that stands for the agent files when CODEOWNERS is checked.
const SAMPLE_AGENT: &str = "_factory.md";

/// Lines for the case that GitHub cannot be reached: `--offline`.
#[must_use]
pub fn offline() -> Vec<Check> {
    vec![Check::skip(
        "github",
        "GitHub: checks skipped because of --offline",
    )]
}

/// Every GitHub check, in the order that `mw doctor` prints them. `source` names where the
/// credential came from, for example `GH_TOKEN`.
#[must_use]
pub fn evaluate(
    identity: &AuthIdentity,
    source: &str,
    state: &RepoState,
    factory: &FactoryNeeds,
) -> Vec<Check> {
    let repo = &state.repository;
    let mut checks = vec![auth(identity, source), access(repo)];
    checks.extend(actions(&state.actions, repo, factory));
    checks.extend(secrets(state.stores.as_ref(), repo, factory));
    checks.push(check_limits(factory));
    checks.push(branch_rules(&state.branch_rules, repo));
    checks.push(push_ruleset(&state.push_rulesets, repo, factory));
    checks.push(codeowners(&state.codeowners, factory));
    checks
}

fn auth(identity: &AuthIdentity, source: &str) -> Check {
    let account = &identity.login;
    if identity.scopes.is_empty() {
        return Check::ok(
            "github.auth",
            format!("GitHub: signed in as {account} via {source} (token reports no OAuth scopes)"),
        );
    }
    let scopes = identity.scopes.join(", ");
    let reaches_repositories = identity
        .scopes
        .iter()
        .any(|scope| scope == "repo" || scope == "public_repo");
    let summary = format!("GitHub: signed in as {account} via {source} ({scopes})");
    if reaches_repositories {
        return Check::ok("github.auth", summary);
    }
    Check::warn("github.auth", summary)
        .fix("mw needs the `repo` scope to read private repositories")
        .fix("run `mw auth login github` to sign in again with the right scopes")
}

fn access(repo: &RepositoryInfo) -> Check {
    let name = &repo.full_name;
    if repo.archived {
        return Check::fail("github.access", format!("{name} is archived")).fix(
            "unarchive the repository in its settings; mw cannot write to an archived repository",
        );
    }
    match repo.permissions {
        Some(RepoRole::Admin) => Check::ok("github.access", format!("{name}: you have admin")),
        Some(role @ (RepoRole::Maintain | RepoRole::Write)) => Check::ok(
            "github.access",
            format!("{name}: you have {}", role.as_str()),
        ),
        Some(role) => Check::warn(
            "github.access",
            format!("{name}: you have {} access", role.as_str()),
        )
        .fix("`mw plan` can read this repository, but `mw apply` needs at least write access"),
        None => Check::warn(
            "github.access",
            format!("{name}: GitHub reports no access level for this credential"),
        )
        .fix("sign in as a person with `mw auth login github` to see the access level"),
    }
}

fn settings_url(repo: &RepositoryInfo, page: &str) -> String {
    format!("https://github.com/{}/settings/{page}", repo.full_name)
}

fn cannot_read(id: &'static str, what: &str, reason: &str) -> Check {
    Check::warn(id, format!("cannot read {what}: {reason}"))
        .fix("run `mw doctor` with a credential that has the admin role on the repository")
}

fn actions(
    probe: &Probe<ActionsSettings>,
    repo: &RepositoryInfo,
    factory: &FactoryNeeds,
) -> Vec<Check> {
    let settings = match probe {
        Probe::Found(settings) => settings,
        Probe::Absent => return Vec::new(),
        Probe::Unavailable(reason) => {
            return vec![cannot_read(
                "github.actions",
                "the Actions settings",
                reason,
            )];
        }
    };
    let url = settings_url(repo, "actions");
    if !settings.enabled {
        return vec![
            Check::fail(
                "github.actions",
                format!("{}: Actions are disabled", repo.full_name),
            )
            .fix(format!("enable Actions at {url}")),
        ];
    }
    let mut checks = Vec::new();
    if let TokenPermissions::Write = settings.default_token {
        checks.push(
            Check::warn(
                "github.actions",
                "default GITHUB_TOKEN permission is write for every workflow",
            )
            .fix(format!("set the default to read at {url}"))
            .fix("generated jobs ask for the permissions that they need, so read is enough"),
        );
    }
    let opens_pull_requests = factory.agents.iter().any(|agent| agent.opens_pull_request);
    if opens_pull_requests && !settings.can_create_pull_requests {
        let fix = format!(
            "turn on \"Allow GitHub Actions to create and approve pull requests\" at {url}"
        );
        checks.push(if factory.token_only {
            Check::fail(
                "github.actions",
                "Actions cannot create pull requests, and this factory opens them with GITHUB_TOKEN",
            )
            .fix(fix)
            .fix("token-only mode (`kind: actions-token`) needs this setting; an app does not")
        } else {
            Check::warn(
                "github.actions",
                "Actions cannot create pull requests (the setting is off)",
            )
            .fix(fix)
            .fix("this matters when pull requests are opened with GITHUB_TOKEN instead of a factory app")
        });
    }
    if checks.is_empty() {
        let permission = match &settings.default_token {
            TokenPermissions::Read => "read".to_owned(),
            TokenPermissions::Write => "write".to_owned(),
            TokenPermissions::Other(other) => other.clone(),
        };
        checks.push(Check::ok(
            "github.actions",
            format!("Actions enabled; default GITHUB_TOKEN permission is {permission}"),
        ));
    }
    checks
}

fn secrets(
    stores: Option<&Probe<StoreNames>>,
    repo: &RepositoryInfo,
    factory: &FactoryNeeds,
) -> Vec<Check> {
    let references: BTreeSet<&Reference> = factory
        .agents
        .iter()
        .flat_map(|agent| &agent.references)
        .collect();
    let Some(stores) = stores else {
        return vec![Check::ok(
            "secrets",
            "no agent names a secret or a variable",
        )];
    };
    let names = match stores {
        Probe::Found(names) => names,
        Probe::Absent => return Vec::new(),
        Probe::Unavailable(reason) => {
            return vec![cannot_read(
                "secrets",
                "the secrets and variables of the repository",
                reason,
            )];
        }
    };
    let missing: Vec<Check> = references
        .iter()
        .filter(|reference| !exists(reference, names))
        .map(|reference| missing_reference(reference, repo))
        .collect();
    if missing.is_empty() {
        return vec![Check::ok(
            "secrets",
            format!(
                "every secret and variable that agents name exists ({})",
                references.len()
            ),
        )];
    }
    missing
}

fn exists(reference: &Reference, names: &StoreNames) -> bool {
    let (repo, org) = match reference.kind {
        ReferenceKind::Secret => (&names.repo_secrets, &names.org_secrets),
        ReferenceKind::Variable => (&names.repo_variables, &names.org_variables),
    };
    let name = &reference.name;
    match reference.scope {
        ReferenceScope::Repo => repo.contains(name),
        ReferenceScope::Org => org.contains(name),
        ReferenceScope::Unspecified => repo.contains(name) || org.contains(name),
    }
}

fn missing_reference(reference: &Reference, repo: &RepositoryInfo) -> Check {
    let name = &reference.name;
    let org = reference.scope == ReferenceScope::Org;
    match (reference.kind, org) {
        (ReferenceKind::Secret, false) => Check::fail("secrets", format!("secret {name} missing"))
            .fix(format!("mw secrets set {name}")),
        (ReferenceKind::Secret, true) => Check::fail(
            "secrets",
            format!("organization secret {name} missing for {}", repo.full_name),
        )
        .fix("create it in the organization settings and share it with this repository only"),
        (ReferenceKind::Variable, false) => {
            Check::fail("secrets", format!("variable {name} missing")).fix(format!(
                "create it at {}",
                settings_url(repo, "variables/actions")
            ))
        }
        (ReferenceKind::Variable, true) => Check::fail(
            "secrets",
            format!(
                "organization variable {name} missing for {}",
                repo.full_name
            ),
        )
        .fix("create it in the organization settings and share it with this repository"),
    }
}

fn branch_rules(probe: &Probe<BranchRules>, repo: &RepositoryInfo) -> Check {
    let branch = &repo.default_branch;
    let rules = match probe {
        Probe::Found(rules) => rules,
        Probe::Absent => {
            return Check::skip("github.branch-rules", format!("{branch}: no rules to read"));
        }
        Probe::Unavailable(reason) => {
            return cannot_read(
                "github.branch-rules",
                &format!("the rules on {branch}"),
                reason,
            );
        }
    };
    match rules.requires_pull_request {
        Some(RuleSource::Ruleset) => Check::ok(
            "github.branch-rules",
            format!("{branch}: a ruleset requires pull requests"),
        ),
        Some(RuleSource::Protection) => Check::ok(
            "github.branch-rules",
            format!("{branch}: branch protection requires pull requests"),
        ),
        None => Check::warn(
            "github.branch-rules",
            format!("{branch}: no rule requires pull requests (MW-S009)"),
        )
        .rule("MW-S009")
        .fix(format!(
            "add a ruleset that requires pull requests on {branch} at {}",
            settings_url(repo, "rules/new?target=branch")
        )),
    }
}

/// File names that a workflow can have. A pattern must match all of them, because a push can
/// add any of them.
const SAMPLE_WORKFLOWS: [&str; 3] = [
    ".github/workflows/ci.yml",
    ".github/workflows/mw-planner.yml",
    ".github/workflows/Z_9.yaml",
];

/// Whether a path pattern in a push ruleset blocks changes to every workflow file. A pattern
/// that names the directory does not: it matches the directory and none of its files.
fn protects_workflows(pattern: &str) -> bool {
    SAMPLE_WORKFLOWS
        .iter()
        .all(|workflow| fnmatch::matches(pattern, workflow))
}

/// Whether an exception in a push ruleset may allow a push to a workflow file. The exception
/// is judged by the part before its first `/`: only a plain name other than `.github` keeps it
/// away from the workflow directory.
fn may_allow_workflows(exception: &str) -> bool {
    let first = exception.split('/').next().unwrap_or_default();
    first == ".github" || first.is_empty() || first.contains(['*', '?', '[', '\\'])
}

/// How a push ruleset stands as the control for workflow files.
enum Standing {
    Confirmed,
    /// It does not block workflow pushes. The text says why.
    Short(String),
    /// It would, but mw cannot tell whether an app can bypass it. The text says why.
    Unknown(String),
}

fn standing(ruleset: &PushRuleset) -> Standing {
    let name = &ruleset.name;
    if ruleset.enforcement != "active" {
        return Standing::Short(format!(
            "ruleset \"{name}\" is not active (it is {})",
            ruleset.enforcement
        ));
    }
    if !ruleset
        .restricted_paths
        .iter()
        .any(|path| protects_workflows(path))
    {
        return Standing::Short(format!(
            "ruleset \"{name}\" does not restrict every file in `{WORKFLOWS}` (use `{WORKFLOWS}/**`)"
        ));
    }
    if let Some(exception) = ruleset
        .ignored_paths
        .iter()
        .find(|path| may_allow_workflows(path))
    {
        return Standing::Short(format!(
            "ruleset \"{name}\" allows `{exception}`, which may include workflow files"
        ));
    }
    match ruleset.app_can_bypass {
        Some(false) => Standing::Confirmed,
        Some(true) => Standing::Short(format!("an app can bypass ruleset \"{name}\"")),
        None => Standing::Unknown(format!(
            "GitHub did not list the bypass actors of ruleset \"{name}\", so mw cannot tell whether an app can bypass it"
        )),
    }
}

fn pushing_agents(factory: &FactoryNeeds) -> Vec<&AgentNeeds> {
    factory
        .agents
        .iter()
        .filter(|agent| agent.pushes_with_own_identity)
        .collect()
}

fn push_ruleset(
    probe: &Probe<Vec<PushRuleset>>,
    repo: &RepositoryInfo,
    factory: &FactoryNeeds,
) -> Check {
    let agents = pushing_agents(factory);
    if agents.is_empty() {
        return Check::ok(
            "github.push-ruleset",
            "push ruleset: not needed, no agent pushes with its own GitHub identity",
        );
    }
    let mut short = Vec::new();
    let mut unknown = Vec::new();
    match probe {
        Probe::Found(rulesets) => {
            for ruleset in rulesets {
                match standing(ruleset) {
                    Standing::Confirmed => {
                        return Check::ok(
                            "github.push-ruleset",
                            format!(
                                "push ruleset \"{}\" blocks changes to {WORKFLOWS}/**",
                                ruleset.name
                            ),
                        );
                    }
                    Standing::Short(reason) => short.push(reason),
                    Standing::Unknown(reason) => unknown.push(reason),
                }
            }
        }
        Probe::Absent => {}
        Probe::Unavailable(reason) => {
            return cannot_read("github.push-ruleset", "the push rulesets", reason);
        }
    }
    let who = agents
        .iter()
        .map(|agent| format!("{} ({})", agent.id, agent.provider))
        .collect::<Vec<_>>()
        .join(", ");
    if !unknown.is_empty() {
        let mut check = Check::warn(
            "github.push-ruleset",
            format!("cannot confirm that a push ruleset blocks {WORKFLOWS}/** for agents that push with their own GitHub identity: {who}"),
        )
        .fix("run `mw doctor` with a credential that has the admin role on the repository");
        for reason in unknown.into_iter().chain(short) {
            check = check.note(reason);
        }
        return check;
    }
    let reasons = short;
    let mut check = Check::warn(
        "github.push-ruleset",
        format!("no push ruleset blocks {WORKFLOWS}/** for agents that push with their own GitHub identity: {who} (MW-S017)"),
    )
    .rule("MW-S017");
    for reason in reasons {
        check = check.note(reason);
    }
    check = if repo.visibility.as_deref() == Some("public") {
        check
            .fix("push rulesets are not available on public repositories")
            .fix("rely on the mw diff check and on CODEOWNERS (MW-S010) for the workflow directory")
    } else {
        check
            .fix(format!(
                "add a push ruleset at {} that restricts file paths `{WORKFLOWS}/**`",
                settings_url(repo, "rules/new?target=push")
            ))
            .fix("put the people who run `mw apply` on the bypass list, and no apps")
    };
    check
}

fn codeowners(probe: &Probe<CodeownersFile>, factory: &FactoryNeeds) -> Check {
    let directory = factory.directory.trim_matches('/');
    let wanted = [
        (directory.to_owned(), format!("{directory}/{SAMPLE_AGENT}")),
        (WORKFLOWS.to_owned(), SAMPLE_WORKFLOW.to_owned()),
    ];
    let file = match probe {
        Probe::Found(file) => file,
        Probe::Absent => {
            return uncovered(&wanted, "no CODEOWNERS file, so nothing covers")
                .fix("create .github/CODEOWNERS");
        }
        Probe::Unavailable(reason) => {
            return cannot_read("github.codeowners", "the CODEOWNERS file", reason);
        }
    };
    let rejected = match &file.rejected {
        Probe::Found(lines) => lines.clone(),
        Probe::Absent | Probe::Unavailable(_) => BTreeMap::new(),
    };
    let owners = Codeowners::parse_checked(&file.text, &rejected);
    let gaps: Vec<_> = wanted
        .iter()
        .filter(|(_, sample)| !owners.covers(sample))
        .cloned()
        .collect();
    if gaps.is_empty() {
        return match &file.rejected {
            Probe::Unavailable(reason) => cannot_read(
                "github.codeowners",
                &format!("whether the owners in {} can review", file.path),
                reason,
            ),
            Probe::Found(_) | Probe::Absent => Check::ok(
                "github.codeowners",
                format!("{} covers {directory} and {WORKFLOWS}", file.path),
            ),
        };
    }
    let mut check = uncovered(&gaps, &format!("{} does not cover", file.path));
    for line in rejected.keys() {
        check = check.note(format!(
            "GitHub rejects an owner on line {line} of {}, so it requests no review from it",
            file.path
        ));
    }
    check
}

fn uncovered(gaps: &[(String, String)], lead: &str) -> Check {
    let paths = gaps
        .iter()
        .map(|(path, _)| path.as_str())
        .collect::<Vec<_>>()
        .join(" and ");
    let mut check =
        Check::warn("github.codeowners", format!("{lead} {paths} (MW-S010)")).rule("MW-S010");
    for (path, _) in gaps {
        check = check.fix(format!(
            "add a line such as `/{path}/ @your-org/platform` to CODEOWNERS"
        ));
    }
    check
}

#[cfg(test)]
mod tests {
    use super::super::state::PushRuleset;
    use super::super::{LimitSupport, LimitUse};
    use super::*;

    fn repository(role: Option<RepoRole>) -> RepositoryInfo {
        RepositoryInfo {
            id: 77,
            full_name: "acme/web".to_owned(),
            default_branch: "main".to_owned(),
            private: true,
            visibility: Some("private".to_owned()),
            archived: false,
            permissions: role,
            owner: None,
        }
    }

    fn agent(id: &str, provider: &str, pushes: bool) -> AgentNeeds {
        AgentNeeds {
            id: id.to_owned(),
            provider: provider.to_owned(),
            pushes_with_own_identity: pushes,
            opens_pull_request: pushes,
            limits: vec![LimitUse {
                name: "timeout".to_owned(),
                support: LimitSupport::Native,
            }],
            references: Vec::new(),
        }
    }

    fn factory(agents: Vec<AgentNeeds>) -> FactoryNeeds {
        FactoryNeeds {
            directory: ".millwright/agents".to_owned(),
            agents,
            token_only: false,
        }
    }

    fn ruleset(enforcement: &str, paths: &[&str], app_can_bypass: bool) -> PushRuleset {
        PushRuleset {
            name: "workflows".to_owned(),
            enforcement: enforcement.to_owned(),
            restricted_paths: paths.iter().map(|path| (*path).to_owned()).collect(),
            ignored_paths: Vec::new(),
            app_can_bypass: Some(app_can_bypass),
        }
    }

    fn codeowners_file(
        text: &str,
        rejected: Probe<BTreeMap<usize, usize>>,
    ) -> Probe<CodeownersFile> {
        Probe::Found(CodeownersFile {
            path: ".github/CODEOWNERS".to_owned(),
            text: text.to_owned(),
            rejected,
        })
    }

    fn identity(scopes: &[&str]) -> AuthIdentity {
        AuthIdentity {
            id: 1,
            login: "alice".to_owned(),
            name: None,
            scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
            rate_limit: None,
        }
    }

    fn secret(name: &str, scope: ReferenceScope) -> Reference {
        Reference {
            kind: ReferenceKind::Secret,
            name: name.to_owned(),
            scope,
        }
    }

    #[test]
    fn a_default_branch_without_a_pull_request_rule_is_s009() {
        let repo = repository(Some(RepoRole::Admin));
        let missing = Probe::Found(BranchRules {
            requires_pull_request: None,
        });
        let check = branch_rules(&missing, &repo);
        assert_eq!(check.rule, Some("MW-S009"));
        assert_eq!(
            check.summary,
            "main: no rule requires pull requests (MW-S009)"
        );

        let by_ruleset = Probe::Found(BranchRules {
            requires_pull_request: Some(RuleSource::Ruleset),
        });
        assert_eq!(branch_rules(&by_ruleset, &repo).rule, None);

        let unread = Probe::Unavailable("GitHub answered 403: no".to_owned());
        let check = branch_rules(&unread, &repo);
        assert_eq!(
            check.rule, None,
            "a rule that mw could not read is not a finding"
        );
    }

    #[test]
    fn missing_codeowners_cover_nothing_and_are_s010() {
        let factory = factory(Vec::new());
        let check = codeowners(&Probe::Absent, &factory);
        assert_eq!(check.rule, Some("MW-S010"));
        assert!(
            check
                .summary
                .contains(".millwright/agents and .github/workflows")
        );
    }

    #[test]
    fn codeowners_that_miss_the_workflows_name_only_the_gap() {
        let file = codeowners_file(
            "/.millwright/ @acme/platform\n",
            Probe::Found(BTreeMap::new()),
        );
        let check = codeowners(&file, &factory(Vec::new()));
        assert_eq!(check.rule, Some("MW-S010"));
        assert_eq!(
            check.summary,
            ".github/CODEOWNERS does not cover .github/workflows (MW-S010)"
        );
    }

    #[test]
    fn codeowners_that_cover_both_paths_pass() {
        let file = codeowners_file(
            "/.millwright/ @acme/platform\n/.github/workflows/ @acme/security\n",
            Probe::Found(BTreeMap::new()),
        );
        let check = codeowners(&file, &factory(Vec::new()));
        assert_eq!(check.rule, None);
        assert_eq!(
            check.summary,
            ".github/CODEOWNERS covers .millwright/agents and .github/workflows"
        );
    }

    #[test]
    fn no_agent_that_pushes_means_no_s017() {
        let repo = repository(Some(RepoRole::Admin));
        let check = push_ruleset(
            &Probe::Absent,
            &repo,
            &factory(vec![agent("a", "claude-code-action", false)]),
        );
        assert_eq!(check.rule, None);
    }

    #[test]
    fn a_cursor_agent_without_a_confirmed_push_ruleset_is_s017() {
        let repo = repository(Some(RepoRole::Admin));
        let factory = factory(vec![agent("builder", "cursor", true)]);
        let none = push_ruleset(&Probe::Found(Vec::new()), &repo, &factory);
        assert_eq!(none.rule, Some("MW-S017"));
        assert!(
            none.fix
                .iter()
                .any(|line| line.contains("rules/new?target=push"))
        );

        let unread = push_ruleset(
            &Probe::Unavailable("GitHub answered 403: no".to_owned()),
            &repo,
            &factory,
        );
        assert_eq!(
            unread.rule, None,
            "rulesets that mw could not read are not a finding"
        );
        assert_eq!(unread.status, super::super::Status::Warn);
        assert!(unread.summary.starts_with("cannot read the push rulesets"));
    }

    #[test]
    fn a_path_that_names_the_directory_does_not_block_its_files() {
        let repo = repository(Some(RepoRole::Admin));
        let factory = factory(vec![agent("builder", "cursor", true)]);
        for path in [
            ".github/workflows",
            ".github/workflows/",
            "/.github/workflows/",
            ".github/workflows/*.yml",
            ".github/*",
        ] {
            let check = push_ruleset(
                &Probe::Found(vec![ruleset("active", &[path], false)]),
                &repo,
                &factory,
            );
            assert_eq!(check.rule, Some("MW-S017"), "{path}");
            assert!(
                check.notes[0].contains("does not restrict every file"),
                "{path}"
            );
        }
        for path in [".github/workflows/**", ".github/**", ".github/**/*", "**"] {
            let check = push_ruleset(
                &Probe::Found(vec![ruleset("active", &[path], false)]),
                &repo,
                &factory,
            );
            assert_eq!(check.rule, None, "{path}");
        }
    }

    #[test]
    fn an_exception_that_may_reach_a_workflow_voids_the_ruleset() {
        let repo = repository(Some(RepoRole::Admin));
        let factory = factory(vec![agent("builder", "cursor", true)]);
        for exception in [
            ".github/workflows/release.yml",
            ".github/**",
            "**/*.yml",
            "*.yml",
            "/.github/workflows/x.yml",
        ] {
            let mut candidate = ruleset("active", &[".github/workflows/**"], false);
            candidate.ignored_paths = vec!["docs/**".to_owned(), exception.to_owned()];
            let check = push_ruleset(&Probe::Found(vec![candidate]), &repo, &factory);
            assert_eq!(check.rule, Some("MW-S017"), "{exception}");
            assert!(check.notes[0].contains(exception), "{:?}", check.notes);
        }
        let mut harmless = ruleset("active", &[".github/workflows/**"], false);
        harmless.ignored_paths = vec!["docs/**".to_owned(), "README.md".to_owned()];
        assert_eq!(
            push_ruleset(&Probe::Found(vec![harmless]), &repo, &factory).rule,
            None
        );
    }

    #[test]
    fn omitted_bypass_actors_mean_mw_cannot_tell() {
        let repo = repository(Some(RepoRole::Admin));
        let factory = factory(vec![agent("builder", "cursor", true)]);
        let mut hidden = ruleset("active", &[".github/workflows/**"], false);
        hidden.app_can_bypass = None;
        let check = push_ruleset(&Probe::Found(vec![hidden]), &repo, &factory);
        assert_eq!(check.status, super::super::Status::Warn);
        assert_eq!(check.rule, None, "an unknown is not a finding");
        assert!(check.summary.starts_with("cannot confirm"));
        assert!(check.notes[0].contains("did not list the bypass actors"));

        let mut other = ruleset("active", &[".github/workflows/**"], false);
        other.name = "second".to_owned();
        let mut hidden = ruleset("active", &[".github/workflows/**"], false);
        hidden.app_can_bypass = None;
        let confirmed = push_ruleset(&Probe::Found(vec![hidden, other]), &repo, &factory);
        assert_eq!(
            confirmed.status,
            super::super::Status::Ok,
            "another ruleset still confirms the control"
        );
    }

    #[test]
    fn an_owner_that_github_rejects_does_not_cover_a_path() {
        let text = "/.millwright/ @acme/platform\n/.github/workflows/ @acme/ghost-team\n";
        let rejected = Probe::Found(BTreeMap::from([(2, 1)]));
        let check = codeowners(&codeowners_file(text, rejected), &factory(Vec::new()));
        assert_eq!(check.rule, Some("MW-S010"));
        assert_eq!(
            check.summary,
            ".github/CODEOWNERS does not cover .github/workflows (MW-S010)"
        );
        assert!(check.notes[0].contains("line 2"));

        let one_good = "/.millwright/ @acme/platform\n/.github/workflows/ @acme/ghost @alice\n";
        let rejected = Probe::Found(BTreeMap::from([(2, 1)]));
        let check = codeowners(&codeowners_file(one_good, rejected), &factory(Vec::new()));
        assert_eq!(check.rule, None, "a second, valid owner still covers it");
    }

    #[test]
    fn unreadable_owner_errors_stop_a_pass_but_are_not_a_finding() {
        let text = "/.millwright/ @acme/platform\n/.github/workflows/ @acme/security\n";
        let unread = Probe::Unavailable("GitHub answered 403: no".to_owned());
        let check = codeowners(&codeowners_file(text, unread), &factory(Vec::new()));
        assert_eq!(check.status, super::super::Status::Warn);
        assert_eq!(check.rule, None);
        assert!(
            check
                .summary
                .contains("whether the owners in .github/CODEOWNERS can review")
        );
    }

    #[test]
    fn a_ruleset_counts_only_when_active_scoped_and_closed_to_apps() {
        let repo = repository(Some(RepoRole::Admin));
        let factory = factory(vec![agent("builder", "cursor", true)]);
        let good = Probe::Found(vec![ruleset("active", &[".github/workflows/**"], false)]);
        assert_eq!(push_ruleset(&good, &repo, &factory).rule, None);

        let cases = [
            (
                ruleset("evaluate", &[".github/workflows/**"], false),
                "is not active",
            ),
            (ruleset("active", &["docs/**"], false), "does not restrict"),
            (
                ruleset("active", &[".github/workflows/**"], true),
                "an app can bypass",
            ),
        ];
        for (candidate, expected) in cases {
            let check = push_ruleset(&Probe::Found(vec![candidate]), &repo, &factory);
            assert_eq!(check.rule, Some("MW-S017"));
            assert!(check.notes[0].contains(expected), "{:?}", check.notes);
        }
    }

    #[test]
    fn a_public_repository_gets_the_alternative_instead_of_a_ruleset() {
        let mut repo = repository(Some(RepoRole::Admin));
        repo.private = false;
        repo.visibility = Some("public".to_owned());
        let factory = factory(vec![agent("builder", "cursor", true)]);
        let check = push_ruleset(&Probe::Found(Vec::new()), &repo, &factory);
        assert!(
            check
                .fix
                .iter()
                .any(|line| line.contains("not available on public"))
        );
        assert!(!check.fix.iter().any(|line| line.contains("rules/new")));
    }

    #[test]
    fn secrets_are_found_by_scope() {
        let repo = repository(Some(RepoRole::Admin));
        let mut names = StoreNames::default();
        names.repo_secrets.insert("MW_REPO".to_owned());
        names.org_secrets.insert("MW_ORG".to_owned());
        let mut helper = agent("a", "cursor", false);
        helper.references = vec![
            secret("MW_REPO", ReferenceScope::Unspecified),
            secret("MW_ORG", ReferenceScope::Unspecified),
            secret("MW_ORG", ReferenceScope::Repo),
            secret("MW_NONE", ReferenceScope::Org),
            Reference {
                kind: ReferenceKind::Variable,
                name: "MW_VAR".to_owned(),
                scope: ReferenceScope::Unspecified,
            },
        ];
        let checks = secrets(Some(&Probe::Found(names)), &repo, &factory(vec![helper]));
        let lines: Vec<&str> = checks.iter().map(|check| check.summary.as_str()).collect();
        assert_eq!(
            lines,
            [
                "organization secret MW_NONE missing for acme/web",
                "secret MW_ORG missing",
                "variable MW_VAR missing",
            ]
        );
        assert!(
            checks
                .iter()
                .all(|check| check.status == super::super::Status::Fail)
        );
    }

    #[test]
    fn an_unreadable_store_is_a_warning_not_a_missing_secret() {
        let repo = repository(Some(RepoRole::Write));
        let mut helper = agent("a", "cursor", false);
        helper.references = vec![secret("MW_REPO", ReferenceScope::Unspecified)];
        let checks = secrets(
            Some(&Probe::Unavailable("GitHub answered 403: no".to_owned())),
            &repo,
            &factory(vec![helper]),
        );
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, super::super::Status::Warn);
    }

    #[test]
    fn actions_checks_cover_disabled_write_default_and_pull_requests() {
        let repo = repository(Some(RepoRole::Admin));
        let opens = factory(vec![agent("builder", "cursor", true)]);
        let disabled = Probe::Found(ActionsSettings {
            enabled: false,
            default_token: TokenPermissions::Read,
            can_create_pull_requests: false,
        });
        assert_eq!(
            actions(&disabled, &repo, &opens)[0].status,
            super::super::Status::Fail
        );

        let loose = Probe::Found(ActionsSettings {
            enabled: true,
            default_token: TokenPermissions::Write,
            can_create_pull_requests: false,
        });
        let checks = actions(&loose, &repo, &opens);
        assert_eq!(checks.len(), 2);
        assert!(
            checks[0]
                .summary
                .contains("default GITHUB_TOKEN permission is write")
        );
        assert!(checks[1].summary.contains("cannot create pull requests"));

        let tidy = Probe::Found(ActionsSettings {
            enabled: true,
            default_token: TokenPermissions::Read,
            can_create_pull_requests: false,
        });
        let quiet = factory(vec![agent("reviewer", "claude-code-action", false)]);
        assert_eq!(
            actions(&tidy, &repo, &quiet)[0].summary,
            "Actions enabled; default GITHUB_TOKEN permission is read"
        );
    }

    #[test]
    fn token_only_mode_fails_when_actions_cannot_create_pull_requests() {
        let repo = repository(Some(RepoRole::Admin));
        let off = Probe::Found(ActionsSettings {
            enabled: true,
            default_token: TokenPermissions::Read,
            can_create_pull_requests: false,
        });
        let mut token_only = factory(vec![agent("builder", "claude-code-action", true)]);
        token_only.token_only = true;
        let checks = actions(&off, &repo, &token_only);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, super::super::Status::Fail);
        assert!(checks[0].summary.contains("opens them with GITHUB_TOKEN"));

        let on = Probe::Found(ActionsSettings {
            enabled: true,
            default_token: TokenPermissions::Read,
            can_create_pull_requests: true,
        });
        assert_eq!(
            actions(&on, &repo, &token_only)[0].status,
            super::super::Status::Ok
        );

        let mut quiet = token_only.clone();
        quiet.agents = vec![agent("reviewer", "claude-code-action", false)];
        assert_eq!(
            actions(&off, &repo, &quiet)[0].status,
            super::super::Status::Ok,
            "no agent opens a pull request, so the setting does not matter"
        );
    }

    #[test]
    fn access_and_auth_lines_follow_the_role_and_the_scopes() {
        assert_eq!(
            access(&repository(Some(RepoRole::Admin))).summary,
            "acme/web: you have admin"
        );
        assert_eq!(
            access(&repository(Some(RepoRole::Read))).status,
            super::super::Status::Warn
        );
        assert_eq!(access(&repository(None)).status, super::super::Status::Warn);
        let mut archived = repository(Some(RepoRole::Admin));
        archived.archived = true;
        assert_eq!(access(&archived).status, super::super::Status::Fail);

        assert_eq!(
            auth(&identity(&["repo", "read:org"]), "GH_TOKEN").summary,
            "GitHub: signed in as alice via GH_TOKEN (repo, read:org)"
        );
        assert_eq!(
            auth(&identity(&["read:org"]), "GH_TOKEN").status,
            super::super::Status::Warn
        );
        assert_eq!(
            auth(&identity(&[]), "GH_TOKEN").status,
            super::super::Status::Ok
        );
    }
}

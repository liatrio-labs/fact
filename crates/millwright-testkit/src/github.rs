//! A stateful fake of the parts of the GitHub REST API that `mw plan` and `mw apply` use.
//!
//! Where [`ReplayTransport`](crate::http::ReplayTransport) plays back one recorded conversation,
//! this fake keeps a repository: labels, and the git objects and refs that hold the inventory.
//! It answers like GitHub does, including the answers that make apply interesting: a label that
//! already exists is `422`, and moving a ref to a commit that does not descend from it is `422`.
//! Tests can make writes fail from the n-th one on, and can run a closure just before a chosen
//! request to play another person's apply.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use millwright_adapters::http::{
    BoxFuture, HttpRequest, HttpResponse, HttpTransport, Method, TransportError,
};
use serde_json::{Value, json};

use crate::app::AppStore;
use crate::issues::IssueStore;
use crate::secrets::{REPOSITORY_ID, Store};

pub(crate) mod permissions;
mod projects;
mod pulls;

pub use crate::app::FakeConversion;
pub use crate::issues::FakeComment;
pub use crate::secrets::FakeOrgSecret;
pub use pulls::{FakeCheckRun, FakePullState, FakeReview};

const API: &str = "https://api.github.com";
const INVENTORY_REF: &str = "refs/mw/inventory";

/// A label of the fake repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeLabel {
    /// The name.
    pub name: String,
    /// The color, six hex digits.
    pub color: String,
    /// The description.
    pub description: String,
}

#[derive(Debug, Clone)]
struct Commit {
    tree: String,
    parent: Option<String>,
}

/// A pull request that a client opened against the fake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakePull {
    /// The number.
    pub number: u64,
    /// The title.
    pub title: String,
    /// The branch it comes from.
    pub head: String,
    /// The branch it targets.
    pub base: String,
    /// The description.
    pub body: String,
    /// The login that opened it.
    pub author: String,
    /// True for a draft.
    pub draft: bool,
    /// Where it stands.
    pub state: FakePullState,
    /// The commit at the head of its branch.
    pub sha: String,
    /// Its labels.
    pub labels: Vec<String>,
    /// Its reviews, oldest first.
    pub reviews: Vec<FakeReview>,
    /// The check runs of its head commit.
    pub checks: Vec<FakeCheckRun>,
}

type Race = Box<dyn FnMut(&FakeGitHub) + Send>;

struct Trigger {
    method: Method,
    contains: String,
    nth: usize,
    seen: usize,
    action: Option<Race>,
}

#[derive(Debug, Clone)]
struct FakeFile {
    text: String,
    commit: String,
}

#[derive(Default)]
struct State {
    projects: projects::Projects,
    labels: Vec<FakeLabel>,
    blobs: BTreeMap<String, String>,
    trees: BTreeMap<String, Vec<(String, String)>>,
    commits: BTreeMap<String, Commit>,
    refs: BTreeMap<String, String>,
    next: u64,
    writes: usize,
    fail_from: Option<usize>,
    triggers: Vec<Trigger>,
    requests: Vec<String>,
    read_only: bool,
    org_owner: bool,
    action_refs: BTreeMap<String, String>,
    remote_repos: BTreeSet<String>,
    repo_files: BTreeMap<(String, String, Option<String>), FakeFile>,
    repo_file_errors: BTreeMap<String, (u16, String)>,
    pulls: Vec<FakePull>,
    pull_files: BTreeMap<u64, Vec<String>>,
    runs: BTreeMap<String, (String, Option<String>)>,
    files: BTreeMap<String, String>,
    dispatches: Vec<(String, Value)>,
    secrets: Store,
    app: AppStore,
    issues: IssueStore,
    run_paths: BTreeMap<String, String>,
    can_create_pull_requests: bool,
    environments: BTreeMap<String, FakeEnvironment>,
    installed_apps: BTreeSet<String>,
    installations_error: Option<u16>,
}

#[derive(Debug, Clone, Default)]
struct FakeEnvironment {
    protected_branches: bool,
    custom_branch_policies: bool,
    branch_policies: Vec<(u64, String)>,
}

impl State {
    fn sha(&mut self) -> String {
        self.next += 1;
        format!("{:040x}", self.next)
    }
}

/// A fake GitHub with one repository. Cloning shares the repository, so two clients can act on
/// the same one.
#[derive(Clone)]
pub struct FakeGitHub {
    owner: String,
    repo: String,
    state: Arc<Mutex<State>>,
}

impl std::fmt::Debug for FakeGitHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FakeGitHub({}/{})", self.owner, self.repo)
    }
}

impl FakeGitHub {
    /// A repository `owner/repo` with no labels and no inventory.
    #[must_use]
    pub fn new(owner: &str, repo: &str) -> Self {
        Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            state: Arc::new(Mutex::new(State::default())),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Adds or replaces a label.
    pub fn put_label(&self, name: &str, color: &str, description: &str) {
        let mut state = self.lock();
        let label = FakeLabel {
            name: name.to_owned(),
            color: color.to_owned(),
            description: description.to_owned(),
        };
        match state.labels.iter_mut().find(|label| label.name == name) {
            Some(existing) => *existing = label,
            None => state.labels.push(label),
        }
    }

    /// Removes a label.
    pub fn remove_label(&self, name: &str) {
        self.lock().labels.retain(|label| label.name != name);
    }

    /// Every label.
    #[must_use]
    pub fn labels(&self) -> Vec<FakeLabel> {
        self.lock().labels.clone()
    }

    /// Writes the inventory as a commit on top of the current one, the way another apply would.
    pub fn put_inventory(&self, text: &str) {
        let mut state = self.lock();
        let blob = state.sha();
        state.blobs.insert(blob.clone(), text.to_owned());
        let tree = state.sha();
        state
            .trees
            .insert(tree.clone(), vec![("inventory.json".to_owned(), blob)]);
        let commit = state.sha();
        let parent = state.refs.get(INVENTORY_REF).cloned();
        state
            .commits
            .insert(commit.clone(), Commit { tree, parent });
        state.refs.insert(INVENTORY_REF.to_owned(), commit);
    }

    /// The text of `inventory.json` at the ref, if the ref exists.
    #[must_use]
    pub fn inventory_text(&self) -> Option<String> {
        let state = self.lock();
        let commit = state.commits.get(state.refs.get(INVENTORY_REF)?)?;
        let tree = state.trees.get(&commit.tree)?;
        let (_, blob) = tree.iter().find(|(path, _)| path == "inventory.json")?;
        state.blobs.get(blob).cloned()
    }

    /// How many commits the inventory ref has.
    #[must_use]
    pub fn inventory_commits(&self) -> usize {
        let state = self.lock();
        let mut count = 0;
        let mut at = state.refs.get(INVENTORY_REF).cloned();
        while let Some(sha) = at {
            count += 1;
            at = state
                .commits
                .get(&sha)
                .and_then(|commit| commit.parent.clone());
        }
        count
    }

    /// Makes a workflow run exist. `conclusion` is `None` while the run is in progress.
    pub fn put_run(&self, id: &str, status: &str, conclusion: Option<&str>) {
        self.lock().runs.insert(
            id.to_owned(),
            (status.to_owned(), conclusion.map(str::to_owned)),
        );
    }

    /// Names the files that pull request `number` changes.
    pub fn put_pull_files(&self, number: u64, paths: &[&str]) {
        self.lock().pull_files.insert(
            number,
            paths.iter().map(|path| (*path).to_owned()).collect(),
        );
    }

    /// Makes `reference` (a commit or tree sha) a snapshot of the repository that holds `files`.
    pub fn put_snapshot(&self, reference: &str, files: &[(&str, &str)]) {
        let mut state = self.lock();
        let mut entries = Vec::new();
        for (path, text) in files {
            let blob = state.sha();
            state.blobs.insert(blob.clone(), (*text).to_owned());
            entries.push(((*path).to_owned(), blob));
        }
        state.trees.insert(reference.to_owned(), entries);
    }

    /// The pull requests that clients opened.
    #[must_use]
    pub fn pulls(&self) -> Vec<FakePull> {
        self.lock().pulls.clone()
    }

    /// The files of a branch, by path. Empty when the branch does not exist.
    #[must_use]
    pub fn branch_files(&self, branch: &str) -> BTreeMap<String, String> {
        let state = self.lock();
        let Some(commit) = state
            .refs
            .get(&format!("refs/heads/{branch}"))
            .and_then(|sha| state.commits.get(sha))
        else {
            return BTreeMap::new();
        };
        state
            .trees
            .get(&commit.tree)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|(path, sha)| Some((path.clone(), state.blobs.get(sha)?.clone())))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Installs a GitHub App by slug on the fake repository/org (e.g. `millwright`).
    pub fn install_github_app(&self, slug: &str) {
        self.lock().installed_apps.insert(slug.to_owned());
    }

    /// Makes installation listing endpoints return `status` (e.g. `403`) to simulate tokens
    /// without org admin access.
    pub fn fail_installations(&self, status: Option<u16>) {
        self.lock().installations_error = status;
    }

    /// Installs the default `millwright` GitHub App on the fake repository.
    pub fn set_up_app(&self) {
        self.install_github_app("millwright");
    }

    /// Adds a repository secret, as if a person had set it.
    pub fn put_secret(&self, name: &str, value: &str) {
        self.lock()
            .secrets
            .repo
            .insert(name.to_owned(), value.to_owned());
    }

    /// The plaintext of a repository secret, which the fake could open.
    #[must_use]
    pub fn secret_value(&self, name: &str) -> Option<String> {
        self.lock().secrets.repo.get(name).cloned()
    }

    /// The names of the repository secrets.
    #[must_use]
    pub fn secret_names(&self) -> Vec<String> {
        self.lock().secrets.repo.keys().cloned().collect()
    }

    /// Adds an organization secret. `visibility` is `all`, `private`, or `selected`; a
    /// `selected` secret is shared with the repositories whose ids are in `repositories`.
    pub fn put_org_secret(&self, name: &str, value: &str, visibility: &str, repositories: &[u64]) {
        self.lock().secrets.org.insert(
            name.to_owned(),
            FakeOrgSecret {
                value: value.to_owned(),
                visibility: visibility.to_owned(),
                repositories: repositories.to_vec(),
            },
        );
    }

    /// An organization secret, as the fake keeps it.
    #[must_use]
    pub fn org_secret(&self, name: &str) -> Option<FakeOrgSecret> {
        self.lock().secrets.org.get(name).cloned()
    }

    /// The id that the fake gives the repository.
    #[must_use]
    pub const fn repository_id() -> u64 {
        REPOSITORY_ID
    }

    /// Creates the app of the fake with a new key, as if a person had set it up, and returns the
    /// key as PEM. It is not installed until [`install_app`](Self::install_app).
    #[must_use]
    pub fn register_app(&self, id: u64, slug: &str, permissions: &[(&str, &str)]) -> String {
        let permissions = permissions
            .iter()
            .map(|(scope, level)| ((*scope).to_owned(), (*level).to_owned()))
            .collect();
        self.lock().app.register(id, slug, permissions)
    }

    /// Installs the app on the repository with these permissions, or removes the installation
    /// when `permissions` is `None`.
    pub fn install_app(&self, permissions: Option<&[(&str, &str)]>) {
        self.lock().app.install(permissions.map(|held| {
            held.iter()
                .map(|(scope, level)| ((*scope).to_owned(), (*level).to_owned()))
                .collect()
        }));
    }

    /// The permissions of each installation token that the app minted, oldest first.
    #[must_use]
    pub fn minted_tokens(&self) -> Vec<BTreeMap<String, String>> {
        self.lock().app.minted()
    }

    /// Whether the app is installed on the repository.
    #[must_use]
    pub fn app_installed(&self) -> bool {
        self.lock().app.is_installed()
    }

    /// The permissions of the app, if it exists.
    #[must_use]
    pub fn app_permissions(&self) -> Option<BTreeMap<String, String>> {
        self.lock().app.app_permissions()
    }

    /// Makes GitHub accept `code` once, and create an app as described by `conversion`.
    pub fn expect_manifest_code(&self, code: &str, conversion: FakeConversion) {
        self.lock().app.expect_code(code, conversion);
    }

    /// An Actions variable of the repository.
    #[must_use]
    pub fn variable(&self, name: &str) -> Option<String> {
        self.lock().app.variables.get(name).cloned()
    }

    /// Sets an Actions variable, as if a person had.
    pub fn put_variable(&self, name: &str, value: &str) {
        self.lock()
            .app
            .variables
            .insert(name.to_owned(), value.to_owned());
    }

    /// Whether the repository has the deployment environment `name`.
    #[must_use]
    pub fn environment(&self, name: &str) -> bool {
        self.lock().environments.contains_key(name)
    }

    /// The custom deployment branch policies configured on environment `name`, if it exists and
    /// uses custom branch policies.
    #[must_use]
    pub fn environment_branches(&self, name: &str) -> Option<Vec<String>> {
        let state = self.lock();
        let env = state.environments.get(name)?;
        if !env.custom_branch_policies {
            return None;
        }
        Some(
            env.branch_policies
                .iter()
                .map(|(_, pat)| pat.clone())
                .collect(),
        )
    }

    /// Creates the deployment environment `name` without deployment branch restrictions.
    pub fn put_environment(&self, name: &str) {
        self.lock()
            .environments
            .insert(name.to_owned(), FakeEnvironment::default());
    }

    /// Creates the deployment environment `name` restricted to the repository's default branch.
    pub fn put_default_branch_environment(&self, name: &str) {
        let mut state = self.lock();
        state.next += 1;
        let id = state.next;
        state.environments.insert(
            name.to_owned(),
            FakeEnvironment {
                protected_branches: false,
                custom_branch_policies: true,
                branch_policies: vec![(id, "main".to_owned())],
            },
        );
    }

    /// Makes reading secret names fail with `403`, as it does for a credential without access.
    pub fn forbid_secret_names(&self, forbidden: bool) {
        self.lock().secrets.forbidden = forbidden;
    }

    /// Makes `reference` of another repository (`owner/repo`) name this commit, so that a tag can
    /// be resolved. Without it the fake answers `404`.
    pub fn put_commit(&self, repository: &str, reference: &str, sha: &str) {
        self.lock()
            .action_refs
            .insert(format!("{repository}@{reference}"), sha.to_owned());
    }

    /// A file at `path` on the default branch, for the contents API.
    pub fn put_file(&self, path: &str, text: &str) {
        self.lock().files.insert(path.to_owned(), text.to_owned());
    }

    /// The workflows that were started with `workflow_dispatch`, as the file name and the body
    /// of the request, in order.
    #[must_use]
    pub fn dispatches(&self) -> Vec<(String, Value)> {
        self.lock().dispatches.clone()
    }

    /// A pull request with this number, from `head`, with `body` as its description.
    pub fn put_pull(&self, number: u64, head: &str, body: &str) {
        let mut state = self.lock();
        state.pulls.retain(|pull| pull.number != number);
        let author = state.issues.factory().to_owned();
        let sha = state.sha();
        state.pulls.push(FakePull {
            number,
            title: format!("pull {number}"),
            head: head.to_owned(),
            base: "main".to_owned(),
            body: body.to_owned(),
            author,
            draft: false,
            state: FakePullState::Open,
            sha,
            labels: Vec::new(),
            reviews: Vec::new(),
            checks: Vec::new(),
        });
    }

    /// A review of a pull request, with its state in capitals: `APPROVED`, `CHANGES_REQUESTED`,
    /// or `COMMENTED`.
    pub fn put_review(&self, number: u64, login: &str, review: &str) {
        self.put_review_at(number, login, review, "2026-01-01T00:00:00Z");
    }

    /// A review of a pull request that was submitted at `submitted_at` (UTC, ISO 8601).
    pub fn put_review_at(&self, number: u64, login: &str, review: &str, submitted_at: &str) {
        for pull in &mut self.lock().pulls {
            if pull.number == number {
                pull.reviews.push(FakeReview {
                    login: login.to_owned(),
                    state: review.to_owned(),
                    body: String::new(),
                    submitted_at: submitted_at.to_owned(),
                });
            }
        }
    }

    /// An open issue.
    pub fn put_issue(&self, number: u64, title: &str) {
        self.lock().issues.put_issue(number, title, false);
    }

    /// An open pull request, which the issues API also lists but a task is never.
    pub fn put_pull_issue(&self, number: u64, title: &str) {
        self.lock().issues.put_issue(number, title, true);
    }

    /// Makes the search API find nothing, as when GitHub's search index has not caught up with
    /// a label change. Reads of the issues themselves still see every label.
    pub fn stale_search(&self) {
        self.lock().issues.stale_search();
    }

    /// Close an issue.
    pub fn close_issue(&self, number: u64) {
        self.lock().issues.close(number);
    }

    /// The description of an issue, or `None` when there is no such issue.
    #[must_use]
    pub fn issue_body(&self, number: u64) -> Option<String> {
        self.lock().issues.body_of(number)
    }

    /// Whether an issue exists and is open.
    #[must_use]
    pub fn issue_is_open(&self, number: u64) -> bool {
        self.lock().issues.is_open(number)
    }

    /// The numbers of the issues with exactly this title, open or closed.
    #[must_use]
    pub fn issues_titled(&self, title: &str) -> Vec<u64> {
        self.lock().issues.numbered(title)
    }

    /// The labels on an issue.
    #[must_use]
    pub fn issue_labels(&self, number: u64) -> std::collections::BTreeSet<String> {
        self.lock().issues.labels(number)
    }

    /// Someone puts a label on an issue.
    pub fn label_issue(&self, number: u64, label: &str) {
        self.lock().issues.put_label(number, label);
    }

    /// Someone takes a label off an issue.
    pub fn unlabel_issue(&self, number: u64, label: &str) {
        self.lock().issues.remove_label_of(number, label);
    }

    /// The people assigned to an issue.
    #[must_use]
    pub fn issue_assignees(&self, number: u64) -> std::collections::BTreeSet<String> {
        self.lock().issues.assignees(number)
    }

    /// What `login` may do in the repository: `admin`, `maintain`, `write`, `triage`, or `read`.
    pub fn put_role(&self, login: &str, role: &str) {
        self.lock().issues.put_role(login, role);
    }

    /// Make `login` an active member of the team `org/team`.
    pub fn put_team_member(&self, org: &str, team: &str, login: &str) {
        self.lock().issues.put_team_member(org, team, login);
    }

    /// The login that the client's writes are made as.
    pub fn set_factory_login(&self, login: &str) {
        self.lock().issues.set_factory(login);
    }

    /// Someone comments on an issue. Returns the comment id.
    #[allow(clippy::must_use_candidate)]
    pub fn put_comment(&self, number: u64, author: &str, association: &str, body: &str) -> u64 {
        self.lock()
            .issues
            .put_comment(number, author, association, body)
    }

    /// Someone comments on an issue at `created_at` (`2026-12-03T09:30:00Z`). Returns the id.
    #[allow(clippy::must_use_candidate)]
    pub fn put_comment_at(
        &self,
        number: u64,
        author: &str,
        association: &str,
        body: &str,
        created_at: &str,
    ) -> u64 {
        self.lock()
            .issues
            .put_comment_at(number, author, association, body, created_at)
    }

    /// Someone adds `label` to an issue at `created_at`, as the issue's events show.
    pub fn put_label_event_at(&self, number: u64, actor: &str, label: &str, created_at: &str) {
        self.lock()
            .issues
            .put_label_event_at(number, actor, label, created_at);
    }

    /// Someone other than the factory adds `label` to an issue, as the issue's events show.
    pub fn put_label_event(&self, number: u64, actor: &str, label: &str) {
        self.lock().issues.put_label_event(number, actor, label);
    }

    /// The comments on an issue, oldest first.
    #[must_use]
    pub fn issue_comments(&self, number: u64) -> Vec<FakeComment> {
        self.lock().issues.comments(number)
    }

    /// Stores a file in `repository` (`owner/repo`) at `path` (and optional `reference`) with
    /// `commit` as its latest commit SHA, for policy and contents reads.
    pub fn put_remote_file(
        &self,
        repository: &str,
        path: &str,
        reference: Option<&str>,
        text: &str,
        commit: &str,
    ) {
        let mut state = self.lock();
        state.remote_repos.insert(repository.to_owned());
        state.repo_files.insert(
            (
                repository.to_owned(),
                path.to_owned(),
                reference.map(str::to_owned),
            ),
            FakeFile {
                text: text.to_owned(),
                commit: commit.to_owned(),
            },
        );
    }

    /// Removes a file stored by [`put_remote_file`](Self::put_remote_file), leaving `repository`
    /// readable so contents queries return `404` while `GET /repos/{repository}` succeeds.
    pub fn remove_remote_file(&self, repository: &str, path: &str, reference: Option<&str>) {
        self.lock().repo_files.remove(&(
            repository.to_owned(),
            path.to_owned(),
            reference.map(str::to_owned),
        ));
    }

    /// Makes file/commit reads for `repository` (`owner/repo`) fail with `status` and `message`,
    /// or clears the failure when `error` is `None`.
    pub fn fail_remote_files(&self, repository: &str, error: Option<(u16, &str)>) {
        let mut state = self.lock();
        match error {
            Some((status, message)) => {
                state
                    .repo_file_errors
                    .insert(repository.to_owned(), (status, message.to_owned()));
            }
            None => {
                state.repo_file_errors.remove(repository);
            }
        }
    }

    /// A workflow run `id` of the workflow file `path`, for example
    /// `.github/workflows/mw-stage-coder.yml`.
    pub fn put_run_path(&self, id: &str, path: &str) {
        self.lock().run_paths.insert(id.to_owned(), path.to_owned());
    }

    /// Sets "Allow GitHub Actions to create and approve pull requests" (off by default).
    pub fn set_pull_request_creation(&self, allowed: bool) {
        self.lock().can_create_pull_requests = allowed;
    }

    /// Makes the owner of the repository an organization (the default is a user).
    pub fn set_org_owner(&self, org: bool) {
        self.lock().org_owner = org;
    }

    /// Makes the credential read-only (triage access) or lets it write again.
    pub fn set_read_only(&self, read_only: bool) {
        self.lock().read_only = read_only;
    }

    /// Makes the n-th write request (counting from zero) and every one after it fail with
    /// `400`. `None` makes writes work again.
    pub fn fail_writes_from(&self, nth: Option<usize>) {
        self.lock().fail_from = nth;
    }

    /// How many write requests have been made, counting the ones that failed.
    #[must_use]
    pub fn writes(&self) -> usize {
        self.lock().writes
    }

    /// Forgets the count of write requests.
    pub fn reset_writes(&self) {
        self.lock().writes = 0;
    }

    /// Every request so far, as `METHOD /path`.
    #[must_use]
    pub fn requests(&self) -> Vec<String> {
        self.lock().requests.clone()
    }

    /// Runs `action` once, just before the `nth` (from zero) request whose method is `method`
    /// and whose path contains `contains`. The action may change the repository, as if another
    /// person had acted in between.
    pub fn before_request(
        &self,
        method: Method,
        contains: &str,
        nth: usize,
        action: impl FnMut(&FakeGitHub) + Send + 'static,
    ) {
        self.lock().triggers.push(Trigger {
            method,
            contains: contains.to_owned(),
            nth,
            seen: 0,
            action: Some(Box::new(action)),
        });
    }

    fn fire(&self, method: Method, path: &str) {
        let due: Vec<Race> = {
            let mut state = self.lock();
            let mut due = Vec::new();
            for trigger in &mut state.triggers {
                if trigger.method == method && path.contains(&trigger.contains) {
                    if trigger.seen == trigger.nth
                        && let Some(action) = trigger.action.take()
                    {
                        due.push(action);
                    }
                    trigger.seen += 1;
                }
            }
            due
        };
        for mut action in due {
            action(self);
        }
    }

    fn answer(&self, request: &HttpRequest) -> HttpResponse {
        let path = request.url.strip_prefix(API).unwrap_or(&request.url);
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        self.fire(request.method, path);
        let body: Value = request
            .body
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or(Value::Null);
        let mut state = self.lock();
        state.requests.push(format!("{} {path}", request.method));
        if path == "/user" {
            return reply(200, &json!({ "id": 1, "login": "alice", "name": "Alice" }));
        }
        if path == "/graphql" && request.method == Method::Post {
            return state.projects.graphql(&body);
        }
        let authorization = request
            .headers
            .get("authorization")
            .map_or("", String::as_str);
        let repository = format!("{}/{}", self.owner, self.repo);
        if let Some(response) =
            state
                .app
                .route(request.method, path, authorization, &repository, &body)
        {
            return response;
        }
        if let Some(grant) = state.app.grant_of(authorization)
            && let Some(denied) = permissions::denied(&state, &grant, request.method, path)
        {
            return denied;
        }
        if request.method == Method::Get
            && let Some(rest) = path.strip_prefix("/repos/")
            && let Some(response) = route_repo_get(&mut state, path, rest, query, &repository)
        {
            return response;
        }
        if request.method == Method::Get && path.starts_with("/orgs/") && path.contains("/teams/") {
            return state.issues.membership(path);
        }
        if path == "/search/issues" && request.method == Method::Get {
            return state.issues.search(query);
        }
        let write = !matches!(request.method, Method::Get);
        if write {
            let nth = state.writes;
            state.writes += 1;
            if state.fail_from.is_some_and(|from| nth >= from) {
                return reply(400, &json!({ "message": "the test stopped this write" }));
            }
        }
        if let Some(response) =
            installations_route(&state, request.method, path, &self.owner, &self.repo)
        {
            return response;
        }
        let org_secrets = format!("/orgs/{}/actions/secrets", self.owner);
        if let Some(rest) = path.strip_prefix(&org_secrets) {
            return state
                .secrets
                .organization(request.method, rest, query, &body);
        }
        let prefix = format!("/repos/{}/{}", self.owner, self.repo);
        let Some(rest) = path.strip_prefix(&prefix) else {
            return not_found();
        };
        route(
            &mut state,
            request.method,
            rest,
            query,
            &body,
            (&self.owner, &self.repo),
        )
    }
}

pub(crate) fn reply(status: u16, body: &Value) -> HttpResponse {
    HttpResponse {
        status,
        headers: BTreeMap::new(),
        body: body.to_string(),
    }
}

fn route_repo_get(
    state: &mut State,
    path: &str,
    rest: &str,
    query: &str,
    repository: &str,
) -> Option<HttpResponse> {
    if let Some((owner, repo)) = rest.split_once('/')
        && !repo.contains('/')
    {
        let target_repo = format!("{owner}/{repo}");
        if target_repo != repository {
            if let Some((status, message)) = state.repo_file_errors.get(&target_repo) {
                return Some(reply(*status, &json!({ "message": message })));
            }
            if state.remote_repos.contains(&target_repo) {
                return Some(reply(
                    200,
                    &json!({
                        "full_name": target_repo,
                        "default_branch": "main",
                        "private": false,
                    }),
                ));
            }
            return Some(not_found());
        }
    }
    let parts: Vec<&str> = rest.splitn(3, '/').collect();
    if let [owner, repo, tail] = parts.as_slice() {
        let target_repo = format!("{owner}/{repo}");
        if let Some(raw_file) = tail.strip_prefix("contents/") {
            if let Some((status, message)) = state.repo_file_errors.get(&target_repo) {
                return Some(reply(*status, &json!({ "message": message })));
            }
            let file_path = decode(raw_file);
            let reference = query_param(query, "ref").map(decode);
            if let Some(file) = state
                .repo_files
                .get(&(target_repo.clone(), file_path, reference))
                .cloned()
            {
                let blob_sha = state.sha();
                return Some(reply(
                    200,
                    &json!({
                        "type": "file",
                        "sha": blob_sha,
                        "encoding": "base64",
                        "content": STANDARD.encode(&file.text),
                    }),
                ));
            }
            if target_repo != repository {
                return Some(not_found());
            }
        } else if *tail == "commits"
            && let Some(raw_file) = query_param(query, "path")
        {
            if let Some((status, message)) = state.repo_file_errors.get(&target_repo) {
                return Some(reply(*status, &json!({ "message": message })));
            }
            let file_path = decode(raw_file);
            let reference = query_param(query, "sha").map(decode);
            return Some(
                match state.repo_files.get(&(target_repo, file_path, reference)) {
                    Some(file) => reply(200, &json!([{ "sha": file.commit }])),
                    None => not_found(),
                },
            );
        }
    }
    if let Some((repo_name, reference)) = rest.split_once("/commits/")
        && !path.starts_with(&format!("/repos/{repository}/"))
    {
        let key = format!("{repo_name}@{reference}");
        let shipped = millwright_adapters::actions::PINS
            .iter()
            .find(|pin| format!("{}@{}", repo_of(pin.action), pin.tag) == key)
            .map(|pin| pin.sha.to_owned());
        return Some(match state.action_refs.get(&key).cloned().or(shipped) {
            Some(sha) => reply(200, &json!({ "sha": sha })),
            None => not_found(),
        });
    }
    None
}

pub(crate) fn not_found() -> HttpResponse {
    reply(404, &json!({ "message": "Not Found" }))
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{key}=")))
}

pub(crate) fn decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes
            .get(at + 1..at + 3)
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match (bytes.get(at), hex) {
            (Some(b'%'), Some(byte)) => {
                out.push(byte);
                at += 3;
            }
            (Some(byte), _) => {
                out.push(*byte);
                at += 1;
            }
            (None, _) => break,
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn label_json(label: &FakeLabel) -> Value {
    json!({
        "name": label.name,
        "color": label.color,
        "description": label.description,
        "node_id": format!("LA_{}", label.name),
    })
}

fn text(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn route(
    state: &mut State,
    method: Method,
    rest: &str,
    query: &str,
    body: &Value,
    (owner, repo): (&str, &str),
) -> HttpResponse {
    if let Some(response) = pulls::route(state, method, rest, query, body) {
        return response;
    }
    if method == Method::Post
        && let Some(response) = pulls::label(state, rest, body)
    {
        return response;
    }
    match (method, rest) {
        (Method::Get, "") => {
            let write = !state.read_only;
            reply(
                200,
                &json!({
                    "id": REPOSITORY_ID,
                    "full_name": format!("{owner}/{repo}"),
                    "default_branch": "main",
                    "private": true,
                    "visibility": "private",
                    "archived": false,
                    "owner": {
                        "login": owner,
                        "type": if state.org_owner { "Organization" } else { "User" }
                    },
                    "permissions": {
                        "admin": write, "maintain": write, "push": write, "triage": true, "pull": true
                    }
                }),
            )
        }
        (Method::Get, "/labels") => labels_page(state, query),
        (Method::Post, "/labels") => create_label(state, body),
        (Method::Get | Method::Patch | Method::Delete, other) if other.starts_with("/labels/") => {
            one_label(state, method, &decode(&other["/labels/".len()..]), body)
        }
        (Method::Get, other) if other.starts_with("/contents/") => {
            file_contents(state, &decode(&other["/contents/".len()..]))
        }
        (Method::Get, other) if other.starts_with("/pulls/") && other.ends_with("/files") => {
            pull_files(state, other, query)
        }
        (Method::Get, "/pulls") => open_pulls(state, query),
        (Method::Post, other)
            if other.starts_with("/actions/workflows/") && other.ends_with("/dispatches") =>
        {
            let file =
                other["/actions/workflows/".len()..other.len() - "/dispatches".len()].to_owned();
            state.dispatches.push((file, body.clone()));
            reply(204, &Value::Null)
        }
        (Method::Post, "/issues") => state.issues.create(body),
        (_, other)
            if other == "/issues"
                || other.starts_with("/issues/")
                || other.starts_with("/collaborators/") =>
        {
            state
                .issues
                .route(method, other, query, body)
                .unwrap_or_else(not_found)
        }
        (Method::Get, "/actions/permissions/workflow") => reply(
            200,
            &json!({
                "default_workflow_permissions": "read",
                "can_approve_pull_request_reviews": state.can_create_pull_requests
            }),
        ),
        (Method::Get | Method::Post, other) if other.starts_with("/actions/runs/") => {
            workflow_run(state, method, &other["/actions/runs/".len()..])
        }
        (_, other) if other.starts_with("/environments/") => {
            environment_route(state, method, &other["/environments/".len()..], body)
        }
        (_, other) if other == "/actions/variables" || other.starts_with("/actions/variables/") => {
            state
                .app
                .variables(method, &other["/actions/variables".len()..], body)
        }
        (_, other) if other.starts_with("/actions/") => state
            .secrets
            .repository(method, &other["/actions".len()..], query, body)
            .unwrap_or_else(not_found),
        _ => git(state, method, rest, body),
    }
}

fn installations_route(
    state: &State,
    method: Method,
    path: &str,
    owner: &str,
    repo: &str,
) -> Option<HttpResponse> {
    if method != Method::Get {
        return None;
    }
    let org_installations = format!("/orgs/{owner}/installations");
    if path == org_installations || path == "/user/installations" {
        if let Some(status) = state.installations_error {
            return Some(reply(status, &json!({ "message": "installations error" })));
        }
        let list: Vec<Value> = state
            .installed_apps
            .iter()
            .enumerate()
            .map(|(idx, slug)| {
                json!({
                    "id": idx as u64 + 1,
                    "app_slug": slug,
                    "repository_selection": "all",
                })
            })
            .collect();
        return Some(reply(200, &json!({ "installations": list })));
    }
    if path.starts_with("/user/installations/") && path.ends_with("/repositories") {
        return Some(reply(
            200,
            &json!({ "repositories": [{ "full_name": format!("{owner}/{repo}") }] }),
        ));
    }
    None
}

fn environment_json(name: &str, env: &FakeEnvironment) -> Value {
    let policy = if env.protected_branches || env.custom_branch_policies {
        json!({
            "protected_branches": env.protected_branches,
            "custom_branch_policies": env.custom_branch_policies,
        })
    } else {
        Value::Null
    };
    json!({ "name": name, "deployment_branch_policy": policy })
}

/// `GET/PUT /environments/{name}` and `GET/POST/DELETE /environments/{name}/deployment-branch-policies[/{id}]`.
fn environment_route(state: &mut State, method: Method, rest: &str, body: &Value) -> HttpResponse {
    let (name, sub) = match rest.split_once('/') {
        Some((name, sub)) => (decode(name), Some(sub)),
        None => (decode(rest), None),
    };
    match (method, sub) {
        (Method::Get, None) => state
            .environments
            .get(&name)
            .map_or_else(not_found, |env| reply(200, &environment_json(&name, env))),
        (Method::Put, None) => {
            if state.read_only {
                return reply(403, &json!({ "message": "Must have admin rights" }));
            }
            let entry = state.environments.entry(name.clone()).or_default();
            if let Some(policy) = body.get("deployment_branch_policy") {
                entry.protected_branches = policy
                    .get("protected_branches")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                entry.custom_branch_policies = policy
                    .get("custom_branch_policies")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            }
            reply(200, &environment_json(&name, entry))
        }
        (Method::Get, Some("deployment-branch-policies")) => {
            let Some(env) = state.environments.get(&name) else {
                return not_found();
            };
            let policies: Vec<Value> = env
                .branch_policies
                .iter()
                .map(|(id, pat)| json!({ "id": id, "name": pat }))
                .collect();
            reply(200, &json!({ "branch_policies": policies }))
        }
        (Method::Post, Some("deployment-branch-policies")) => {
            if state.read_only {
                return reply(403, &json!({ "message": "Must have admin rights" }));
            }
            if !state.environments.contains_key(&name) {
                return not_found();
            }
            let pat = body
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            state.next += 1;
            let id = state.next;
            if let Some(env) = state.environments.get_mut(&name) {
                env.branch_policies.push((id, pat.clone()));
            }
            reply(200, &json!({ "id": id, "name": pat }))
        }
        (Method::Delete, Some(rest)) if rest.starts_with("deployment-branch-policies/") => {
            if state.read_only {
                return reply(403, &json!({ "message": "Must have admin rights" }));
            }
            let Ok(target_id) = rest["deployment-branch-policies/".len()..].parse::<u64>() else {
                return not_found();
            };
            let Some(env) = state.environments.get_mut(&name) else {
                return not_found();
            };
            env.branch_policies.retain(|(id, _)| *id != target_id);
            reply(204, &Value::Null)
        }
        _ => not_found(),
    }
}

/// `GET /actions/runs/{id}` and `POST /actions/runs/{id}/cancel`.
fn workflow_run(state: &mut State, method: Method, rest: &str) -> HttpResponse {
    let (id, cancel) = rest
        .strip_suffix("/cancel")
        .map_or((rest, false), |id| (id, true));
    if let Some(path) = state
        .run_paths
        .get(id)
        .filter(|_| matches!(method, Method::Get) && !cancel)
    {
        return reply(200, &json!({ "path": format!("{path}@refs/heads/main") }));
    }
    let Some((status, conclusion)) = state.runs.get_mut(id) else {
        return not_found();
    };
    match (method, cancel) {
        (Method::Get, false) => reply(
            200,
            &json!({ "id": id, "status": status, "conclusion": conclusion }),
        ),
        (Method::Post, true) if status == "completed" => reply(
            409,
            &json!({ "message": "Cannot cancel a workflow run that is completed." }),
        ),
        (Method::Post, true) => {
            "completed".clone_into(status);
            *conclusion = Some("cancelled".to_owned());
            reply(202, &json!({}))
        }
        _ => not_found(),
    }
}

/// The changed files of a pull request, a page at a time as the real API lists them.
fn pull_files(state: &State, path: &str, query: &str) -> HttpResponse {
    let number: u64 = path
        .trim_start_matches("/pulls/")
        .trim_end_matches("/files")
        .parse()
        .unwrap_or(0);
    let value = |key: &str, default: usize| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(&format!("{key}=")))
            .and_then(|found| found.parse().ok())
            .unwrap_or(default)
    };
    let per_page = value("per_page", 30).max(1);
    let page = value("page", 1).max(1);
    let files: Vec<Value> = state
        .pull_files
        .get(&number)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .skip((page - 1) * per_page)
        .take(per_page)
        .map(|name| json!({ "filename": name, "status": "modified" }))
        .collect();
    reply(200, &Value::Array(files))
}

/// The pull requests whose branch is the one in `head=<owner>:<branch>`.
fn file_contents(state: &State, path: &str) -> HttpResponse {
    match state.files.get(path) {
        Some(content) => reply(
            200,
            &json!({
                "type": "file",
                "path": path,
                "name": path.rsplit('/').next().unwrap_or(path),
                "sha": format!("blob-{path}"),
                "size": content.len(),
                "encoding": "base64",
                "content": base64_of(content),
            }),
        ),
        None => not_found(),
    }
}

fn open_pulls(state: &State, query: &str) -> HttpResponse {
    let wanted = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("head="))
        .map(decode)
        .and_then(|head| head.split_once(':').map(|(_, branch)| branch.to_owned()));
    let wanted_state = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("state="))
        .unwrap_or("open");
    let listed: Vec<Value> = state
        .pulls
        .iter()
        .filter(|pull| match wanted_state {
            "all" => true,
            "closed" => pull.state != FakePullState::Open,
            _ => pull.state == FakePullState::Open,
        })
        .filter(|pull| wanted.as_deref().is_none_or(|branch| pull.head == branch))
        .map(pulls::pull_json)
        .collect();
    reply(200, &Value::Array(listed))
}

fn labels_page(state: &State, query: &str) -> HttpResponse {
    let number = |key: &str, default: usize| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(&format!("{key}=")))
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    };
    let per_page = number("per_page", 30).max(1);
    let page = number("page", 1).max(1);
    let labels: Vec<Value> = state
        .labels
        .iter()
        .skip((page - 1) * per_page)
        .take(per_page)
        .map(label_json)
        .collect();
    reply(200, &Value::Array(labels))
}

fn create_label(state: &mut State, body: &Value) -> HttpResponse {
    let Some(name) = text(body, "name") else {
        return reply(422, &json!({ "message": "Validation Failed" }));
    };
    if state
        .labels
        .iter()
        .any(|label| label.name.eq_ignore_ascii_case(&name))
    {
        return reply(
            422,
            &json!({
                "message": "Validation Failed",
                "errors": [{ "resource": "Label", "code": "already_exists", "field": "name" }]
            }),
        );
    }
    let label = FakeLabel {
        name,
        color: text(body, "color").unwrap_or_else(|| "ededed".to_owned()),
        description: text(body, "description").unwrap_or_default(),
    };
    let answer = label_json(&label);
    state.labels.push(label);
    reply(201, &answer)
}

fn one_label(state: &mut State, method: Method, name: &str, body: &Value) -> HttpResponse {
    let Some(at) = state.labels.iter().position(|label| label.name == name) else {
        return not_found();
    };
    match method {
        Method::Get => reply(200, &label_json(&state.labels[at])),
        Method::Delete => {
            state.labels.remove(at);
            HttpResponse {
                status: 204,
                headers: BTreeMap::new(),
                body: String::new(),
            }
        }
        _ => {
            let label = &mut state.labels[at];
            if let Some(color) = text(body, "color") {
                label.color = color;
            }
            if let Some(description) = text(body, "description") {
                label.description = description;
            }
            reply(200, &label_json(label))
        }
    }
}

fn git(state: &mut State, method: Method, rest: &str, body: &Value) -> HttpResponse {
    if matches!(method, Method::Get) {
        git_read(state, rest)
    } else {
        git_write(state, method, rest, body)
    }
}

fn git_read(state: &mut State, rest: &str) -> HttpResponse {
    match rest {
        other if other.starts_with("/git/ref/") => {
            let name = format!("refs/{}", &other["/git/ref/".len()..]);
            if name == MAIN_REF {
                ensure_main(state);
            }
            match state.refs.get(&name) {
                Some(sha) => reply(
                    200,
                    &json!({ "ref": name, "object": { "sha": sha, "type": "commit" } }),
                ),
                None => not_found(),
            }
        }
        other if other.starts_with("/git/commits/") => {
            match state.commits.get(&other["/git/commits/".len()..]) {
                Some(commit) => reply(200, &json!({ "tree": { "sha": commit.tree } })),
                None => not_found(),
            }
        }
        other if other.starts_with("/git/trees/") => {
            match state.trees.get(&other["/git/trees/".len()..]) {
                Some(entries) => reply(
                    200,
                    &json!({ "tree": entries
                        .iter()
                        .map(|(path, sha)| json!({ "path": path, "sha": sha, "type": "blob" }))
                        .collect::<Vec<_>>() }),
                ),
                None => not_found(),
            }
        }
        other if other.starts_with("/git/blobs/") => {
            match state.blobs.get(&other["/git/blobs/".len()..]) {
                Some(content) => reply(
                    200,
                    &json!({ "encoding": "base64", "content": base64_of(content) }),
                ),
                None => not_found(),
            }
        }
        _ => not_found(),
    }
}

fn git_write(state: &mut State, method: Method, rest: &str, body: &Value) -> HttpResponse {
    match (method, rest) {
        (Method::Post, "/pulls") => pulls::create(state, body),
        (Method::Post, "/git/blobs") => {
            let sha = state.sha();
            state
                .blobs
                .insert(sha.clone(), text(body, "content").unwrap_or_default());
            reply(201, &json!({ "sha": sha }))
        }
        (Method::Post, "/git/trees") => {
            let mut entries: Vec<(String, String)> = text(body, "base_tree")
                .and_then(|base| state.trees.get(&base).cloned())
                .unwrap_or_default();
            for entry in body
                .get("tree")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
            {
                let Some(path) = text(entry, "path") else {
                    continue;
                };
                entries.retain(|(existing, _)| *existing != path);
                if let Some(sha) = text(entry, "sha") {
                    entries.push((path, sha));
                }
            }
            let sha = state.sha();
            state.trees.insert(sha.clone(), entries);
            reply(201, &json!({ "sha": sha }))
        }
        (Method::Post, "/git/commits") => {
            let sha = state.sha();
            let commit = Commit {
                tree: text(body, "tree").unwrap_or_default(),
                parent: body
                    .get("parents")
                    .and_then(Value::as_array)
                    .and_then(|list| list.first())
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            };
            state.commits.insert(sha.clone(), commit);
            reply(201, &json!({ "sha": sha }))
        }
        (Method::Post, "/git/refs") => {
            let name = text(body, "ref").unwrap_or_default();
            if state.refs.contains_key(&name) {
                return reply(422, &json!({ "message": "Reference already exists" }));
            }
            let sha = text(body, "sha").unwrap_or_default();
            state.refs.insert(name, sha.clone());
            reply(201, &json!({ "object": { "sha": sha } }))
        }
        (Method::Patch, other) if other.starts_with("/git/refs/") => {
            let name = format!("refs/{}", &other["/git/refs/".len()..]);
            let Some(current) = state.refs.get(&name).cloned() else {
                return not_found();
            };
            let sha = text(body, "sha").unwrap_or_default();
            let forced = body.get("force").and_then(Value::as_bool).unwrap_or(false);
            let descends = state
                .commits
                .get(&sha)
                .is_some_and(|commit| commit.parent.as_deref() == Some(current.as_str()));
            if !forced && !descends {
                return reply(422, &json!({ "message": "Update is not a fast forward" }));
            }
            state.refs.insert(name, sha.clone());
            reply(200, &json!({ "object": { "sha": sha } }))
        }
        _ => not_found(),
    }
}

const MAIN_REF: &str = "refs/heads/main";

/// The default branch exists from the first time anything asks for it, with an empty tree.
fn ensure_main(state: &mut State) {
    if state.refs.contains_key(MAIN_REF) {
        return;
    }
    let tree = state.sha();
    state.trees.insert(tree.clone(), Vec::new());
    let commit = state.sha();
    state
        .commits
        .insert(commit.clone(), Commit { tree, parent: None });
    state.refs.insert(MAIN_REF.to_owned(), commit);
}

fn base64_of(text: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(text)
}

impl HttpTransport for FakeGitHub {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let response = self.answer(&request);
        Box::pin(async move { Ok(response) })
    }
}

/// Several fake repositories behind one transport, for a factory repository and its targets. A
/// request for `/repos/{owner}/{name}/...` goes to the repository with that name; any other path
/// goes to the first one, the home.
#[derive(Clone, Debug)]
pub struct FakeOrganization {
    repositories: Vec<FakeGitHub>,
}

impl FakeOrganization {
    /// The repositories. The first is the home repository.
    #[must_use]
    pub fn new(repositories: Vec<FakeGitHub>) -> Self {
        Self { repositories }
    }
}

impl HttpTransport for FakeOrganization {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let path = request.url.strip_prefix(API).unwrap_or(&request.url);
        let target = self
            .repositories
            .iter()
            .find(|fake| path.starts_with(&format!("/repos/{}/{}/", fake.owner, fake.repo)))
            .or_else(|| {
                self.repositories.iter().find(|fake| {
                    path == format!("/repos/{}/{}", fake.owner, fake.repo)
                        || path.starts_with(&format!("/repos/{}/{}?", fake.owner, fake.repo))
                })
            })
            .or_else(|| self.repositories.first());
        let response = target.map_or_else(not_found, |fake| fake.answer(&request));
        Box::pin(async move { Ok(response) })
    }
}

/// `owner/repo` of an action name that may carry a path.
fn repo_of(action: &str) -> String {
    action.splitn(3, '/').take(2).collect::<Vec<_>>().join("/")
}

//! `mw app` against a stateful fake of GitHub that also plays the browser.

use std::collections::BTreeMap;
use std::io::Read;
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anstream::{AutoStream, ColorChoice};
use clap::Parser;
use millwright_adapters::auth::BrowserOpener;
use millwright_adapters::http::HttpTransport;
use millwright_testkit::github::{FakeConversion, FakeGitHub};

use super::*;
use crate::cli::{Cli, Command};
use crate::testing::{self, Env, factory_path};

const STATE: &str = "0123456789abcdef0123456789abcdef";
const CODE: &str = "c0de0123456789abcdef";
const ALL: &[(&str, &str)] = &[
    ("actions", "write"),
    ("checks", "read"),
    ("contents", "write"),
    ("issues", "write"),
    ("metadata", "read"),
    ("organization_projects", "write"),
    ("pull_requests", "write"),
];

struct Typing(Option<String>, Vec<String>);

impl Paste for Typing {
    fn read(&mut self, prompt: &str) -> Result<String, Unreadable> {
        self.1.push(prompt.to_owned());
        self.0.clone().ok_or(Unreadable::NoInput)
    }
}

/// Plays the person: on the local address it loads the form and then comes back with a code;
/// on the page of the app it installs it.
#[derive(Debug)]
struct Person {
    github: FakeGitHub,
    code: String,
    pages: Arc<Mutex<Vec<String>>>,
    opened: Arc<Mutex<Vec<String>>>,
}

impl Person {
    fn new(github: &FakeGitHub) -> Self {
        Self {
            github: github.clone(),
            code: CODE.to_owned(),
            pages: Arc::default(),
            opened: Arc::default(),
        }
    }
}

fn get(address: &str, path: &str) -> String {
    let mut stream = TcpStream::connect(address).expect("the local server listens");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .expect("the request is sent");
    let mut body = String::new();
    stream.read_to_string(&mut body).expect("the page is read");
    body
}

impl BrowserOpener for Person {
    fn open(&self, url: &str) -> Result<(), String> {
        self.opened.lock().expect("lock").push(url.to_owned());
        if let Some(address) = url
            .strip_prefix("http://")
            .and_then(|rest| rest.strip_suffix('/'))
        {
            let address = address.to_owned();
            let pages = Arc::clone(&self.pages);
            let code = self.code.clone();
            std::thread::spawn(move || {
                let page = get(&address, "/");
                let state = page
                    .split("state=")
                    .nth(1)
                    .map(|rest| rest.chars().take(32).collect::<String>())
                    .expect("the form carries the state");
                pages.lock().expect("lock").push(page);
                get(&address, &format!("/callback?code={code}&state={state}"));
            });
        } else if url.contains("/installations/new") {
            self.github.install_app(Some(ALL));
        }
        Ok(())
    }
}

struct Run {
    code: u8,
    out: String,
    err: String,
}

fn fake() -> FakeGitHub {
    let github = FakeGitHub::new("acme", "web");
    github.expect_manifest_code(
        CODE,
        FakeConversion {
            id: 4242,
            slug: "acme-web-factory".to_owned(),
            permissions: ALL
                .iter()
                .map(|(scope, level)| ((*scope).to_owned(), (*level).to_owned()))
                .collect(),
        },
    );
    github
}

/// A copy of the `quiet` factory whose factory file also holds `extra`.
fn factory(extra: &str) -> String {
    let directory = factory_path("quiet");
    let path = std::path::Path::new(&directory).join(".millwright/agents/_factory.md");
    let text = std::fs::read_to_string(&path).expect("the factory file exists");
    let changed = text.replace("events:\n", &format!("{extra}events:\n"));
    std::fs::write(&path, changed).expect("the factory file is written");
    directory
}

fn setup(github: &FakeGitHub, person: Person, env: &[(&str, &str)]) -> AuthDeps {
    let transport = Arc::new(github.clone()) as Arc<dyn HttpTransport>;
    let mut deps = testing::deps(true, Some(transport));
    deps.browser = Arc::new(person);
    let mut map = BTreeMap::from([("GH_TOKEN".to_owned(), testing::fake_token())]);
    for (name, value) in env {
        map.insert((*name).to_owned(), (*value).to_owned());
    }
    deps.env = Arc::new(Env(map));
    deps
}

fn flow() -> Flow {
    Flow {
        state: Some(STATE.to_owned()),
        wait: Duration::from_secs(5),
        poll: Duration::from_millis(1),
        no_browser: false,
    }
}

fn app_run(args: &[&str], directory: &str, deps: &AuthDeps, paste: &mut Typing) -> Run {
    app_run_with(&flow(), args, directory, deps, paste)
}

fn app_run_with(
    flow: &Flow,
    args: &[&str],
    directory: &str,
    deps: &AuthDeps,
    paste: &mut Typing,
) -> Run {
    let mut line = vec!["mw", "--directory", directory, "--repo", "acme/web", "app"];
    line.extend_from_slice(args);
    let cli = Cli::try_parse_from(&line).expect("the command line parses");
    let Command::App(command) = &cli.command else {
        panic!("not an app command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    let code = run_with_deps(command, &cli.global, deps, (flow, paste), &mut output);
    let (out, err) = output.into_parts();
    Run {
        code,
        out: String::from_utf8(out.into_inner()).expect("stdout is text"),
        err: String::from_utf8(err.into_inner()).expect("stderr is text"),
    }
}

fn json_run(args: &[&str], directory: &str, deps: &AuthDeps) -> Run {
    let mut line = vec![
        "mw",
        "--json",
        "--directory",
        directory,
        "--repo",
        "acme/web",
        "app",
    ];
    line.extend_from_slice(args);
    let cli = Cli::try_parse_from(&line).expect("the command line parses");
    let Command::App(command) = &cli.command else {
        panic!("not an app command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain());
    let code = run_with_deps(
        command,
        &cli.global,
        deps,
        (&flow(), &mut quiet()),
        &mut output,
    );
    let (out, err) = output.into_parts();
    Run {
        code,
        out: String::from_utf8(out.into_inner()).expect("stdout is text"),
        err: String::from_utf8(err.into_inner()).expect("stderr is text"),
    }
}

fn plan_of(directory: &str, deps: &AuthDeps) -> Run {
    let line = ["mw", "--directory", directory, "--repo", "acme/web", "plan"];
    let cli = Cli::try_parse_from(line).expect("the command line parses");
    let Command::Plan(args) = &cli.command else {
        panic!("not a plan command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    let code = crate::plan::run_with_deps(args, &cli.global, deps, &mut output);
    let (out, err) = output.into_parts();
    Run {
        code,
        out: String::from_utf8(out.into_inner()).expect("stdout is text"),
        err: String::from_utf8(err.into_inner()).expect("stderr is text"),
    }
}

fn pem_header() -> String {
    format!("-----{} ", "BEGIN")
}

fn quiet() -> Typing {
    Typing(None, Vec::new())
}

fn link(state: &str) -> String {
    format!("{}?code={CODE}&state={state}", app::PAGE_URL)
}

fn assert_no_key(github: &FakeGitHub, run: &Run) {
    let key = github
        .secret_value(app::APP_KEY_SECRET)
        .expect("the key is stored");
    for text in [&run.out, &run.err] {
        assert!(!text.contains(&pem_header()), "a key header leaked: {text}");
        assert!(!text.contains(key.trim()), "the key leaked");
    }
}

/// An app that exists, is installed with `held`, and whose key is in a file that the
/// environment points at.
fn existing_app(github: &FakeGitHub, directory: &str, held: &[(&str, &str)]) -> AuthDeps {
    github.set_up_app();
    let pem = github.register_app(4242, "ours", held);
    github.install_app(Some(held));
    let key = std::path::Path::new(directory).join("key.pem");
    std::fs::write(&key, pem).expect("write the key");
    setup(
        github,
        Person::new(github),
        &[("MW_APP_PRIVATE_KEY", &key.display().to_string())],
    )
}

#[test]
fn the_browser_flow_creates_stores_and_waits_for_the_install() {
    let github = fake();
    let person = Person::new(&github);
    let opened = Arc::clone(&person.opened);
    let deps = setup(&github, person, &[]);
    let run = app_run(&["create"], &factory(""), &deps, &mut quiet());
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(
        run.out
            .contains("Created the app acme-web-factory and installed it on acme/web."),
        "{}",
        run.out
    );
    assert_eq!(github.variable("MW_APP_ID").as_deref(), Some("4242"));
    let key = github.secret_value("MW_APP_PRIVATE_KEY").expect("the key");
    assert!(key.starts_with(&format!("-----{}", "BEGIN")));
    assert_no_key(&github, &run);
    assert!(github.app_installed());
    let opened = opened.lock().expect("lock");
    assert!(opened[0].starts_with("http://127.0.0.1:"), "{opened:?}");
    assert_eq!(
        opened[1],
        "https://github.com/apps/acme-web-factory/installations/new"
    );
}

#[test]
fn the_form_goes_to_the_account_of_a_person_or_to_an_organization() {
    for (org, expected) in [
        (false, "https://github.com/settings/apps/new?state="),
        (
            true,
            "https://github.com/organizations/acme/settings/apps/new?state=",
        ),
    ] {
        let github = fake();
        github.set_org_owner(org);
        let person = Person::new(&github);
        let pages = Arc::clone(&person.pages);
        let deps = setup(&github, person, &[]);
        let run = app_run(&["create"], &factory(""), &deps, &mut quiet());
        assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
        let pages = pages.lock().expect("lock");
        assert!(
            pages[0].contains(&format!("{expected}{STATE}")),
            "{}",
            pages[0]
        );
    }
}

#[test]
fn the_manifest_asks_for_what_the_factory_needs_and_never_for_the_forbidden() {
    let github = fake();
    let person = Person::new(&github);
    let pages = Arc::clone(&person.pages);
    let deps = setup(&github, person, &[]);
    app_run(&["create"], &factory(""), &deps, &mut quiet());
    let pages = pages.lock().expect("lock");
    let page = &pages[0];
    for never in ["workflows", "administration", "&quot;secrets&quot;"] {
        assert!(!page.contains(never), "{never} is in the manifest: {page}");
    }
    assert!(
        page.contains("&quot;issues&quot;:&quot;write&quot;"),
        "{page}"
    );
}

#[test]
fn the_headless_flow_prints_a_link_and_takes_the_whole_address_back() {
    let github = fake();
    let deps = setup(&github, Person::new(&github), &[]);
    let mut paste = Typing(Some(link(STATE)), Vec::new());
    let run = app_run(&["create", "--headless"], &factory(""), &deps, &mut paste);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(
        run.out.contains(&format!("{}#m=", app::PAGE_URL)),
        "{}",
        run.out
    );
    assert!(run.out.contains(&format!("&s={STATE}")), "{}", run.out);
    assert_eq!(paste.1.len(), 1);
    assert_eq!(github.variable("MW_APP_ID").as_deref(), Some("4242"));
    assert!(!run.err.contains("bare code"), "{}", run.err);
    assert_no_key(&github, &run);
}

#[test]
fn a_machine_with_no_browser_gets_the_headless_flow_without_asking_for_it() {
    let github = fake();
    let person = Person::new(&github);
    let opened = Arc::clone(&person.opened);
    let deps = setup(&github, person, &[]);
    let mut paste = Typing(Some(link(STATE)), Vec::new());
    let flow = Flow {
        no_browser: true,
        ..flow()
    };
    let run = app_run_with(&flow, &["create"], &factory(""), &deps, &mut paste);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(run.err.contains("No browser found"), "{}", run.err);
    assert!(run.out.contains("#m="), "{}", run.out);
    assert!(
        opened
            .lock()
            .expect("lock")
            .iter()
            .all(|url| !url.starts_with("http://127.0.0.1")),
        "no local server was opened"
    );
}

#[test]
fn a_bare_code_works_and_says_that_it_could_not_check_the_state() {
    let github = fake();
    let deps = setup(&github, Person::new(&github), &[]);
    let mut paste = Typing(Some(format!("  {CODE}\n")), Vec::new());
    let run = app_run(&["create", "--headless"], &factory(""), &deps, &mut paste);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(
        run.err.contains("A bare code carries no `state`"),
        "{}",
        run.err
    );
}

#[test]
fn an_address_with_the_wrong_state_is_refused_and_nothing_is_written() {
    let github = fake();
    let deps = setup(&github, Person::new(&github), &[]);
    let mut paste = Typing(Some(link("ffffffffffffffffffffffffffffffff")), Vec::new());
    let run = app_run(&["create", "--headless"], &factory(""), &deps, &mut paste);
    assert_eq!(run.code, 2, "{}\n{}", run.out, run.err);
    assert!(run.err.contains("error[MW0611]"), "{}", run.err);
    assert_eq!(github.variable("MW_APP_ID"), None);
    assert_eq!(github.secret_value("MW_APP_PRIVATE_KEY"), None);
}

#[test]
fn something_that_is_not_a_code_is_refused() {
    let github = fake();
    let deps = setup(&github, Person::new(&github), &[]);
    let mut paste = Typing(Some("hello".to_owned()), Vec::new());
    let run = app_run(&["create", "--headless"], &factory(""), &deps, &mut paste);
    assert_eq!(run.code, 2);
    assert!(run.err.contains("error[MW0611]"), "{}", run.err);
}

#[test]
fn headless_without_a_terminal_or_a_pipe_says_what_to_do() {
    let github = fake();
    let deps = setup(&github, Person::new(&github), &[]);
    let run = app_run(&["create", "--headless"], &factory(""), &deps, &mut quiet());
    assert_eq!(run.code, 2);
    assert!(run.err.contains("error[MW0611]"), "{}", run.err);
    assert!(run.err.contains("pipe the code"), "{}", run.err);
}

#[test]
fn a_code_that_github_does_not_know_is_a_conversion_error() {
    let github = FakeGitHub::new("acme", "web");
    let deps = setup(&github, Person::new(&github), &[]);
    let mut paste = Typing(Some(CODE.to_owned()), Vec::new());
    let run = app_run(&["create", "--headless"], &factory(""), &deps, &mut paste);
    assert_eq!(run.code, 1, "{}\n{}", run.out, run.err);
    assert!(run.err.contains("error[MW0612]"), "{}", run.err);
    assert_eq!(github.variable("MW_APP_ID"), None);
}

#[test]
fn html_writes_the_page_and_prints_a_local_link() {
    let github = fake();
    let deps = setup(&github, Person::new(&github), &[]);
    let directory = factory("");
    let path = std::path::Path::new(&directory).join("app.html");
    let mut paste = Typing(Some(link(STATE)), Vec::new());
    let run = app_run(
        &["create", "--html", &path.display().to_string()],
        &directory,
        &deps,
        &mut paste,
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert_eq!(
        std::fs::read_to_string(&path).expect("the page was written"),
        app::PAGE
    );
    assert!(run.out.contains("file://"), "{}", run.out);
    assert!(run.out.contains("#m="), "{}", run.out);
}

#[cfg(unix)]
#[test]
fn save_key_writes_a_private_file_and_warns() {
    use std::os::unix::fs::PermissionsExt;
    let github = fake();
    let deps = setup(&github, Person::new(&github), &[]);
    let directory = factory("");
    let path: PathBuf = std::path::Path::new(&directory).join("app.pem");
    let run = app_run(
        &["create", "--save-key", &path.display().to_string()],
        &directory,
        &deps,
        &mut quiet(),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    let mode = std::fs::metadata(&path)
        .expect("the key file")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(
        std::fs::read_to_string(&path).expect("read the key"),
        github.secret_value("MW_APP_PRIVATE_KEY").expect("the key")
    );
    assert!(
        run.err.contains("The key file holds a secret"),
        "{}",
        run.err
    );
    assert_no_key(&github, &run);
}

#[test]
fn json_has_a_schema_and_no_key() {
    let github = fake();
    let deps = setup(&github, Person::new(&github), &[]);
    let run = json_run(&["create"], &factory(""), &deps);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    let document: serde_json::Value = serde_json::from_str(&run.out).expect("one JSON document");
    assert_eq!(document["schema"], "mw.app.create/v1");
    assert_eq!(document["id"], 4242);
    assert_eq!(document["installed"], true);
    assert!(!run.out.contains("BEGIN"), "{}", run.out);
}

#[test]
fn an_app_that_is_already_set_up_is_left_alone() {
    let github = fake();
    github.set_up_app();
    let deps = setup(&github, Person::new(&github), &[]);
    let before = github.requests().len();
    let run = app_run(&["create"], &factory(""), &deps, &mut quiet());
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(run.out.contains("already set up"), "{}", run.out);
    assert!(
        github.requests()[before..]
            .iter()
            .all(|request| request.starts_with("GET ")),
        "nothing was written"
    );
}

#[test]
fn a_shared_app_that_is_set_up_is_not_replaced_by_a_second_create() {
    let github = fake();
    github.set_org_owner(true);
    github.set_up_app();
    let deps = setup(&github, Person::new(&github), &[]);
    let before = github.requests().len();
    let run = app_run(
        &["create", "--shared", "--org", "acme"],
        &factory("identities:\n  github: { shared: true }\n"),
        &deps,
        &mut quiet(),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(run.out.contains("already set up"), "{}", run.out);
    assert!(
        github.requests()[before..]
            .iter()
            .all(|request| request.starts_with("GET ")),
        "nothing was written"
    );
}

#[test]
fn show_of_a_token_only_factory_is_json_with_json() {
    let github = fake();
    let deps = setup(&github, Person::new(&github), &[]);
    let directory = factory("identities:\n  github: { kind: actions-token }\n");
    let run = json_run(&["show"], &directory, &deps);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    let document: serde_json::Value = serde_json::from_str(&run.out).expect("one JSON document");
    assert_eq!(document["schema"], "mw.app.show/v1");
    assert_eq!(document["kind"], "actions-token");
    assert_eq!(document["app"], "none");
    let human = app_run(&["show"], &directory, &deps, &mut quiet());
    assert!(human.out.contains("There is no app."), "{}", human.out);
}

#[test]
fn an_existing_app_and_a_token_only_factory_do_not_create_one() {
    for extra in [
        "identities:\n  github: { existing: true }\n",
        "identities:\n  github: { kind: actions-token }\n",
    ] {
        let github = fake();
        let deps = setup(&github, Person::new(&github), &[]);
        let run = app_run(&["create"], &factory(extra), &deps, &mut quiet());
        assert_eq!(run.code, 2, "{extra}: {}\n{}", run.out, run.err);
        assert!(run.err.contains("error[MW0613]"), "{}", run.err);
        assert_eq!(github.variable("MW_APP_ID"), None);
    }
}

#[test]
fn shared_creates_an_app_with_every_permission_for_the_organization() {
    let github = fake();
    github.set_org_owner(true);
    let person = Person::new(&github);
    let pages = Arc::clone(&person.pages);
    let deps = setup(&github, person, &[]);
    let run = app_run(
        &["create", "--shared", "--org", "acme"],
        &factory("identities:\n  github: { shared: true }\n"),
        &deps,
        &mut quiet(),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    let page = pages.lock().expect("lock")[0].clone();
    assert!(
        page.contains("organizations/acme/settings/apps/new"),
        "{page}"
    );
    assert!(page.contains("organization_projects"), "{page}");
    assert!(!page.contains("workflows"), "{page}");
}

#[test]
fn show_says_what_exists_and_what_the_factory_needs() {
    let github = fake();
    let directory = factory("");
    let deps = existing_app(&github, &directory, ALL);
    let run = app_run(&["show"], &directory, &deps, &mut quiet());
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    insta::assert_snapshot!("show_ok", run.out);
}

#[test]
fn show_names_a_permission_the_app_lacks_and_exits_seven() {
    let github = fake();
    let directory = factory("");
    let deps = existing_app(&github, &directory, &[("metadata", "read")]);
    let run = app_run(&["show"], &directory, &deps, &mut quiet());
    assert_eq!(run.code, 7, "{}\n{}", run.out, run.err);
    insta::assert_snapshot!("show_missing_permission", run.out);
}

#[test]
fn show_without_a_key_says_it_did_not_ask_github() {
    let github = fake();
    github.set_up_app();
    let deps = setup(&github, Person::new(&github), &[]);
    let run = app_run(&["show"], &factory(""), &deps, &mut quiet());
    assert_eq!(run.code, 7, "{}\n{}", run.out, run.err);
    assert!(run.out.contains("not checked"), "{}", run.out);
    assert!(run.err.contains("App not verified"), "{}", run.err);
}

#[test]
fn show_before_create_points_at_create() {
    let github = fake();
    let deps = setup(&github, Person::new(&github), &[]);
    let run = app_run(&["show"], &factory(""), &deps, &mut quiet());
    assert_eq!(run.code, 7, "{}\n{}", run.out, run.err);
    insta::assert_snapshot!("show_not_set_up", run.out);
    assert!(run.err.contains("mw app create"), "{}", run.err);
}

#[test]
fn show_json_is_one_document() {
    let github = fake();
    github.set_up_app();
    let deps = setup(&github, Person::new(&github), &[]);
    let run = json_run(&["show"], &factory(""), &deps);
    let document: serde_json::Value = serde_json::from_str(&run.out).expect("one JSON document");
    assert_eq!(document["schema"], "mw.app.show/v1");
    assert_eq!(document["id"], 4242);
    assert_eq!(document["verified"], false);
    assert_eq!(document["app"], "managed");
}

#[test]
fn plan_makes_a_missing_permission_of_an_existing_app_a_manual_step() {
    let github = fake();
    let directory = factory("identities:\n  github: { existing: true, name: ours }\n");
    let deps = existing_app(&github, &directory, &[("metadata", "read")]);
    let run = plan_of(&directory, &deps);
    assert!(run.out.contains("! manual"), "{}\n{}", run.out, run.err);
    insta::assert_snapshot!("plan_existing_missing_permission", run.out);
}

#[test]
fn plan_makes_a_shared_app_that_is_not_installed_a_manual_step_for_its_owner() {
    let github = fake();
    github.set_up_app();
    let pem = github.register_app(4242, "platform-factory", ALL);
    let directory = factory("identities:\n  github: { shared: true, name: platform-factory }\n");
    let key = std::path::Path::new(&directory).join("key.pem");
    std::fs::write(&key, pem).expect("write the key");
    let deps = setup(
        &github,
        Person::new(&github),
        &[("MW_APP_PRIVATE_KEY", &key.display().to_string())],
    );
    let run = plan_of(&directory, &deps);
    assert!(run.out.contains("! manual"), "{}\n{}", run.out, run.err);
    assert!(run.out.contains("ask the owner"), "{}", run.out);
    insta::assert_snapshot!("plan_shared_not_installed", run.out);
}

#[test]
fn plan_with_a_set_up_app_and_no_key_has_no_app_rows() {
    let github = fake();
    github.set_up_app();
    let deps = setup(&github, Person::new(&github), &[]);
    let run = plan_of(&factory(""), &deps);
    assert!(!run.out.contains("app "), "{}", run.out);
}

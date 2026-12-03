//! `mw app create|show` (`docs/specs/0003-cli-ux.md`, "`mw app`"; `docs/specs/0006`).
//!
//! `create` makes the factory's GitHub App from a manifest, so the person clicks "Create" once
//! and never copies a key by hand. The key goes straight into an Actions secret; it is shown on
//! screen only when the person asks for a copy with `--save-key`. `show` reads what exists.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::time::Duration;

use millwright_adapters::app::{
    self, AppState, Callback, CallbackError, Converted, Live, ManifestError, ManifestInput, Owner,
    PasteError,
};
use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::block_on;
use millwright_adapters::secrets::{self, Scope};
use millwright_config::identity::IdentityKind;
use millwright_config::plan::FactoryShape;
use millwright_config::policy::RepoName;
use millwright_diag::{Diagnostic, codes};
use serde::Serialize;

use crate::auth::AuthDeps;
use crate::cli::{AppCommand, AppCreateArgs, GlobalArgs};
use crate::commands::not_implemented;
use crate::output::Output;
use crate::plan::{self, remote_failure};
use crate::policy::home_repo;
use crate::secrets::Unreadable;

const USAGE: u8 = 2;
const INCOMPLETE: u8 = 6;
const BLOCKED: u8 = 7;
const RUNTIME: u8 = 1;

/// What a shared app may do. A shared app serves factories that have not been written yet, so it
/// holds every permission that any factory can ask for (never `workflows`, `secrets`, or
/// `administration`).
const SHARED_PERMISSIONS: &[(&str, &str)] = &[
    ("actions", "write"),
    ("checks", "read"),
    ("contents", "write"),
    ("issues", "write"),
    ("metadata", "read"),
    ("organization_projects", "write"),
    ("pull_requests", "write"),
    ("statuses", "read"),
];

/// Where the pasted code comes from.
pub(crate) trait Paste {
    /// Asks for one line.
    fn read(&mut self, prompt: &str) -> Result<String, Unreadable>;
}

/// A prompt on the terminal, or one line of stdin when it is not one.
pub(crate) struct LivePaste {
    can_prompt: bool,
}

impl LivePaste {
    pub(crate) fn new(global: &GlobalArgs) -> Self {
        let ci = std::env::var("CI").ok();
        Self {
            can_prompt: !global.prompts_disabled(ci.as_deref()) && std::io::stderr().is_terminal(),
        }
    }
}

impl Paste for LivePaste {
    fn read(&mut self, prompt: &str) -> Result<String, Unreadable> {
        let stdin = std::io::stdin();
        if stdin.is_terminal() {
            if !self.can_prompt {
                return Err(Unreadable::NoInput);
            }
            return match cliclack::input(prompt).interact::<String>() {
                Ok(text) => Ok(text),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                    Err(Unreadable::Cancelled)
                }
                Err(error) => Err(Unreadable::Failed(error.to_string())),
            };
        }
        let mut text = String::new();
        stdin
            .lock()
            .take(64 * 1024)
            .read_to_string(&mut text)
            .map_err(|error| Unreadable::Failed(error.to_string()))?;
        if text.trim().is_empty() {
            return Err(Unreadable::NoInput);
        }
        Ok(text)
    }
}

/// The parts of the flow that tests replace.
pub(crate) struct Flow {
    /// The `state` value to use, or `None` for a random one.
    pub(crate) state: Option<String>,
    /// How long to wait for the person to come back from GitHub, and for the installation.
    pub(crate) wait: Duration,
    /// How often to ask GitHub whether the app is installed.
    pub(crate) poll: Duration,
    /// Whether this machine has no browser to open, so the headless flow is the only one.
    pub(crate) no_browser: bool,
}

impl Flow {
    pub(crate) fn live() -> Self {
        Self {
            state: None,
            wait: Duration::from_secs(600),
            poll: Duration::from_secs(3),
            no_browser: no_browser(),
        }
    }
}

/// A session over SSH, or a Linux machine with no display, cannot open a browser that the
/// person can see.
fn no_browser() -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    set("SSH_CONNECTION")
        || set("SSH_TTY")
        || (cfg!(target_os = "linux") && !set("DISPLAY") && !set("WAYLAND_DISPLAY"))
}

/// Run `mw app` and return the process exit code.
pub(crate) fn run<O: Write, E: Write>(
    command: &AppCommand,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    let mut paste = LivePaste::new(global);
    run_with_deps(
        command,
        global,
        &AuthDeps::live(),
        (&Flow::live(), &mut paste),
        output,
    )
}

pub(crate) fn run_with_deps<O: Write, E: Write>(
    command: &AppCommand,
    global: &GlobalArgs,
    deps: &AuthDeps,
    (flow, paste): (&Flow, &mut dyn Paste),
    output: &mut Output<O, E>,
) -> u8 {
    if matches!(command, AppCommand::RotateKey) {
        return not_implemented("mw app rotate-key", output);
    }
    plan::with_factory(global, output, |found, _resolved, shape, _graph, output| {
        if global.offline {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0707,
                    "`mw app` reads GitHub and cannot run offline",
                )
                .help("run it without --offline"),
            );
            return BLOCKED;
        }
        let Some(repo) = home_repo(&found.dir, global.repo.as_deref()) else {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "cannot tell which repository to use").help(
                    "pass --repo owner/name, or run mw in a checkout that has an `origin` remote",
                ),
            );
            return RUNTIME;
        };
        let client = match plan::client(global, deps) {
            Ok(client) => client,
            Err((diagnostic, exit)) => {
                output.diagnostic(&diagnostic);
                return exit;
            }
        };
        let context = Context {
            client: &client.client,
            repo: &repo,
            shape,
            deps,
            global,
        };
        let code = match command {
            AppCommand::Create(args) => create(&context, args, (flow, paste), output),
            AppCommand::Show => show(&context, output),
            AppCommand::RotateKey => RUNTIME,
        };
        for line in client.traces() {
            output.hint(&line);
        }
        code
    })
}

struct Context<'a> {
    client: &'a GitHubClient,
    repo: &'a RepoName,
    shape: &'a FactoryShape,
    deps: &'a AuthDeps,
    global: &'a GlobalArgs,
}

impl Context<'_> {
    fn now(&self) -> u64 {
        self.deps
            .clock
            .now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    }
}

fn runtime_failed<O: Write, E: Write>(
    error: impl std::fmt::Display,
    output: &mut Output<O, E>,
) -> u8 {
    output.diagnostic(
        &Diagnostic::new(&codes::MW0003, "could not run the async runtime").note(error.to_string()),
    );
    RUNTIME
}

fn github_failed<O: Write, E: Write>(
    error: &millwright_adapters::github::GitHubError,
    output: &mut Output<O, E>,
) -> u8 {
    let (diagnostic, exit) = remote_failure(error);
    output.diagnostic(&diagnostic);
    exit
}

fn existing_state<O: Write, E: Write>(
    context: &Context<'_>,
    key: Option<&str>,
    output: &mut Output<O, E>,
) -> Result<AppState, u8> {
    let names = block_on(secrets::names(
        context.client,
        context.repo.owner(),
        context.repo.name(),
    ))
    .ok()
    .and_then(Result::ok)
    .flatten();
    let exists = names.map(|names| names.has(app::APP_KEY_SECRET, None));
    match block_on(app::read(
        context.client,
        (context.repo.owner(), context.repo.name()),
        exists,
        key,
        context.now(),
    )) {
        Ok(Ok(state)) => Ok(state),
        Ok(Err(error)) => Err(github_failed(&error, output)),
        Err(error) => Err(runtime_failed(error, output)),
    }
}

#[derive(Serialize)]
struct CreateDocument {
    schema: &'static str,
    mw_version: &'static str,
    repository: String,
    name: String,
    created: bool,
    id: Option<u64>,
    slug: Option<String>,
    installed: bool,
    shared: bool,
    key_saved_to: Option<String>,
    permissions: BTreeMap<String, String>,
}

fn refuse_unless_creatable<O: Write, E: Write>(
    context: &Context<'_>,
    args: &AppCreateArgs,
    output: &mut Output<O, E>,
) -> Option<u8> {
    let identity = &context.shape.identity;
    if identity.kind == IdentityKind::GithubApp && (args.shared || identity.mw_manages_app()) {
        return None;
    }
    let reason = if identity.kind == IdentityKind::ActionsToken {
        "this factory uses the job's own token and has no app"
    } else {
        "this factory uses an app that already exists"
    };
    output.diagnostic(
        &Diagnostic::new(&codes::MW0613, "this factory does not create its own app")
            .note(reason)
            .help("see what the factory needs from its app: `mw app show`"),
    );
    Some(USAGE)
}

fn owner_of(context: &Context<'_>, args: &AppCreateArgs, kind: Option<&str>) -> Owner {
    match (&args.org, kind) {
        (Some(org), _) => Owner::Org(org.clone()),
        (None, Some("Organization")) => Owner::Org(context.repo.owner().to_owned()),
        _ => Owner::User,
    }
}

fn bind<O: Write, E: Write>(output: &mut Output<O, E>) -> Result<Callback, u8> {
    Callback::bind().map_err(|error| {
        output.diagnostic(
            &Diagnostic::new(&codes::MW0003, "cannot listen on 127.0.0.1")
                .note(error.to_string())
                .help("use `mw app create --headless` and paste the code back"),
        );
        RUNTIME
    })
}

fn wanted_permissions(context: &Context<'_>, args: &AppCreateArgs) -> BTreeMap<String, String> {
    if args.shared {
        SHARED_PERMISSIONS
            .iter()
            .map(|(scope, level)| ((*scope).to_owned(), (*level).to_owned()))
            .collect()
    } else {
        context.shape.app_permissions.clone()
    }
}

fn create<O: Write, E: Write>(
    context: &Context<'_>,
    args: &AppCreateArgs,
    (flow, paste): (&Flow, &mut dyn Paste),
    output: &mut Output<O, E>,
) -> u8 {
    let identity = &context.shape.identity;
    if let Some(exit) = refuse_unless_creatable(context, args, output) {
        return exit;
    }
    let state = match existing_state(context, None, output) {
        Ok(state) => state,
        Err(exit) => return exit,
    };
    if state.id.is_some() && state.key_exists == Some(true) {
        output.result(&format!(
            "The app {} is already set up for {}. `mw app show` lists what it can do.",
            identity.name, context.repo
        ));
        return 0;
    }
    let info = match block_on(
        context
            .client
            .repository(context.repo.owner(), context.repo.name()),
    ) {
        Ok(Ok(info)) => info,
        Ok(Err(error)) => return github_failed(&error, output),
        Err(error) => return runtime_failed(error, output),
    };
    let owner = owner_of(context, args, info.owner.as_ref().map(|o| o.kind.as_str()));
    let permissions = wanted_permissions(context, args);
    let Ok(state_value) = flow.state.clone().map_or_else(app::new_state, Ok) else {
        output.diagnostic(&Diagnostic::new(
            &codes::MW0003,
            "could not make a random value for the link",
        ));
        return RUNTIME;
    };
    let headless = args.headless || args.html.is_some() || flow.no_browser;
    if flow.no_browser && !args.headless && args.html.is_none() {
        output.hint("No browser found on this machine, so mw uses the headless flow.");
    }
    let callback = if headless {
        None
    } else {
        match bind(output) {
            Ok(callback) => Some(callback),
            Err(exit) => return exit,
        }
    };
    let redirect = match callback.as_ref().map(Callback::port) {
        Some(Ok(port)) => format!("http://127.0.0.1:{port}/callback"),
        Some(Err(error)) => return runtime_failed(error, output),
        None => format!("{}?code=", app::PAGE_URL),
    };
    let manifest = match app::manifest(&ManifestInput {
        name: &identity.name,
        url: &format!("https://github.com/{}", context.repo),
        redirect_url: &redirect,
        permissions: &permissions,
    }) {
        Ok(manifest) => manifest,
        Err(error) => return manifest_failed(&error, output),
    };
    output.hint(&format!(
        "Creating the GitHub App {} for {} ({}).",
        identity.name,
        context.repo,
        match &owner {
            Owner::User => "your account".to_owned(),
            Owner::Org(org) => format!("the organization {org}"),
        }
    ));
    let code = match callback {
        Some(callback) => {
            match browser_flow(
                context,
                &callback,
                &manifest,
                &owner,
                &state_value,
                flow,
                output,
            ) {
                Ok(code) => code,
                Err(exit) => return exit,
            }
        }
        None => {
            match headless_flow(
                &manifest,
                &owner,
                &state_value,
                args.html.as_deref(),
                paste,
                output,
            ) {
                Ok(code) => code,
                Err(exit) => return exit,
            }
        }
    };
    finish(context, args, &code, (&owner, permissions), flow, output)
}

fn manifest_failed<O: Write, E: Write>(error: &ManifestError, output: &mut Output<O, E>) -> u8 {
    let diagnostic = match error {
        ManifestError::NameTooLong(name) => Diagnostic::new(
            &codes::MW0613,
            format!("the app name `{name}` is longer than GitHub allows"),
        )
        .help("set `identities.github.name` to at most 34 characters"),
        ManifestError::ForbiddenPermission(scope) => Diagnostic::new(
            &codes::MW0613,
            format!("the factory app must never hold `{scope}`"),
        ),
    };
    output.diagnostic(&diagnostic);
    USAGE
}

fn browser_flow<O: Write, E: Write>(
    context: &Context<'_>,
    callback: &Callback,
    manifest: &serde_json::Value,
    owner: &Owner,
    state: &str,
    flow: &Flow,
    output: &mut Output<O, E>,
) -> Result<String, u8> {
    let form = app::local_page(manifest, &owner.form_url(state));
    let port = callback
        .port()
        .map_err(|error| runtime_failed(error, output))?;
    let url = format!("http://127.0.0.1:{port}/");
    output.hint("Opening your browser. Confirm the app on GitHub, then come back here.");
    if context.deps.browser.open(&url).is_err() {
        output.hint(&format!("Open this address in a browser: {url}"));
    }
    match callback.serve(&form, state, flow.wait) {
        Ok(code) => Ok(code),
        Err(CallbackError::WrongState) => {
            output.diagnostic(&paste_diagnostic(&PasteError::WrongState));
            Err(USAGE)
        }
        Err(CallbackError::TimedOut) => {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0611, "GitHub did not send you back in time")
                    .help("run `mw app create` again, or `mw app create --headless`"),
            );
            Err(INCOMPLETE)
        }
        Err(CallbackError::Io(error)) => {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "the local server failed").note(error.to_string()),
            );
            Err(RUNTIME)
        }
    }
}

fn headless_flow<O: Write, E: Write>(
    manifest: &serde_json::Value,
    owner: &Owner,
    state: &str,
    html: Option<&Path>,
    paste: &mut dyn Paste,
    output: &mut Output<O, E>,
) -> Result<String, u8> {
    let link = app::page_link(
        html.map_or(app::PAGE_URL, |_| "file:///page"),
        manifest,
        owner,
        state,
    );
    if let Some(path) = html {
        if let Err(error) = std::fs::write(path, app::PAGE) {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, format!("cannot write {}", path.display()))
                    .note(error.to_string()),
            );
            return Err(RUNTIME);
        }
        let fragment = link.split_once('#').map_or("", |(_, rest)| rest);
        output.result("Open this address in a browser on any machine:");
        output.result(&format!("  file://{}#{fragment}", absolute(path)));
    } else {
        output.result("Open this address in a browser on any machine:");
        output.result(&format!("  {link}"));
    }
    output.result("Confirm the app on GitHub. The page that follows shows a code.");
    let pasted = match paste.read("Paste the code, or the whole address of that page") {
        Ok(text) => text,
        Err(Unreadable::NoInput) => {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0611,
                    "there is no terminal to paste the code into",
                )
                .help("pipe the code or the address of the page into `mw app create --headless`"),
            );
            return Err(USAGE);
        }
        Err(Unreadable::Cancelled) => {
            output.hint("Cancelled. Nothing was created.");
            return Err(INCOMPLETE);
        }
        Err(Unreadable::Failed(message)) => {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "could not read what you pasted").note(message),
            );
            return Err(RUNTIME);
        }
    };
    match app::parse_paste(&pasted, state) {
        Ok(found) => {
            if !found.state_checked {
                output.hint(
                    "  A bare code carries no `state` value to check. Paste the whole address next time.",
                );
            }
            Ok(found.code)
        }
        Err(error) => {
            output.diagnostic(&paste_diagnostic(&error));
            Err(USAGE)
        }
    }
}

fn absolute(path: &Path) -> String {
    std::path::absolute(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string()
}

fn paste_diagnostic(error: &PasteError) -> Diagnostic {
    let note = match error {
        PasteError::NotACode => "what you pasted is not a code or an address with a code",
        PasteError::NoState => "the address has no `state` value, so it is not from this run",
        PasteError::WrongState => "the `state` value is not the one of this run",
    };
    Diagnostic::new(&codes::MW0611, "the pasted code cannot be used")
        .note(note)
        .help("run `mw app create --headless` again and paste what the page shows")
}

fn finish<O: Write, E: Write>(
    context: &Context<'_>,
    args: &AppCreateArgs,
    code: &str,
    (owner, permissions): (&Owner, BTreeMap<String, String>),
    flow: &Flow,
    output: &mut Output<O, E>,
) -> u8 {
    let converted = match block_on(app::convert(context.client, code)) {
        Ok(Ok(converted)) => converted,
        Ok(Err(error)) => {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0612,
                    "GitHub did not create the app from the code",
                )
                .note(error.to_string())
                .help("the code works once; run `mw app create` again for a new one"),
            );
            return RUNTIME;
        }
        Err(error) => return runtime_failed(error, output),
    };
    let saved = args
        .save_key
        .as_deref()
        .and_then(|path| match save_key(path, &converted) {
            Ok(()) => Some(path.display().to_string()),
            Err(error) => {
                output.hint(&format!(
                    "  Could not save the key to {}: {error}",
                    path.display()
                ));
                None
            }
        });
    if saved.is_some() {
        output.hint(
            "  The key file holds a secret. Keep it out of git and delete it when you no longer need it.",
        );
    }
    let info = match block_on(
        context
            .client
            .repository(context.repo.owner(), context.repo.name()),
    ) {
        Ok(Ok(info)) => info,
        Ok(Err(error)) => return github_failed(&error, output),
        Err(error) => return runtime_failed(error, output),
    };
    let scope = if matches!(owner, Owner::Org(_)) && args.shared {
        Scope::Org
    } else {
        Scope::Repo
    };
    let stored = block_on(app::store(
        context.client,
        (context.repo.owner(), context.repo.name(), info.id),
        &converted,
        scope,
    ));
    match stored {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0003,
                    "the app was created but its key could not be stored",
                )
                .note(error.to_string())
                .help(match &saved {
                    Some(_) => "the key is in the file you asked for; store it with `mw secrets set MW_APP_PRIVATE_KEY`",
                    None => "delete the app in its settings and run `mw app create --save-key <path>`",
                }),
            );
            return RUNTIME;
        }
        Err(error) => return runtime_failed(error, output),
    }
    output.hint(&format!(
        "  Stored the variable {} and the secret {}.",
        app::APP_ID_VARIABLE,
        app::APP_KEY_SECRET
    ));
    let installed = wait_installed(context, &converted, flow, output);
    report_created(
        context,
        &converted,
        (installed, args.shared, saved, permissions),
        output,
    )
}

fn save_key(path: &Path, converted: &Converted) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(converted.pem.as_bytes())
}

fn wait_installed<O: Write, E: Write>(
    context: &Context<'_>,
    converted: &Converted,
    flow: &Flow,
    output: &mut Output<O, E>,
) -> bool {
    let url = format!(
        "https://github.com/apps/{}/installations/new",
        converted.slug
    );
    output.hint("Install the app on the repository. Opening the page.");
    if context.deps.browser.open(&url).is_err() {
        output.hint(&format!("  Open this address in a browser: {url}"));
    }
    let attempts = (flow.wait.as_millis() / flow.poll.as_millis().max(1)).max(1);
    let waited = block_on(async {
        for attempt in 0..attempts {
            let state = app::read(
                context.client,
                (context.repo.owner(), context.repo.name()),
                Some(true),
                Some(converted.pem.as_str()),
                context.now(),
            )
            .await;
            if matches!(
                state,
                Ok(AppState {
                    live: Some(Live::Checked {
                        installed: true,
                        ..
                    }),
                    ..
                })
            ) {
                return true;
            }
            if attempt + 1 < attempts {
                context.deps.sleeper.sleep(flow.poll).await;
            }
        }
        false
    });
    waited.unwrap_or(false)
}

fn report_created<O: Write, E: Write>(
    context: &Context<'_>,
    converted: &Converted,
    (installed, shared, saved, permissions): (bool, bool, Option<String>, BTreeMap<String, String>),
    output: &mut Output<O, E>,
) -> u8 {
    if context.global.json {
        let document = CreateDocument {
            schema: "mw.app.create/v1",
            mw_version: env!("CARGO_PKG_VERSION"),
            repository: context.repo.to_string(),
            name: context.shape.identity.name.clone(),
            created: true,
            id: Some(converted.id),
            slug: Some(converted.slug.clone()),
            installed,
            shared,
            key_saved_to: saved,
            permissions,
        };
        match serde_json::to_string_pretty(&document) {
            Ok(text) => output.result(&text),
            Err(error) => return runtime_failed(error, output),
        }
    } else if installed {
        output.result(&format!(
            "Created the app {} and installed it on {}. `mw plan` shows what the factory needs next.",
            converted.slug, context.repo
        ));
    } else {
        output.result(&format!(
            "Created the app {}. It is not installed on {} yet.",
            converted.slug, context.repo
        ));
        output.hint(&format!(
            "  Install it at https://github.com/apps/{}/installations/new, then run `mw app show`.",
            converted.slug
        ));
    }
    if installed { 0 } else { INCOMPLETE }
}

#[derive(Serialize)]
struct ShowDocument {
    schema: &'static str,
    mw_version: &'static str,
    repository: String,
    name: String,
    kind: &'static str,
    app: &'static str,
    id: Option<u64>,
    key_stored: Option<bool>,
    verified: bool,
    slug: Option<String>,
    installed: Option<bool>,
    permissions: Vec<PermissionLine>,
    ok: bool,
}

#[derive(Serialize)]
struct PermissionLine {
    scope: String,
    wanted: String,
    held: Option<String>,
    ok: Option<bool>,
}

fn show<O: Write, E: Write>(context: &Context<'_>, output: &mut Output<O, E>) -> u8 {
    let identity = &context.shape.identity;
    let key = plan::app_check(context.shape, context.deps).and_then(|check| check.key);
    let state = match existing_state(context, key.as_deref(), output) {
        Ok(state) => state,
        Err(exit) => return exit,
    };
    if identity.kind == IdentityKind::ActionsToken {
        return show_no_app(context, output);
    }
    let (slug, installed, held) = match &state.live {
        Some(Live::Checked {
            slug,
            installed,
            permissions,
        }) => (Some(slug.clone()), Some(*installed), Some(permissions)),
        _ => (None, None, None),
    };
    let lines: Vec<PermissionLine> = context
        .shape
        .app_permissions
        .iter()
        .map(|(scope, wanted)| {
            let held_level = held.and_then(|held| held.get(scope).cloned());
            PermissionLine {
                scope: scope.clone(),
                wanted: wanted.clone(),
                ok: held.map(|_| {
                    held_level
                        .as_deref()
                        .is_some_and(|level| app::covers(level, wanted))
                }),
                held: held_level,
            }
        })
        .collect();
    let ok = state.id.is_some()
        && state.key_exists != Some(false)
        && installed == Some(true)
        && lines.iter().all(|line| line.ok == Some(true));
    if context.global.json {
        let document = ShowDocument {
            schema: "mw.app.show/v1",
            mw_version: env!("CARGO_PKG_VERSION"),
            repository: context.repo.to_string(),
            name: identity.name.clone(),
            kind: "github-app",
            app: if identity.shared {
                "shared"
            } else if identity.mw_manages_app() {
                "managed"
            } else {
                "existing"
            },
            id: state.id,
            key_stored: state.key_exists,
            verified: held.is_some(),
            slug,
            installed,
            permissions: lines,
            ok,
        };
        match serde_json::to_string_pretty(&document) {
            Ok(text) => output.result(&text),
            Err(error) => return runtime_failed(error, output),
        }
    } else {
        show_lines(context, &state, installed, &lines, output);
    }
    if ok { 0 } else { BLOCKED }
}

fn show_no_app<O: Write, E: Write>(context: &Context<'_>, output: &mut Output<O, E>) -> u8 {
    if !context.global.json {
        output.result(
            "This factory uses the job's own token (`kind: actions-token`). There is no app.",
        );
        return 0;
    }
    let document = ShowDocument {
        schema: "mw.app.show/v1",
        mw_version: env!("CARGO_PKG_VERSION"),
        repository: context.repo.to_string(),
        name: context.shape.identity.name.clone(),
        kind: "actions-token",
        app: "none",
        id: None,
        key_stored: None,
        verified: false,
        slug: None,
        installed: None,
        permissions: Vec::new(),
        ok: true,
    };
    match serde_json::to_string_pretty(&document) {
        Ok(text) => {
            output.result(&text);
            0
        }
        Err(error) => runtime_failed(error, output),
    }
}

fn show_lines<O: Write, E: Write>(
    context: &Context<'_>,
    state: &AppState,
    installed: Option<bool>,
    lines: &[PermissionLine],
    output: &mut Output<O, E>,
) {
    let identity = &context.shape.identity;
    let who = if identity.shared {
        "shared with other factories; mw does not change it"
    } else if identity.mw_manages_app() {
        "made by mw"
    } else {
        "exists already; mw does not change it"
    };
    output.result(&format!("GitHub App {} ({who})", identity.name));
    output.result(&format!(
        "  app id        {}",
        state.id.map_or_else(
            || format!("not set (variable {})", app::APP_ID_VARIABLE),
            |id| format!("{id} (variable {})", app::APP_ID_VARIABLE)
        )
    ));
    output.result(&format!(
        "  private key   {}",
        match state.key_exists {
            Some(true) => format!("stored (secret {})", app::APP_KEY_SECRET),
            Some(false) => format!("not stored (secret {})", app::APP_KEY_SECRET),
            None => "unknown: GitHub does not show the secrets to this token".to_owned(),
        }
    ));
    output.result(&format!(
        "  installation  {}",
        match (&state.live, installed) {
            (Some(Live::Rejected), _) => {
                "GitHub does not accept the key for this app id".to_owned()
            }
            (_, Some(true)) => format!("installed on {}", context.repo),
            (_, Some(false)) => format!("not installed on {}", context.repo),
            _ => "not checked".to_owned(),
        }
    ));
    if !lines.is_empty() {
        output.result("  permissions");
        for line in lines {
            let (mark, text) = match (&line.ok, &line.held) {
                (Some(true), _) => ("✓", line.wanted.clone()),
                (Some(false), Some(held)) => ("!", format!("{} (held: {held})", line.wanted)),
                (Some(false), None) => ("!", format!("{} (not held)", line.wanted)),
                (None, _) => ("-", line.wanted.clone()),
            };
            output.result(&format!("    {mark} {}: {text}", line.scope));
        }
    }
    if state.live.is_none() && state.id.is_some() {
        output.hint(plan::UNVERIFIED_APP);
    }
    if state.id.is_none() {
        output.hint("  Set it up with `mw app create`.");
    }
}

#[cfg(test)]
mod tests;

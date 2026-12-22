//! The `fact` command tree: global flags, every v0.1 command, and their flags.
//!
//! See `docs/specs/0003-cli-ux.md`. The tree is complete; the commands behind it arrive
//! slice by slice (`docs/roadmap.md`).

// `expect` is not usable here: rustc 1.89 and newer compilers disagree about which parsed
// fields count as dead in test builds, so the expectation is unfulfilled on one of them.
#![allow(
    dead_code,
    reason = "every command is a stub; the parsed values are read as each slice lands"
)]
#![expect(
    clippy::struct_excessive_bools,
    reason = "each bool is one command-line flag"
)]
#![expect(
    clippy::doc_markdown,
    reason = "doc comments are help text, and clap prints backticks literally"
)]

use std::path::PathBuf;

use clap::builder::BoolishValueParser;
use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};

const ABOUT: &str = "Define your software factory as code.";

const LONG_ABOUT: &str = "\
Define your software factory as code.

A factory is a directory of Markdown files, one per agent (default: .fact/agents/).
fact validates the files, infers the flow graph from their triggers, shows a plan, and
applies it to your systems. Jobs on your event source call fact to run each stage.

Docs: https://github.com/liatrio-labs/fact";

const AFTER_HELP: &str = "\
Examples:
  fact init                 Write a starter factory directory
  fact validate             Check the agent files
  fact plan                 Show what apply would change

Run `fact <command> --help` for the flags and examples of one command.";

/// The `fact` binary.
#[derive(Debug, Parser)]
#[command(
    name = "fact",
    version,
    about = ABOUT,
    long_about = LONG_ABOUT,
    after_help = AFTER_HELP,
    arg_required_else_help = true,
    subcommand_required = true,
)]
pub(crate) struct Cli {
    #[command(flatten)]
    pub(crate) global: GlobalArgs,

    #[command(subcommand)]
    pub(crate) command: Command,
}

/// Flags that every command accepts, before or after the command name.
#[derive(Debug, Clone, Args)]
#[command(next_help_heading = "Global options")]
pub(crate) struct GlobalArgs {
    /// Run as if started in this directory.
    #[arg(short = 'C', long = "directory", value_name = "DIR", global = true)]
    pub(crate) directory: Option<PathBuf>,

    /// The factory directory [default: .fact/agents/ at the repository root].
    #[arg(long, value_name = "PATH", env = "FACT_DIR", global = true)]
    pub(crate) dir: Option<PathBuf>,

    /// Override the target repository of the repository adapter.
    #[arg(long, value_name = "NAME", env = "FACT_REPO", global = true)]
    pub(crate) repo: Option<String>,

    /// Print one machine-readable JSON document on stdout. Implies --no-input.
    #[arg(long, global = true)]
    pub(crate) json: bool,

    /// When to use color. NO_COLOR and CLICOLOR_FORCE are honored with `auto`.
    #[arg(
        long,
        value_enum,
        value_name = "WHEN",
        default_value_t = ColorWhen::Auto,
        global = true
    )]
    pub(crate) color: ColorWhen,

    /// Never prompt. Also set when CI is set.
    #[arg(long, env = "FACT_NO_INPUT", value_parser = BoolishValueParser::new(), global = true)]
    pub(crate) no_input: bool,

    /// Make no network requests. Commands that need it exit 7; `doctor` and `validate` skip those steps.
    #[arg(long, env = "FACT_OFFLINE", value_parser = BoolishValueParser::new(), global = true)]
    pub(crate) offline: bool,

    /// Answer yes to confirmations.
    #[arg(short = 'y', long, global = true)]
    pub(crate) yes: bool,

    /// Print only errors and results.
    #[arg(short = 'q', long, conflicts_with = "verbose", global = true)]
    pub(crate) quiet: bool,

    /// More detail on stderr. Repeat for more (-vv includes HTTP request lines).
    #[arg(short = 'v', long, action = ArgAction::Count, global = true)]
    pub(crate) verbose: u8,
}

impl GlobalArgs {
    /// Whether fact may ask the user a question.
    ///
    /// Prompts need a TTY, and fact never prompts with `--no-input`, `--json`, or a `CI` variable
    /// that is set, even when empty (spec 0003, rule 5). The TTY check lives with the prompt code.
    pub(crate) fn prompts_disabled(&self, ci: Option<&str>) -> bool {
        self.no_input || self.json || ci.is_some()
    }
}

/// Values of `--color`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum ColorWhen {
    /// Color when stdout is a terminal and the environment allows it.
    Auto,
    /// Always use color.
    Always,
    /// Never use color.
    Never,
}

/// Every v0.1 command. Display order puts the main loop first.
#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Set up a factory directory with starter agent files.
    #[command(display_order = 1, after_help = INIT_EXAMPLES)]
    Init(InitArgs),

    /// Check the agent files, the flow graph, and the org policy.
    #[command(display_order = 2, after_help = VALIDATE_EXAMPLES)]
    Validate(ValidateArgs),

    /// Show what apply would change, without changing anything.
    #[command(display_order = 3, after_help = PLAN_EXAMPLES)]
    Plan(PlanArgs),

    /// Make the real systems match the factory directory.
    #[command(display_order = 4, after_help = APPLY_EXAMPLES)]
    Apply(ApplyArgs),

    /// Show what is in flight.
    #[command(display_order = 5, after_help = STATUS_EXAMPLES)]
    Status(StatusArgs),

    /// Print the flow graph inferred from the triggers.
    #[command(display_order = 10, after_help = GRAPH_EXAMPLES)]
    Graph(GraphArgs),

    /// Check the environment, credentials, and permissions.
    #[command(display_order = 11, after_help = DOCTOR_EXAMPLES)]
    Doctor,

    /// Restart the failed stage of a task.
    #[command(display_order = 12, after_help = RETRY_EXAMPLES)]
    Retry(ItemArgs),

    /// Stop a task and cancel provider runs where supported.
    #[command(display_order = 13, after_help = CANCEL_EXAMPLES)]
    Cancel(ItemArgs),

    /// Remove everything fact owns, and nothing else.
    #[command(display_order = 14, after_help = DESTROY_EXAMPLES)]
    Destroy,

    /// Manage the secrets that agent files reference.
    #[command(
        display_order = 20,
        subcommand_required = true,
        arg_required_else_help = true,
        after_help = SECRETS_GROUP_EXAMPLES
    )]
    #[command(subcommand)]
    Secrets(SecretsCommand),

    /// Manage local credentials.
    #[command(
        display_order = 22,
        subcommand_required = true,
        arg_required_else_help = true,
        after_help = AUTH_GROUP_EXAMPLES
    )]
    #[command(subcommand)]
    Auth(AuthCommand),

    /// Sign in to Cursor / Grok Build via browser PKCE login.
    #[command(display_order = 23, after_help = LOGIN_EXAMPLES)]
    Login(LoginArgs),

    /// Remove stored Cursor / Grok Build credentials.
    #[command(display_order = 24, after_help = LOGOUT_EXAMPLES)]
    Logout,

    /// Explain an error or lint code at length.
    #[command(display_order = 30, after_help = EXPLAIN_EXAMPLES)]
    Explain(ExplainArgs),

    /// Print the JSON Schema for agent files or _factory.md.
    #[command(
        display_order = 31,
        after_help = SCHEMA_EXAMPLES,
        override_usage = "fact schema <KIND>\n       fact schema --out <DIR>"
    )]
    Schema(SchemaArgs),

    /// Print shell completions.
    #[command(display_order = 32, after_help = COMPLETIONS_EXAMPLES)]
    Completions(CompletionsArgs),

    /// Export the factory to another specification format.
    #[command(
        display_order = 33,
        subcommand_required = true,
        arg_required_else_help = true,
        after_help = EXPORT_GROUP_EXAMPLES
    )]
    #[command(subcommand)]
    Export(ExportCommand),

    /// Run a stage or route a signal. Used by generated jobs.
    #[command(
        display_order = 40,
        subcommand_required = true,
        arg_required_else_help = true,
        after_help = RUN_GROUP_EXAMPLES
    )]
    #[command(subcommand)]
    Run(RunCommand),

    /// Handle timeouts, cooldowns, and stuck tasks. Used by the scheduled job.
    #[command(display_order = 41, after_help = RECONCILE_EXAMPLES)]
    Reconcile(ReconcileArgs),

    /// Update fact itself.
    #[command(
        name = "self",
        display_order = 42,
        subcommand_required = true,
        arg_required_else_help = true,
        after_help = SELF_GROUP_EXAMPLES
    )]
    #[command(subcommand)]
    SelfCommand(SelfCommand),
}

impl Command {
    /// The command as the user types it, for messages.
    pub(crate) fn path(&self) -> &'static str {
        match self {
            Self::Init(_) => "init",
            Self::Validate(_) => "validate",
            Self::Plan(_) => "plan",
            Self::Apply(_) => "apply",
            Self::Status(_) => "status",
            Self::Graph(_) => "graph",
            Self::Doctor => "doctor",
            Self::Retry(_) => "retry",
            Self::Cancel(_) => "cancel",
            Self::Destroy => "destroy",
            Self::Secrets(command) => command.path(),
            Self::Auth(command) => command.path(),
            Self::Login(_) => "login",
            Self::Logout => "logout",
            Self::Explain(_) => "explain",
            Self::Schema(_) => "schema",
            Self::Completions(_) => "completions",
            Self::Export(command) => command.path(),
            Self::Run(command) => command.path(),
            Self::Reconcile(_) => "reconcile",
            Self::SelfCommand(command) => command.path(),
        }
    }
}

const INIT_EXAMPLES: &str = "\
Examples:
  fact init
  fact init --template standard --agent claude --no-input
  fact init --template minimal --force";

const VALIDATE_EXAMPLES: &str = "\
Examples:
  fact validate
  fact validate --strict --format github
  fact validate --rule MW0402";

const PLAN_EXAMPLES: &str = "\
Examples:
  fact plan
  fact plan --out plan.json
  fact plan --exit-code --format markdown";

const APPLY_EXAMPLES: &str = "\
Examples:
  fact apply
  fact apply --plan plan.json --yes
  fact apply --yes --adopt github-issues.label.factory";

const STATUS_EXAMPLES: &str = "\
Examples:
  fact status
  fact status 38
  fact status --watch --stage coder";

const GRAPH_EXAMPLES: &str = "\
Examples:
  fact graph
  fact graph --format mermaid --out flow.mmd
  fact graph --intent --settings";

const DOCTOR_EXAMPLES: &str = "\
Examples:
  fact doctor
  fact doctor --json";

const RETRY_EXAMPLES: &str = "\
Examples:
  fact retry 30";

const CANCEL_EXAMPLES: &str = "\
Examples:
  fact cancel 30";

const DESTROY_EXAMPLES: &str = "\
Examples:
  fact destroy
  fact destroy --yes";

const EXPLAIN_EXAMPLES: &str = "\
Examples:
  fact explain MW0402
  fact explain MW-S009";

const SCHEMA_EXAMPLES: &str = "\
Examples:
  fact schema agent
  fact schema --out schema/v1";

const COMPLETIONS_EXAMPLES: &str = "\
Examples:
  fact completions zsh > ~/.zfunc/_fact
  fact completions bash";

const EXPORT_GROUP_EXAMPLES: &str = "\
Examples:
  fact export ofs --out ./ofs-factory
  fact export ofs --out ./ofs-factory --json";

const EXPORT_OFS_EXAMPLES: &str = "\
Examples:
  fact export ofs --out ./ofs-factory
  fact export ofs --out ./ofs-factory --force
  fact export ofs --out ./ofs-factory --json";

const RECONCILE_EXAMPLES: &str = "\
Examples:
  fact reconcile
  fact reconcile --dry-run
  fact reconcile --time-budget 2m --json";

const SECRETS_GROUP_EXAMPLES: &str = "\
Examples:
  fact secrets list
  fact secrets check";

const SECRETS_LIST_EXAMPLES: &str = "\
Examples:
  fact secrets list
  fact secrets list --json";

const SECRETS_SET_EXAMPLES: &str = "\
Examples:
  fact secrets set FACT_ANTHROPIC_API_KEY
  op read op://vault/anthropic/key | fact secrets set FACT_ANTHROPIC_API_KEY";

const SECRETS_CHECK_EXAMPLES: &str = "\
Examples:
  fact secrets check";

const AUTH_GROUP_EXAMPLES: &str = "\
Examples:
  fact auth login github
  fact auth login cursor
  fact auth status github
  fact auth status cursor";

const LOGIN_EXAMPLES: &str = "\
Examples:
  fact login
  fact login --no-browser";

const LOGOUT_EXAMPLES: &str = "\
Examples:
  fact logout";

const AUTH_LOGIN_EXAMPLES: &str = "\
Examples:
  fact auth login github";

const AUTH_STATUS_EXAMPLES: &str = "\
Examples:
  fact auth status github
  fact auth status github --json";

const AUTH_LOGOUT_EXAMPLES: &str = "\
Examples:
  fact auth logout github";

const RUN_GROUP_EXAMPLES: &str = "\
Examples:
  fact run stage coder --phase prepare
  fact run signal
  fact run forward --home acme/factory";

const RUN_STAGE_EXAMPLES: &str = "\
Examples:
  fact run stage coder --phase prepare
  fact run stage coder --item 38 --local --dry-run";

const RUN_SIGNAL_EXAMPLES: &str = "\
Examples:
  fact run signal
  fact run signal --local --dry-run";

const RUN_FORWARD_EXAMPLES: &str = "\
Examples:
  fact run forward --home acme/factory
  fact run forward --home acme/factory --dry-run";

const RUN_TOKEN_EXAMPLES: &str = "\
Examples:
  fact run token
  fact run token --read-only";

const SELF_GROUP_EXAMPLES: &str = "\
Examples:
  fact self update";

const SELF_UPDATE_EXAMPLES: &str = "\
Examples:
  fact self update";

/// Flags of `fact init`.
#[derive(Debug, Args)]
pub(crate) struct InitArgs {
    /// Starter pipeline to write.
    #[arg(long, value_enum, value_name = "NAME")]
    pub(crate) template: Option<Template>,

    /// Where tasks are tracked.
    #[arg(long, value_enum, value_name = "TOOL")]
    pub(crate) project_tool: Option<ProjectTool>,

    /// What runs the factory's jobs.
    #[arg(long, value_enum, value_name = "EVENTS")]
    pub(crate) events: Option<Events>,

    /// Agent provider to use. Repeatable.
    #[arg(long, value_enum, value_name = "AGENT")]
    pub(crate) agent: Vec<AgentProvider>,

    /// The label that starts the factory.
    #[arg(long, value_name = "NAME")]
    pub(crate) intake_label: Option<String>,

    /// How stages are tracked on a task.
    #[arg(long, value_enum, value_name = "KIND")]
    pub(crate) stage_marker: Option<StageMarker>,

    /// Overwrite existing files.
    #[arg(long)]
    pub(crate) force: bool,
}

/// Values of `fact init --template`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Template {
    /// Plan, code, review, human merge.
    Standard,
    /// Code, review, human merge.
    CodeReview,
    /// One agent, then human merge.
    Minimal,
}

/// Values of `fact init --project-tool`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum ProjectTool {
    /// GitHub Issues.
    GithubIssues,
}

/// Values of `fact init --events`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Events {
    /// GitHub Actions workflows.
    GithubActions,
    /// Direct Cursor / Grok Build Automations (zero workflows, zero broker).
    CursorAutomations,
}

/// Values of `fact init --agent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum AgentProvider {
    /// Claude Managed Agents, the default: sessions on Anthropic's platform, signed in with
    /// GitHub OIDC.
    ClaudeManaged,
    /// Claude through claude-code-action, on the Actions runner with an API key.
    Claude,
    /// Cursor cloud agents. Cursor only codes.
    Cursor,
}

/// Values of `fact init --stage-marker`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum StageMarker {
    /// Labels on the task.
    Label,
    /// A field on a project item.
    ProjectField,
}

/// Flags of `fact validate`.
#[derive(Debug, Args)]
pub(crate) struct ValidateArgs {
    /// Treat warnings as errors.
    #[arg(long)]
    pub(crate) strict: bool,

    /// Fail if fact.lock does not match the files.
    #[arg(long)]
    pub(crate) locked: bool,

    /// Use this org policy instead of the owner's default.
    #[arg(long, value_name = "REPO//PATH[@REF]|FILE")]
    pub(crate) policy: Option<String>,

    /// Skip the org policy layer. The required check still fails.
    #[arg(long)]
    pub(crate) ignore_policy: bool,

    /// Show only the findings of this rule, such as MW0402 or MW-S001. Repeatable.
    #[arg(long, value_name = "ID")]
    pub(crate) rule: Vec<String>,

    /// Output format.
    #[arg(long, value_enum, value_name = "FORMAT", default_value_t = ValidateFormat::Human)]
    pub(crate) format: ValidateFormat,

    /// Run again when a file in the directory changes.
    #[arg(long)]
    pub(crate) watch: bool,

    /// Who can see the repository, for the security lint. Unset is treated as private.
    #[arg(long, value_enum, value_name = "VISIBILITY")]
    pub(crate) visibility: Option<VisibilityArg>,
}

/// Values of `fact validate --visibility`.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum VisibilityArg {
    /// Anyone can read the repository.
    Public,
    /// Only people it is shared with can read it.
    Private,
    /// Only members of the organization can read it.
    Internal,
}

impl From<VisibilityArg> for fact_config::lint::Visibility {
    fn from(arg: VisibilityArg) -> Self {
        match arg {
            VisibilityArg::Public => Self::Public,
            VisibilityArg::Private => Self::Private,
            VisibilityArg::Internal => Self::Internal,
        }
    }
}

/// Values of `fact validate --format`.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum ValidateFormat {
    /// For people.
    Human,
    /// One JSON document.
    Json,
    /// SARIF, for code scanning.
    Sarif,
    /// GitHub workflow commands, for inline annotations.
    Github,
}

/// Flags of `fact graph`.
#[derive(Debug, Args)]
pub(crate) struct GraphArgs {
    /// Output format.
    #[arg(long, value_enum, value_name = "FORMAT", default_value_t = GraphFormat::Text)]
    pub(crate) format: GraphFormat,

    /// Add each agent's intent.
    #[arg(long)]
    pub(crate) intent: bool,

    /// Add each effective setting with the file and line it came from.
    #[arg(long)]
    pub(crate) settings: bool,

    /// Write the graph to a file instead of stdout.
    #[arg(long, value_name = "FILE")]
    pub(crate) out: Option<PathBuf>,
}

/// Values of `fact graph --format`.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum GraphFormat {
    /// Plain text.
    Text,
    /// A Mermaid diagram.
    Mermaid,
    /// Graphviz DOT.
    Dot,
    /// One JSON document.
    Json,
}

/// Flags of `fact plan`.
#[derive(Debug, Args)]
pub(crate) struct PlanArgs {
    /// Save the plan as JSON for `fact apply --plan`.
    #[arg(long, value_name = "FILE")]
    pub(crate) out: Option<PathBuf>,

    /// Show full unified diffs for changed files and long values.
    #[arg(long)]
    pub(crate) diff: bool,

    /// Limit the plan to one resource address or prefix. Repeatable.
    #[arg(long, value_name = "ADDRESS")]
    pub(crate) target: Vec<String>,

    /// Use this org policy instead of the owner's default.
    #[arg(long, value_name = "REPO//PATH[@REF]|FILE")]
    pub(crate) policy: Option<String>,

    /// Show policy status without failing the plan on policy errors.
    #[arg(long)]
    pub(crate) ignore_policy: bool,

    /// Report drift only; plan no changes.
    #[arg(long)]
    pub(crate) refresh_only: bool,

    /// Preview the writes each agent may make.
    #[arg(long)]
    pub(crate) staged: bool,

    /// With --staged, show the writes recorded for one task.
    #[arg(long, value_name = "ID", requires = "staged")]
    pub(crate) item: Option<String>,

    /// Show one agent's effective settings and where each came from.
    #[arg(long, value_name = "AGENT")]
    pub(crate) explain: Option<String>,

    /// Exit 8 when there are changes, 0 when there are none.
    #[arg(long)]
    pub(crate) exit_code: bool,

    /// Output format.
    #[arg(long, value_enum, value_name = "FORMAT", default_value_t = PlanFormat::Human)]
    pub(crate) format: PlanFormat,
}

/// Values of `fact plan --format`.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum PlanFormat {
    /// For people.
    Human,
    /// One JSON document.
    Json,
    /// Markdown, for a pull request comment.
    Markdown,
}

/// Flags of `fact apply`.
#[derive(Debug, Args)]
pub(crate) struct ApplyArgs {
    /// Apply a saved plan. Refused if the real state changed since.
    #[arg(long, value_name = "FILE")]
    pub(crate) plan: Option<PathBuf>,

    /// Limit the apply to one resource address or prefix. Repeatable.
    #[arg(long, value_name = "ADDRESS")]
    pub(crate) target: Vec<String>,

    /// Use this org policy instead of the owner's default.
    #[arg(long, value_name = "REPO//PATH[@REF]|FILE")]
    pub(crate) policy: Option<String>,

    /// Apply despite policy errors. Recorded in fact.lock; the required check still applies.
    #[arg(long)]
    pub(crate) ignore_policy: bool,

    /// Let fact manage an existing resource that it did not create. Repeatable. `--yes` never
    /// adopts.
    #[arg(long, value_name = "ADDRESS")]
    pub(crate) adopt: Vec<String>,

    /// Commit the generated workflow files to a new branch and open a pull request.
    #[arg(long)]
    pub(crate) pr: bool,

    /// Change remote systems only; write no local files.
    #[arg(long, conflicts_with = "skip_remote")]
    pub(crate) skip_local: bool,

    /// Write local files only; change no remote system.
    #[arg(long)]
    pub(crate) skip_remote: bool,
}

/// Flags of `fact status`.
#[derive(Debug, Args)]
pub(crate) struct StatusArgs {
    /// A task to show in detail.
    #[arg(value_name = "ITEM")]
    pub(crate) item: Option<String>,

    /// Refresh every 10 seconds.
    #[arg(long)]
    pub(crate) watch: bool,

    /// Include items finished in the last 7 days.
    #[arg(long)]
    pub(crate) all: bool,

    /// Show one stage only.
    #[arg(long, value_name = "ID")]
    pub(crate) stage: Option<String>,
}

/// Flags of `fact reconcile`.
#[derive(Debug, Args)]
pub(crate) struct ReconcileArgs {
    /// Say what would change; write nothing.
    #[arg(long)]
    pub(crate) dry_run: bool,

    /// Stop reading tasks after this long. The next run goes on with the rest.
    #[arg(
        long,
        value_name = "DURATION",
        value_parser = crate::reconcile::parse_budget
    )]
    pub(crate) time_budget: Option<std::time::Duration>,
}

/// A task id, for `fact retry` and `fact cancel`.
#[derive(Debug, Args)]
pub(crate) struct ItemArgs {
    /// The task, for example an issue number.
    #[arg(value_name = "ITEM")]
    pub(crate) item: String,
}

/// Subcommands of `fact secrets`.
#[derive(Debug, Subcommand)]
pub(crate) enum SecretsCommand {
    /// Show referenced secrets and whether each exists.
    #[command(after_help = SECRETS_LIST_EXAMPLES)]
    List,
    /// Set a secret. The value comes from a hidden prompt or stdin, never an argument.
    #[command(after_help = SECRETS_SET_EXAMPLES)]
    Set(SecretNameArgs),
    /// Exit non-zero if any referenced secret is missing.
    #[command(after_help = SECRETS_CHECK_EXAMPLES)]
    Check,
}

impl SecretsCommand {
    fn path(&self) -> &'static str {
        match self {
            Self::List => "secrets list",
            Self::Set(_) => "secrets set",
            Self::Check => "secrets check",
        }
    }
}

/// A secret name, for `fact secrets set`.
#[derive(Debug, Args)]
pub(crate) struct SecretNameArgs {
    /// The secret name, for example FACT_ANTHROPIC_API_KEY.
    #[arg(value_name = "NAME")]
    pub(crate) name: String,
}

/// Subcommands of `fact auth`.
#[derive(Debug, Subcommand)]
pub(crate) enum AuthCommand {
    /// Sign in with the device or PKCE browser flow.
    #[command(after_help = AUTH_LOGIN_EXAMPLES)]
    Login(AuthLoginArgs),
    /// Show who is signed in.
    #[command(after_help = AUTH_STATUS_EXAMPLES)]
    Status(AuthSystemArgs),
    /// Remove the stored credential.
    #[command(after_help = AUTH_LOGOUT_EXAMPLES)]
    Logout(AuthSystemArgs),
}

impl AuthCommand {
    fn path(&self) -> &'static str {
        match self {
            Self::Login(_) => "auth login",
            Self::Status(_) => "auth status",
            Self::Logout(_) => "auth logout",
        }
    }
}

/// Flags of `fact login`.
#[derive(Debug, Clone, Args)]
pub(crate) struct LoginArgs {
    /// Do not open the system browser; print the sign-in URL only.
    #[arg(long)]
    pub(crate) no_browser: bool,
}

/// Arguments of `fact auth login`.
#[derive(Debug, Args)]
pub(crate) struct AuthLoginArgs {
    /// The system.
    #[arg(value_enum, value_name = "SYSTEM")]
    pub(crate) system: AuthSystem,

    /// Do not open the system browser; print the sign-in URL only.
    #[arg(long)]
    pub(crate) no_browser: bool,
}

/// The system to authenticate with.
#[derive(Debug, Args)]
pub(crate) struct AuthSystemArgs {
    /// The system.
    #[arg(value_enum, value_name = "SYSTEM")]
    pub(crate) system: AuthSystem,
}

/// Systems that `fact auth` can sign in to.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum AuthSystem {
    /// GitHub.
    Github,
    /// Cursor / Grok Build.
    Cursor,
}

/// Flags of `fact explain`.
#[derive(Debug, Args)]
pub(crate) struct ExplainArgs {
    /// The code, for example MW0402 or MW-S009.
    #[arg(value_name = "CODE")]
    pub(crate) code: String,
}

/// Flags of `fact schema`.
#[derive(Debug, Args)]
pub(crate) struct SchemaArgs {
    /// Which schema to print.
    #[arg(value_enum, value_name = "KIND", required_unless_present = "out")]
    pub(crate) kind: Option<SchemaKind>,

    /// Write both schema files to this directory.
    #[arg(long, value_name = "DIR", conflicts_with = "kind")]
    pub(crate) out: Option<PathBuf>,
}

/// Values of `fact schema`.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum SchemaKind {
    /// Frontmatter of an agent file.
    Agent,
    /// Frontmatter of `_factory.md`.
    Factory,
}

/// Flags of `fact completions`.
#[derive(Debug, Args)]
pub(crate) struct CompletionsArgs {
    /// The shell.
    #[arg(value_enum, value_name = "SHELL")]
    pub(crate) shell: Shell,
}

/// Shells that `fact completions` supports.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum Shell {
    /// Bash.
    Bash,
    /// Zsh.
    Zsh,
    /// Fish.
    Fish,
    /// PowerShell.
    Powershell,
    /// Elvish.
    Elvish,
}

/// Subcommands of `fact run`.
#[derive(Debug, Subcommand)]
pub(crate) enum RunCommand {
    /// Run one phase of one stage for one task.
    #[command(after_help = RUN_STAGE_EXAMPLES)]
    Stage(RunStageArgs),
    /// Route an event from the project tool or code host.
    #[command(after_help = RUN_SIGNAL_EXAMPLES)]
    Signal(RunSignalArgs),
    /// Tell the factory repository about a pull request event in a target repository.
    #[command(after_help = RUN_FORWARD_EXAMPLES)]
    Forward(RunForwardArgs),
    /// Exchange a GitHub Actions OIDC token for a short-lived GitHub App token via the broker.
    #[command(after_help = RUN_TOKEN_EXAMPLES)]
    Token(RunTokenArgs),
}

impl RunCommand {
    fn path(&self) -> &'static str {
        match self {
            Self::Stage(_) => "run stage",
            Self::Signal(_) => "run signal",
            Self::Forward(_) => "run forward",
            Self::Token(_) => "run token",
        }
    }
}

/// Flags of `fact run token`.
#[derive(Debug, Args)]
pub(crate) struct RunTokenArgs {
    /// Request a read-only token (used by agent jobs that must not write to GitHub).
    #[arg(long)]
    pub(crate) read_only: bool,

    /// File to write the minted token to (mode 0600). Defaults to FACT_TOKEN_FILE.
    #[arg(long, value_name = "PATH")]
    pub(crate) out: Option<PathBuf>,

    /// Broker base URL. Defaults to FACT_BROKER_URL or https://broker.fact.liatr.io.
    #[arg(long, value_name = "URL")]
    pub(crate) broker_url: Option<String>,

    /// OIDC audience to request. Defaults to FACT_BROKER_AUDIENCE or --broker-url.
    #[arg(long, value_name = "AUDIENCE")]
    pub(crate) audience: Option<String>,
}

/// Flags of `fact run stage`.
#[derive(Debug, Args)]
pub(crate) struct RunStageArgs {
    /// The stage, which is the agent file name without `.md`.
    #[arg(value_name = "ID")]
    pub(crate) id: String,

    /// The task. Required outside a job.
    #[arg(long, value_name = "ID")]
    pub(crate) item: Option<String>,

    /// Which job of the stage this is.
    #[arg(long, value_enum, value_name = "PHASE")]
    pub(crate) phase: Option<Phase>,

    #[command(flatten)]
    pub(crate) run: RunModeArgs,
}

/// Flags of `fact run signal`.
#[derive(Debug, Args)]
pub(crate) struct RunSignalArgs {
    /// The task, by issue number. Taken from the event when not given.
    #[arg(long, value_name = "NUMBER")]
    pub(crate) item: Option<u64>,

    /// Print the number of the task that the event is about, and stop.
    #[arg(long)]
    pub(crate) resolve: bool,

    #[command(flatten)]
    pub(crate) run: RunModeArgs,
}

/// Flags of `fact run forward`.
#[derive(Debug, Args)]
pub(crate) struct RunForwardArgs {
    /// The factory repository, as owner/name, that receives the event.
    #[arg(long, value_name = "OWNER/NAME")]
    pub(crate) home: String,

    #[command(flatten)]
    pub(crate) run: RunModeArgs,
}

/// Flags shared by the `fact run` commands.
#[derive(Debug, Args)]
pub(crate) struct RunModeArgs {
    /// Run from a laptop with your credentials, for debugging.
    #[arg(long)]
    pub(crate) local: bool,

    /// Compute and print what would happen; write nothing.
    #[arg(long)]
    pub(crate) dry_run: bool,
}

/// Phases of a stage.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum Phase {
    /// Read the task and decide whether to run.
    Prepare,
    /// Run the agent with read-only credentials.
    Agent,
    /// Gather the agent's result.
    Collect,
    /// Apply the writes the agent file allows.
    Finish,
}

/// Subcommands of `fact export`.
#[derive(Debug, Subcommand)]
pub(crate) enum ExportCommand {
    /// Translate the factory into an Open Factory Spec (OFS) v0.1 directory.
    #[command(after_help = EXPORT_OFS_EXAMPLES)]
    Ofs(ExportOfsArgs),
}

impl ExportCommand {
    fn path(&self) -> &'static str {
        match self {
            Self::Ofs(_) => "export ofs",
        }
    }
}

/// Flags of `fact export ofs`.
#[derive(Debug, Args)]
pub(crate) struct ExportOfsArgs {
    /// Directory to write the OFS tree into.
    #[arg(long, value_name = "DIR", default_value = "ofs-export")]
    pub(crate) out: PathBuf,

    /// Overwrite existing files in `--out` when the directory is not empty.
    #[arg(long)]
    pub(crate) force: bool,
}

/// Subcommands of `fact self`.
#[derive(Debug, Subcommand)]
pub(crate) enum SelfCommand {
    /// Update fact when it was installed by the standalone installer.
    #[command(after_help = SELF_UPDATE_EXAMPLES)]
    Update,
}

impl SelfCommand {
    fn path(&self) -> &'static str {
        match self {
            Self::Update => "self update",
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    fn globals(flags: &[&str]) -> GlobalArgs {
        let mut command_line = vec!["fact", "doctor"];
        command_line.extend_from_slice(flags);
        Cli::try_parse_from(command_line)
            .map(|cli| cli.global)
            .unwrap()
    }

    #[test]
    fn the_command_tree_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn prompts_are_disabled_by_flags_and_ci() {
        assert!(!globals(&[]).prompts_disabled(None));
        assert!(globals(&[]).prompts_disabled(Some("")));
        assert!(globals(&["--no-input"]).prompts_disabled(None));
        assert!(globals(&["--json"]).prompts_disabled(None));
        assert!(globals(&[]).prompts_disabled(Some("true")));
    }

    #[test]
    fn verbose_counts_and_conflicts_with_quiet() {
        assert_eq!(globals(&["-vv"]).verbose, 2);
        assert!(Cli::try_parse_from(["fact", "doctor", "-q", "-v"]).is_err());
    }

    #[test]
    fn staged_item_needs_staged() {
        assert!(Cli::try_parse_from(["fact", "plan", "--item", "3"]).is_err());
        assert!(Cli::try_parse_from(["fact", "plan", "--staged", "--item", "3"]).is_ok());
    }
}

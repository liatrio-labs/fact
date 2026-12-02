# millwright PR/FAQ

Draft for Liatrio leadership review. Internal only. millwright is pre-alpha and its specs are in progress. The launch date below is hypothetical. The customer and the customer quote are fictional.

## Press release

### Liatrio releases millwright, a command-line tool that defines your software factory as code

#### App developers on small teams can keep their AI agent pipeline in the repository and change it through pull requests.

DENVER, Colorado (Liatrio blog), April 13, 2027. Liatrio today released millwright, an open-source command-line tool for teams that use AI coding agents. A software factory is the pipeline of AI agents, events, and human approvals that turns an issue into merged code. With millwright, a team defines its factory in a YAML file and Markdown prompt files in its own repository. The `mw` command shows each change before it happens, then deploys the wiring to GitHub and to the agent vendors. millwright has no server and no daemon. All factory state lives in GitHub.

Today, each team builds its software factory by hand. A developer connects the issue tracker, GitHub Actions workflows, an agent vendor, a bot account, secrets, and prompts. That wiring lives in vendor dashboards, workflow files, and the memory of the person who set it up. The dashboard parts never go through code review. Over time, the setup drifts away from what the team thinks it runs. A platform team that wants guardrails has no single file to read or check. Vendor tools do not fix this. Cursor Automations has no public API to create an automation, so teams click through a web page. GitHub Agentic Workflows stays inside GitHub and does not wire up other vendors' cloud agents.

millwright treats the factory as infrastructure code. The file `millwright.yaml` declares where work is tracked, which events start work, which agents do the work, and the stages in order. Version 1 tracks work in GitHub Issues and Projects. It uses GitHub Actions for events. It runs Cursor cloud agents. It also runs Claude cloud agents through claude-code-action. Each stage is a deterministic step, an agent, or a human. Each agent stage has its own prompt file. For example, a developer adds the `ready` label to an issue. A plan agent writes a spec. A code agent opens a pull request. A review agent comments on the pull request. A human merges it.

The command `mw apply` creates a GitHub App to act as the factory's bot identity. It stores the App keys as repository or organization secrets. The YAML file holds secret names, never secret values. `mw apply` writes GitHub Actions workflow files that do one thing: call `mw`. The team commits these files. millwright marks each resource that it creates, and it never deletes a resource that it did not create. A security lint checks each stage. It flags a stage that combines access to private data, untrusted input, and a path to send data out.

Today, teams use hand-written Actions workflows, a single vendor's automation settings, GitHub Agentic Workflows, or OpenAI Symphony. Each covers one vendor or one platform. Symphony is a service that you host, and it runs only Codex agents. millwright puts the whole factory in one vendor-neutral file. It deploys the wiring onto GitHub and the vendor clouds and runs nothing of its own.

"A team's agent pipeline is code, but today it is spread across dashboards that nobody reviews," said Casey Lee, CTO of Liatrio. "We built millwright so the pipeline sits in the repository next to the app. A change to a prompt or a stage goes through a pull request like any other change. There is no new server for anyone to run."

To get started, a developer follows six steps:

1. Install the CLI with `cargo install millwright-cli`.
2. In your repository, run `mw init`. Answer the wizard questions.
3. Run `mw plan`. Read the list of changes.
4. Run `mw apply` to make the changes.
5. Add the `ready` label to an issue.
6. Run `mw status` to see the stage of each issue.

If `mw apply` stops before it finishes, run it again. It continues from where it stopped. A JSON Schema for `millwright.yaml` gives autocomplete in your editor.

"Our review agent used to run from a workflow file that only I understood," said Dana Okafor, lead developer at Juniper Ledger. "Now the whole factory is in `millwright.yaml`. Last week a teammate changed the review prompt in a pull request. I read the diff and approved it the same morning." Juniper Ledger is a fictional four-person team, and Dana Okafor is a hypothetical customer.

To start, go to github.com/liatrio-labs/millwright and run `cargo install millwright-cli`.

## External FAQ

**What do I need before I start?**

You need a GitHub repository and the permission to create a GitHub App for the account that owns it. You also need an account with at least one supported agent vendor, Cursor or Anthropic. Run `mw doctor` to check these prerequisites. It tells you what is missing.

**Which tools does version 1 support?**

Version 1 supports GitHub Issues and GitHub Projects to track work. It supports GitHub Actions for events. It supports Cursor cloud agents. It also supports Claude cloud agents through claude-code-action. Linear, Vercel boards, Devin, Copilot, and other agent vendors are planned for a later version. Version 1 does not support them.

**Do I have to host anything?**

No. millwright has no server and no daemon. The `mw` binary runs on your laptop or inside a GitHub Actions job. Liatrio does not receive your code or your pipeline state.

**Where does millwright keep the state of my pipeline?**

millwright keeps all state in GitHub. A label or a Project field marks the stage of each issue. Comments and pull requests carry the handoff from one stage to the next. `mw status` reads this state from GitHub and prints it.

**What happens if a teammate changes a label or a workflow by hand?**

`mw plan` compares GitHub with `millwright.yaml` and shows each difference. You then choose one of two actions. You can run `mw apply` to make GitHub match the file. Or you can change the file to match GitHub.

**What happens if `mw apply` fails partway?**

Run `mw apply` again. The command is idempotent, so a second run does not make a change twice. It continues from the last step that finished.

**Will millwright delete my existing labels, workflows, or secrets?**

No. millwright adds an ownership marker to each resource that it creates. It never deletes a resource without its marker. Your existing labels, workflows, and secrets stay as they are.

**How does millwright handle secrets?**

`millwright.yaml` contains only references to secrets. It never contains a secret value. `mw apply` stores the GitHub App keys as repository or organization secrets.

**Does millwright stop prompt injection?**

No. millwright does not solve prompt injection. It does two things to reduce the risk. The security lint flags each stage that combines private data, untrusted input, and a path to send data out. You can also put a human stage before any step that merges or publishes.

**Can my CI system or another agent use `mw`?**

Yes. Each command accepts `--json` and prints machine-readable output. `mw validate` checks the YAML file and the prompt files without a change to GitHub.

**What does millwright cost?**

millwright is free and open source. You pay your agent vendors and GitHub for their services, for example GitHub Actions minutes. millwright adds no fee.

**Why is the package called `millwright-cli` and the command `mw`?**

Another project already uses the crate name `millwright` on crates.io, so the package is `millwright-cli`. The command is `mw` because it is short to type. A millwright is the tradesperson who installs and aligns the machines in a factory.

## Internal FAQ

**Why build this now?**

Agent vendors shipped event-driven automation in 2026, and each vendor uses its own configuration. GitHub released GitHub Agentic Workflows as a technical preview on February 13, 2026. Cursor released Automations on March 5, 2026. OpenAI published Symphony on April 27, 2026. Cursor users asked for configuration as code on the Cursor forum on March 15, 2026. Through August 2026, Cursor staff gave no timeline for it. Claude scheduled tasks are set up in a web page or with the `/schedule` command, and the API can only start them. No tool that we found declares tracker, events, and agents together across vendors and then deploys them.

**Who is the customer?**

The primary customer is an app developer on a small team. This developer sets up the factory, and teammates read and change it in pull requests. The secondary customer is a platform team that must put guardrails on the factories that app teams build. Version 1 serves the primary customer. The guardrail design for platform teams is an open question, listed below.

**Who are the competitors, and how is millwright different?**

These tools overlap with millwright. Each statement comes from the research file `research.md` or from the vendor documentation.

- GitHub Agentic Workflows (gh-aw) compiles Markdown files to GitHub Actions workflows. Tracking, events, and the agent runtime are all GitHub. It does not wire Cursor or Devin cloud agents.
- OpenAI Symphony is a service that you host. It polls a tracker and runs Codex agents. OpenAI says it will not maintain Symphony as a product.
- OpenAgentPack uses an `agents.yaml` file with validate, plan, and apply. It manages agent definitions on managed-agent clouds. It does not connect trackers or events.
- Cursor Automations, Claude Code Action, Devin Automations, and the GitHub Copilot coding agent each start agents from events. Each one covers one vendor.
- Vercel's eve software factory template runs Foreman, an orchestrator agent that you deploy and host on Vercel.

millwright is different in one way. It is one vendor-neutral file that deploys wiring onto GitHub and the vendor clouds. It has no runtime of its own.

**What are the biggest risks?**

The first risk is that vendors ship native formats and absorb this layer. If GitHub, Cursor, or Anthropic ships a cross-vendor factory format, millwright loses its reason to exist. Our answer is to stay vendor-neutral and to own no runtime, so millwright can target a native format when one appears.

The second risk is vendor features that only exist in a web UI. Cursor Automations has no public create API. Cursor's Terraform provider is version 0.9.1, and Cursor staff said it can still change in major ways. The version 1 plan avoids Cursor Automations. A GitHub Actions workflow calls `mw`, and `mw` starts a Cursor cloud agent through the Cursor Cloud Agents API.

The third risk is GitHub App setup. A developer who cannot create a GitHub App for the organization cannot finish `mw apply`. The factory needs its own App identity because events from the default `GITHUB_TOKEN` do not start other workflows. `mw doctor` will report this problem before `mw apply` starts.

The fourth risk is prompt injection. An issue body is untrusted input, and a code agent acts on it. The security lint reduces this risk but does not remove it.

**What will we not build?**

We will not build a server or a daemon, and there is no control plane to host. We will not build an agent runtime. millwright will not store secret values, and it will not delete resources that it did not create. Version 1 will not include Linear, Vercel boards, Devin, Copilot, or other agent vendors. It will not include `mw import` or versioned blueprints. Those items stay on the later list until version 1 has users.

**What does this cost Liatrio?**

I do not know yet. No engineering estimate exists, because the specs are not finished. The team will publish an estimate when the specs are complete. One cost continues after launch. Each vendor adapter needs maintenance when that vendor changes its API. Customers pay nothing to Liatrio.

**How will we measure success?**

All numbers in this section are targets, not results. Leadership must approve them before launch.

- Target: a new user goes from `mw init` to a first agent-opened pull request in 30 minutes or less.
- Target: a second `mw apply` with no change to the YAML file makes zero changes in 100% of test runs.
- Target: `mw apply` never deletes a resource without a millwright ownership marker, in 100% of test runs.
- Target: 25 repositories outside Liatrio run a millwright factory 90 days after launch.

**What decisions are still open?**

1. How do platform teams put guardrails on factories? The options are a policy layer, base "blueprint" factories that teams extend, or both. We have not decided.
2. Does `mw` call existing Terraform providers or use its own Rust adapters? The research file flags this as a design decision to settle early.
3. How does millwright connect to Liatrio's business? This document proposes no revenue model.
4. What is the real launch date? April 13, 2027 is a placeholder until an estimate exists.
5. How does millwright support a vendor feature that has no API, for example Cursor Automations? The current answer is to avoid that feature.

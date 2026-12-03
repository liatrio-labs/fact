# Liatrio releases millwright, a command-line tool that defines your software factory as code

#### App developers on small teams can connect the project tool and coding agents they already use, and review the factory as code.

DENVER, Colorado (Liatrio blog), April 13, 2027. Liatrio today released millwright, an open-source command-line tool for teams that use AI coding agents. A software factory is the pipeline of AI agents, events, and human approvals that turns a task into merged code. With millwright, a team defines its factory as code: one Markdown file for each agent. The team keeps the tools it has. Tasks stay in its project tool, for example Linear, Jira, or GitHub Issues. Events come from its existing CI or webhooks. The agents are the ones the team already pays for, for example Cursor or Claude. The `mw` command shows each change to the factory before it happens, then wires those systems together. millwright adds no new control plane. It has no server and no daemon, and it keeps factory state in the systems the team already uses.

Today, each team builds its software factory by hand. A developer connects a project tool, CI jobs, an agent vendor, a bot account, secrets, and prompts. That wiring lives in vendor dashboards, scripts, and the memory of the person who set it up. The dashboard parts never go through code review. Over time, the setup drifts away from what the team thinks it runs. A platform team that wants guardrails has no single definition to read or check. Vendor tools do not fix this. Each vendor configures its own agents in its own way. Cursor Automations has no public API to create an automation, so teams click through a web page.

millwright treats the factory as infrastructure code. A directory of Markdown files defines the factory, with one file for each agent. The frontmatter of each file names the agent's provider and model, the event that starts it, the writes it can make, its limits, and the human approvals around it. The body of the file is the prompt. An optional `_factory.md` file declares where tasks are tracked and holds shared defaults. millwright reads the triggers in the files and shows the flow as a graph. For example, a developer moves a task to "Ready" in the project tool. A plan agent writes a spec. A code agent opens a pull request. A review agent comments on the pull request. A human merges it.

The command `mw apply` sets up the wiring in the team's existing systems. It creates a bot identity for the factory and stores its keys as secrets in those systems. The agent files hold secret names, never secret values. Where the event source needs job files, `mw apply` writes small jobs that only call `mw`. millwright marks each resource that it creates, and it never deletes a resource that it did not create. An agent cannot write to your systems directly. It proposes writes, and millwright applies only the writes that the agent's file allows. A security lint checks each agent file. It flags an agent that combines access to private data, untrusted input, and a path to send data out.

Today, teams use hand-written scripts, a single vendor's automation settings, or tools tied to one platform. GitHub Agentic Workflows works only inside GitHub. OpenAI Symphony is a service that you host, and it runs only Codex agents. millwright puts the whole factory in one vendor-neutral definition. It connects the project tool, the event source, and the agents that the team picked, and it runs nothing of its own.

"A team's agent pipeline is code, but today it is spread across dashboards that nobody reviews," said Casey Lee, CTO of Liatrio. "We built millwright so the factory is defined as code that the team can read. A change to a prompt or an agent gets the same review as any other change. It uses the systems you already have, and there is no new server to run."

To get started, a developer follows six steps:

1. Install the CLI with `cargo install millwright-cli`.
2. Run `mw init`. Answer the wizard questions about your project tool and agents.
3. Run `mw plan`. Read the list of changes to the factory.
4. Run `mw apply` to make the changes.
5. Move a task to the ready state in your project tool.
6. Run `mw status` to see the stage of each task.

If `mw apply` stops before it finishes, run it again. It continues from where it stopped. JSON Schemas for the agent file frontmatter let editors and CI check the files.

"We plan in Linear and our agents run in Cursor. The glue between them used to be a script that only I understood," said Dana Okafor, lead developer at Juniper Ledger. "Now the whole factory is a folder of agent files in our repository. Last week a teammate changed the review prompt, and I approved the diff the same morning." Juniper Ledger is a fictional four-person team, and Dana Okafor is a hypothetical customer.

To start, go to github.com/liatrio-labs/millwright and run `cargo install millwright-cli`.

## External FAQ

**Do I have to change my project tool or my agents?**

No. You pick the project tool, the event source, and the agents. millwright connects to each one through an adapter. The project README lists the adapters that exist today.

**What do I need before I start?**

You need an account in your project tool, your code host, and at least one agent vendor. You also need the permission to create a bot identity in those systems. Run `mw doctor` to check these prerequisites. It tells you what is missing.

**Do I have to host anything?**

No. millwright has no server and no daemon. The `mw` binary runs on your laptop or inside a CI job. Liatrio does not receive your code or your pipeline state.

**Where does millwright keep the state of my pipeline?**

millwright keeps state in the systems you already use. A status, label, or field on the task in your project tool marks its stage. Comments and pull requests carry the handoff from one stage to the next. `mw status` reads this state and prints it.

**Where does the factory definition live?**

The definition is a directory of Markdown files, one for each agent, plus an optional `_factory.md` file for shared settings. You keep them under version control, in the place that suits your team. A change to the factory goes through your normal code review.

**What happens if a teammate changes a setting by hand?**

`mw plan` compares the live systems with the agent files and shows each difference. You then choose one of two actions. You can run `mw apply` to make the systems match the file. Or you can change the files to match the systems.

**What happens if `mw apply` fails partway?**

Run `mw apply` again. The command is idempotent, so a second run does not make a change twice. It continues from the last step that finished.

**Will millwright delete my existing labels, jobs, or secrets?**

No. millwright adds an ownership marker to each resource that it creates. It never deletes a resource without its marker.

**How does millwright handle secrets?**

The agent files contain only references to secrets. It never contains a secret value. `mw apply` stores the bot identity keys in the secret store of the system that needs them.

**Does millwright stop prompt injection?**

No. millwright does not solve prompt injection. It does two things to reduce the risk. The security lint flags each agent that combines private data, untrusted input, and a path to send data out. Agents can only propose writes, and each agent file limits the kind and number of writes. You can also add a human approval before or after any agent.

**Can my CI system or another agent use `mw`?**

Yes. Each command accepts `--json` and prints machine-readable output. `mw validate` checks the agent files and the flow graph without a change to any system.

**What does millwright cost?**

millwright is free and open source. You pay your project tool, CI, and agent vendors for their services. millwright adds no fee.

**Why is the package called `millwright-cli` and the command `mw`?**

Another project already uses the crate name `millwright` on crates.io, so the package is `millwright-cli`. A millwright is the tradesperson who installs and aligns the machines in a factory.

## Internal FAQ

**Why build this now?**

Agent vendors shipped event-driven automation in 2026, and each vendor uses its own configuration. GitHub released GitHub Agentic Workflows as a technical preview on February 13, 2026 ([changelog](https://github.blog/changelog/2026-02-13-github-agentic-workflows-are-now-in-technical-preview/)). OpenAI published Symphony on April 27, 2026 ([announcement](https://openai.com/index/open-source-codex-orchestration-symphony/)). Cursor users asked for automations as code on March 15, 2026, and Cursor staff gave no timeline ([forum thread](https://forum.cursor.com/t/config-as-code-for-automations/154831)). Each of these tools covers one vendor or one platform. We found no tool that declares project tool, events, and agents together across vendors and then deploys them.

**Who is the customer?**

The primary customer is an app developer on a small team. This developer sets up the factory, and teammates read and change it through code review. The secondary customer is a platform team that must put guardrails on the factories that app teams build. The first release serves the primary customer. Platform teams get an org policy file that a required check enforces ([0008](specs/0008-guardrails.md)) in the first release. Only the read-only `mw audit` across an organization comes later.

**Which adapters ship in the first release?**

The current spec draft lists GitHub Issues and Projects for tasks, and GitHub Actions for events. For agents, it lists Cursor cloud agents and Claude through [claude-code-action](https://github.com/anthropics/claude-code-action). Linear, Jira, Vercel boards, Devin, and Copilot are on the later list, as is the experimental Claude cloud scheduled task adapter.

**Who are the competitors, and how is millwright different?**

These tools overlap with millwright:

- [GitHub Agentic Workflows](https://github.com/github/gh-aw) compiles Markdown files to GitHub Actions workflows. Tracking, events, and the agent runtime are all GitHub.
- [OpenAI Symphony](https://github.com/openai/symphony) is a service that you host. It polls a project tool and runs Codex agents. OpenAI says it will not maintain Symphony as a product.
- [OpenAgentPack](https://github.com/modelstudioai/OpenAgentPack) uses an `agents.yaml` file with validate, plan, and apply. It manages agent definitions on managed-agent clouds. It does not connect project tools or events.
- [Cursor Automations](https://cursor.com/docs/cloud-agent/automations), [Claude Code Action](https://github.com/anthropics/claude-code-action), [Devin Automations](https://docs.devin.ai/api-reference/v3/automations/post-organizations-automations), and the [Copilot coding agent](https://docs.github.com/en/copilot/concepts/about-copilot-coding-agent) each start agents from events. Each one covers one vendor.
- Vercel's [eve software factory](https://vercel.com/kb/guide/eve-software-factory) runs Foreman, an orchestrator agent that you deploy on Vercel.

millwright is different in one way. It is one vendor-neutral definition that wires the customer's existing systems together. It has no runtime of its own.

**What are the biggest risks?**

The first risk is that vendors ship native formats and absorb this layer. If one vendor ships a cross-vendor factory format, millwright loses its reason to exist. Our answer is to stay vendor-neutral and to own no runtime, so millwright can target a native format when one appears.

The second risk is vendor features that only exist in a web UI. Cursor Automations has no public create API. Cursor's [Terraform provider](https://registry.terraform.io/providers/cursor/cursor/latest) is version 0.9.1 and can still change. The current plan avoids Cursor Automations. A CI job calls `mw`, and `mw` starts a Cursor cloud agent through the Cursor API.

The third risk is bot identity setup. Each project tool and code host has its own app model and permissions. On GitHub, the factory needs its own App, because events from the default `GITHUB_TOKEN` do not start other workflows ([claude-code-action FAQ](https://github.com/anthropics/claude-code-action/blob/main/docs/faq.md)). A developer without admin rights cannot finish `mw apply`. `mw doctor` will report this before `mw apply` starts.

The fourth risk is prompt injection. A task description is untrusted input, and a code agent acts on it. The security lint follows the ["lethal trifecta"](https://simonwillison.net/2025/jun/16/the-lethal-trifecta/) test. It reduces this risk but does not remove it.

**What will we not build?**

We will not build a server, a daemon, or a control plane. We will not build an agent runtime or a project tool. millwright will not store secret values, and it will not delete resources that it did not create. The first release will not include `mw import`. We will not build versioned blueprint factories; platform guardrails use an org policy instead.

**What does this cost Liatrio?**

I do not know yet. No engineering estimate exists, because the specs are not finished. The team will publish an estimate when the specs are complete. One cost continues after launch. Each adapter needs maintenance when its vendor changes an API. Customers pay nothing to Liatrio.

**How will we measure success?**

All numbers in this section are targets, not results. Leadership must approve them before launch.

- Target: a new user goes from `mw init` to a first agent-opened pull request in 30 minutes or less.
- Target: a second `mw apply` with no change to the agent files makes zero changes in 100% of test runs.
- Target: `mw apply` never deletes a resource without a millwright ownership marker, in 100% of test runs.
- Target: 25 teams outside Liatrio run a millwright factory 90 days after launch.

**What decisions are still open?**

1. How does millwright connect to Liatrio's business? This document proposes no revenue model.
2. What is the real launch date? April 13, 2027 is a placeholder until an estimate exists.

Decided since the first draft: the first release ships GitHub Issues and Projects, GitHub Actions, Cursor cloud agents, and Claude through claude-code-action (see the adapter list above); Linear, Jira, and the rest are later. Platform teams put guardrails on factories with an org policy file that a required check enforces ([0008](specs/0008-guardrails.md)), not with blueprint factories. `mw` uses its own Rust adapters, not Terraform providers. The full list of decisions is in the [roadmap](roadmap.md#decided).

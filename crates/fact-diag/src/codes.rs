//! The registry. Each code, its title, and its explanation come from `docs/specs`.
//!
//! Add a code here before any code emits it. The unit tests check that every code has a
//! title and an explanation, and that each id is unique.

use crate::code::{CodeInfo, Severity};

macro_rules! registry {
    ($( $name:ident = $id:literal, $severity:ident, $title:literal, $explain:literal; )*) => {
        $(
            pub static $name: CodeInfo = CodeInfo {
                id: $id,
                default_severity: Severity::$severity,
                title: $title,
                explain: $explain,
            };
        )*

        pub(crate) static ALL: &[&CodeInfo] = &[ $( &$name ),* ];
    };
}

registry! {
    MW0001 = "MW0001", Error, "unknown code",
        "`fact explain` was given an id that is not registered. Codes look like `MW0402`, for agent files, graph rules, and policy, or `MW-S001`, for security lint. The match ignores case. fact suggests the closest registered code when one is near.";

    MW0002 = "MW0002", Error, "command not yet implemented",
        "The command exists in the command tree, but fact v0.1 is built one slice at a time and this command has no implementation yet. The roadmap in `docs/roadmap.md` says which slice adds it.";

    MW0003 = "MW0003", Error, "internal error",
        "fact hit a problem that is a bug in fact, not a mistake in your files. Report it with the command that you ran and its output with `-vv`. The output never contains a secret.";

    MW0201 = "MW0201", Error, "plain string where a secret reference is expected",
        "A secret must be a reference, such as `{ secret: FACT_ANTHROPIC_API_KEY }`, not a plain string. A plain string looks like a secret name, but fact cannot tell a name from a value, so it refuses the file. Write the reference form, and store the value with `fact secrets set NAME`.";

    MW0202 = "MW0202", Error, "token-shaped value found in the factory directory",
        "A file in the factory directory contains text that has the shape of a known credential, such as a GitHub token that starts with `ghp_`. Agent files are committed to the repository, so the value would leak. Remove the value, rotate it if it was real, and use a secret reference instead.";

    MW0203 = "MW0203", Error, "secret reference is malformed",
        "A secret reference is a map with exactly one of `secret`, `variable`, or `env`, which names where the value lives, and an optional `scope`, which goes only with `secret` and is `repo`, `org`, or `org-all`. A name has upper-case letters, digits, and `_`, and does not start with a digit. GitHub Actions also rejects names that start with `GITHUB_`. Fix the reference. A plain string is reported as `MW0201`.";

    MW0204 = "MW0204", Error, "reference does not resolve",
        "A setting names something that is not defined. Today that is a `profile` that `_factory.md` does not define under `profiles`, or an `agent` in a `security.accept` entry that names no agent file. The message names where fact looked and suggests the closest name. Define the profile, or fix the spelling.";

    MW0205 = "MW0205", Error, "prompt or hook template does not compile",
        "The prompt body and each hook `comment` are MiniJinja templates that fact renders in strict mode. fact compiles them when you validate, against the variables that the stage can use, so a mistake fails here and not at run time: a syntax error, a variable that the stage does not define (a typo, or `handoffs.<id>` for an agent that is not upstream of this one), or a filter that does not exist. The variables are listed under \"The prompt body\" in `docs/specs/0002-agent-files.md`.";

    MW0401 = "MW0401", Error, "no intake agent",
        "Exactly one agent file must have `trigger: intake`. The intake agent is where a task enters the factory. Set `trigger: intake` on the first stage, and remove it from the others.";

    MW0402 = "MW0402", Error, "unknown agent in trigger",
        "Every trigger names an agent file that exists, in the form `<id>.<outcome>`. A misspelled id leaves a stage that never starts. fact suggests the closest id. Fix the spelling, or add the missing agent file.";

    MW0403 = "MW0403", Error, "trigger names an outcome the stage cannot produce",
        "A stage can finish only with the outcomes that its outputs and gates allow. A trigger on any other outcome would never fire. Use an outcome that the source stage can produce, or add the output that produces it.";

    MW0404 = "MW0404", Error, "two agents triggered by the same outcome",
        "Two agent files are triggered by the same `<id>.<outcome>`. Version 1 has no parallel stages, so both would start on one task and race. Give one of them a different trigger. Two files with `trigger: intake` are reported as `MW0401`.";

    MW0405 = "MW0405", Error, "orphan agent file",
        "An agent file is not reached by any path of triggers from a stage that starts on its own (`intake`, or a `command`, `event`, or `schedule` trigger), and it does not start on its own, so nothing starts it. Connect it to the flow, give it a trigger that starts it, or remove the file. A trigger that was already reported as `MW0402` or `MW0403` is not reported again as an orphan.";

    MW0406 = "MW0406", Error, "trigger cycle without max-loops",
        "A cycle of triggers can run forever. Each cycle needs at least one edge with `max-loops`, which bounds how many times the cycle runs. Add `max-loops` to one edge of the cycle.";

    MW0407 = "MW0407", Error, "required agent setting missing after inheritance",
        "After inheritance from `_factory.md` and the profile, the agent is missing `description`, `provider`, `trigger`, or a non-empty body. The message names the inheritance chain that fact checked. Set the key in the agent file, or in the defaults that the file inherits from.";

    MW0408 = "MW0408", Warning, "outcome leads to an unhelpful ending",
        "An outcome leads to a dead end that leaves the task in an unhelpful state. Examples are an unhandled `changes-requested`, and a `pr-merged` approval with no `open-pr` output upstream. Route the outcome to a stage, or add the output that makes the approval meaningful.";

    MW0409 = "MW0409", Error, "invalid agent file name",
        "File names must be valid ids. Names that start with `_` are reserved, and `_factory.md` is the only one in use. Two names must not differ only by case. If `name` is set, it must equal the file name without `.md`.";

    MW0410 = "MW0410", Error, "unknown key or key in the wrong file",
        "fact rejects every key that it does not know, so a typo cannot silently do nothing. The message suggests the closest key. The same holds inside an entry of `security.accept`, which has `rule`, `agent`, `reason`, and `expires`. A factory key in an agent file belongs in `_factory.md`, and an agent key at the top level of `_factory.md` belongs in an agent file. Keys that start with `x-` are ignored, so teams can attach their own metadata.";

    MW0411 = "MW0411", Error, "capability not supported by the adapter",
        "The agent needs something that its provider cannot do. Examples are a Cursor agent without an `open-pr` output, because Cursor can always push its branch, and a `tools` list on Cursor, which cannot restrict tools. Later slices add hook actions, approval `wait-for` values, and completion modes. Change the provider, or remove the feature.";

    MW0412 = "MW0412", Warning, "trigger cycle without team-set limits",
        "A trigger cycle runs agents again and again. The team did not set limits for an agent in the cycle, either in its file or in `_factory.md` `defaults.limits`, or a limit is set to `none`. Built-in defaults then apply. Set explicit `limits` in the agent file or in `defaults.limits`.";

    MW0413 = "MW0413", Error, "description or intent is missing or too long",
        "`description` is required. It is one line of at most 120 characters. `intent` is at most 500 characters. The description is shown in `fact graph`, `fact status`, `fact plan`, and status comments.";

    MW0414 = "MW0414", Error, "invalid outputs",
        "The `outputs` key is invalid. Examples are an unknown kind (fact suggests the closest one), `max` outside 1 to 10 or above 1 on `open-pr`, an option that the kind does not take, such as `labels` on `comment`, `add-labels` without a `labels` allowlist, a `branch` that does not start with `fact/`, or `outputs` in `defaults` or in a profile. When `outputs` is missing, the agent can write nothing. `outputs` is never inherited.";

    MW0415 = "MW0415", Warning, "limit the adapter cannot enforce",
        "The adapter of the agent cannot enforce a limit that the file sets. An example is `max-turns` on Cursor. The run still starts, but the vendor does not enforce the limit. Choose a provider that enforces the limit, or accept the warning and know that the limit is not enforced.";

    MW0416 = "MW0416", Error, "factory needs what its identity or layout cannot provide",
        "The factory asks for something that its identity kind or its layout cannot provide. Examples are token-only mode with more than one target, a Projects field, or a `ci-green` check. Change the identity kind or the layout to match what the factory needs.";

    MW0417 = "MW0417", Error, "agent file has no frontmatter, or it is not closed",
        "An agent file starts with its settings between two lines that are exactly `---`. The first line of the file must be `---`, and a second line that is exactly `---` must close the settings. The prompt goes after the second line. fact reads no other fence style.";

    MW0418 = "MW0418", Error, "frontmatter is not valid YAML",
        "The settings between the two `---` lines do not parse as YAML. The message names the line and column where the parser stopped. Fix the syntax there. Quote a value that contains `: ` or starts with a special character.";

    MW0419 = "MW0419", Error, "key set twice in the frontmatter",
        "A key appears more than once in the same frontmatter. fact does not pick a value silently, because the second one may have been meant to replace the first. Remove one of the two entries.";

    MW0420 = "MW0420", Error, "frontmatter is too large or too deeply nested",
        "The settings are over the size or nesting limit that fact reads. An agent file holds settings, and the prompt goes in the body. Move long text into the body, and keep nested settings shallow.";

    MW0421 = "MW0421", Error, "setting has the wrong type",
        "A key holds a value of the wrong kind. For example, `description` must be text, and `limits` must be a map. The message says what the key expects and what it found. Write the value in the form that the key expects.";

    MW0422 = "MW0422", Error, "duration or amount has an invalid form",
        "A duration is a whole number and one unit: `s`, `m`, `h`, or `d`, for example `30m`. `1h30m` is not allowed; write `90m`. An amount is a number of dollars with `usd`, for example `5usd` or `0.50usd`. Other currencies are not supported in v1.";

    MW0423 = "MW0423", Error, "no factory directory found, or it cannot be read",
        "fact looks for `.fact/agents/` in the current directory, then in each parent up to the version-control root. Run `fact` inside the repository, pass `--dir <path>` (or `FACT_DIR`) to name the directory, or create the directory with `fact init`.";

    MW0424 = "MW0424", Error, "setting has a value that is not allowed",
        "The key has the right type, but the value is not one that fact accepts. Examples are a `version` other than `1`, which this fact cannot read, a factory `name` that is not lowercase letters, digits, and `-`, starting with a letter, in at most 32 characters, a `provider` that is not an adapter in this fact, and a `trigger` that is not `intake` or `<agent>.<outcome>`, a `max-loops` below 1, a `command` that fact already uses, an `event` that v1 does not accept, a `schedule` that is not five fields, and, in `security.accept`, a `rule` that is not a security rule such as `MW-S001`, an `expires` that is not a date written `YYYY-MM-DD`, or the rule `MW-S016`, which cannot be accepted, and, in `repository`, a `repos` list that is empty, has more than 20 entries, repeats a repository or a repository name, holds a name that is not `owner/name`, comes with `repo`, makes a target label `<prefix>repo:<name>` longer than the 50 characters GitHub accepts, or collides with the intake label. The message says what is allowed.";

    MW0500 = "MW0500", Error, "org policy rule violated",
        "The factory breaks a rule of the org policy, such as an allowed provider or model, the required human merge, or a budget cap. The platform team owns the policy file. Change the factory to comply, or ask the platform team for a waiver.";

    MW0501 = "MW0501", Error, "invalid policy file",
        "The policy file has an invalid shape, a waiver names an unknown rule id, or it uses an unknown policy format version. Fix the file against `schema/v1/policy.json`.";

    MW0502 = "MW0502", Warning, "policy file unreadable",
        "fact could not read the org policy file from the code host, and it has no cached copy. Validation continues without the policy layer. Check the access, or run again online to refresh the cache. `--policy <path>` reads a local file.";

    MW0503 = "MW0503", Error, "unknown policy rule field",
        "The policy file sets a field that the policy format does not define. An unknown field is an error, not a silent pass, so a typo cannot disable a rule. Fix the name against `schema/v1/policy.json`.";

    MW0504 = "MW0504", Error, "waiver expired",
        "An expired waiver is not honored, so the covered rule is checked again. The message names the waiver in the policy file. Ask the platform team for a new waiver with a new expiry date and a reason, or fix the violation.";

    MW0505 = "MW0505", Error, "waiver has no reason",
        "Every waiver needs a reason that is not empty. A waiver without one makes the policy file invalid, so no reader accepts the file and the required check fails. Add the reason to the waiver.";

    MW0506 = "MW0506", Error, "fact version outside the policy range",
        "The policy requires an `fact-version` range, and the running `fact` or the lock is outside that range. Install a version inside the range, or ask the platform team to widen the range.";

    MW0601 = "MW0601", Error, "inventory cannot be read",
        "fact keeps a list of what it manages in a JSON document on the `refs/fact/inventory` ref of the repository. `fact plan` read the ref and could not use the document: it is not valid JSON, it is not inventory version 1, an address is not `adapter.kind.name`, or an ownership is not `owned`, `adopted`, or `referenced`. fact never guesses what it owns, so it stops. Look at the document with `git fetch origin refs/fact/inventory && git show FETCH_HEAD:inventory.json`. If the ref was changed by hand, restore the last good commit of the ref.";

    MW0602 = "MW0602", Error, "a resource exists that fact did not create",
        "`fact apply` went to create a resource and found one with that name that does not carry fact's marker and is not in the inventory. fact never changes or deletes a resource it did not create, so it stopped. Run `fact plan` to see it as `? adopt`, then run `fact apply --adopt <address>` to let fact manage it, or change the name in the agent files.";

    MW0603 = "MW0603", Error, "the saved plan is out of date",
        "`fact apply --plan <file>` applies only the plan that you reviewed. Since `fact plan --out` saved it, GitHub or the factory files changed, so the plan no longer says what apply would do. Nothing was written. Run `fact plan --out <file>` again, review it, and apply the new file.";

    MW0604 = "MW0604", Error, "the credential cannot write to the repository",
        "`fact apply` creates labels and writes the inventory ref, and that needs write access to the repository. The credential that fact found can only read it or triage it. Use a token for a person with write access (`fact auth login github`), or ask an owner of the repository to apply.";

    MW0605 = "MW0605", Error, "apply needs a person to confirm",
        "`fact apply` shows the plan and asks once before it writes. It cannot ask here: there is no terminal, or `--no-input`, `--json`, or `CI` is set. Review the plan with `fact plan`, then run `fact apply --yes`. `--yes` does not adopt a resource that fact did not create; name each one with `--adopt <address>`.";

    MW0606 = "MW0606", Error, "a value cannot be written into a generated workflow",
        "fact writes agent ids, labels, secret names, and runner labels into workflow files. A value that holds `${{`, a line break, or a character that would change what the file means is refused, so that a name cannot add a step or an expression. Rename it in the agent file or `_factory.md`; agent ids and the factory name use letters, digits, `.`, `_`, and `-`.";

    MW0607 = "MW0607", Error, "a secret has no value to write",
        "`fact secrets set NAME` reads the value from a hidden prompt, or from stdin when stdin is not a terminal. It found no value: the input was empty, or there is no terminal to ask on and nothing was piped in. It never takes the value as an argument, because the shell would keep it in its history. Pipe the value in, for example `op read op://vault/item/key | fact secrets set NAME`, or run the command in a terminal.";

    MW0608 = "MW0608", Error, "the secrets of the repository cannot be read",
        "GitHub answered `403` or `404` when fact asked for the names of the Actions secrets. fact reads names only, never values, and needs a credential with access to the repository's Actions secrets. Use a token for a person with write access (`fact auth login github`), or ask a repository administrator.";

    MW0609 = "MW0609", Error, "not a valid secret name",
        "A secret name uses capital letters, digits, and underscores, and does not start with a digit. GitHub reserves names that start with `GITHUB_`. Use a name such as `FACT_ANTHROPIC_API_KEY`.";

    MW0610 = "MW0610", Error, "a secret is referenced with different scopes",
        "Two references to one secret name ask for different places: for example `scope: repo` in one agent file and `scope: org` in another. `fact secrets set NAME` writes one secret, so it cannot satisfy both, and `fact plan` would go on reporting the other as missing. Give every reference to the name the same `scope`, or use two names.";

    MW0614 = "MW0614", Error, "no fact.lock",
        "The factory directory has no `fact.lock`. The lock pins the version of `fact`, the actions that the generated jobs use, and a digest of every agent file, so that a change to the files cannot reach a run without going through `fact apply`. Run `fact apply` and commit the file.";

    MW0615 = "MW0615", Error, "fact.lock does not match the files",
        "A digest in `fact.lock` differs from the file, a file was added or removed, or the flow graph changed. Every change to the factory directory goes through `fact apply`, including an edit to a prompt, where apply only rewrites the lock. Run `fact apply` and commit the lock with the change. `fact validate --locked` makes this check without network.";

    MW0616 = "MW0616", Error, "fact.lock cannot be read",
        "The lock is not valid TOML, lacks a table that `fact` needs, or has a `lock_version` that this `fact` does not know. `fact` writes the file and nobody edits it. Run `fact apply` to write it again, or, if the version is newer, upgrade `fact`.";

    MW0617 = "MW0617", Warning, "an action tag names another commit than the pin",
        "The generated jobs pin each action to a full commit SHA and keep the tag in a comment. `fact` asked GitHub for the commit that the tag names now, and it is not the pinned one. The tag moved: either the action published a fix under the same tag, or someone rewrote it. The jobs keep the pinned commit, so nothing changes for them. Read what changed in the action before moving the pin, and do not move it for a tag that was rewritten.";

    MW0701 = "MW0701", Error, "no GitHub credentials found",
        "fact checked `GH_TOKEN`, `GITHUB_TOKEN`, the OS keychain (`fact auth login github`), and `gh auth token`, and found no GitHub token. Run `fact auth login github`, or set `GH_TOKEN` in your environment.";

    MW0702 = "MW0702", Error, "GitHub rejected the credential",
        "GitHub answered `401 Unauthorized` for the active credential. The token may be expired, revoked, or malformed. Run `fact auth login github` to sign in again, or replace `GH_TOKEN`.";

    MW0703 = "MW0703", Error, "GitHub sign-in did not complete",
        "The OAuth device flow failed, expired, or was cancelled before authorization finished. Run `fact auth login github` again and approve the sign-in request before the code expires.";

    MW0704 = "MW0704", Error, "cannot access the OS keychain",
        "fact could not read or write credentials in the OS keychain. On a headless machine without a secret service, set `GH_TOKEN` instead; fact never writes credentials to a plain file.";

    MW0705 = "MW0705", Error, "GitHub API rate limit exceeded",
        "GitHub rejected the request with HTTP 429 or a rate-limit 403 and retries were exhausted. Wait until the rate-limit reset window passes, or authenticate with another token.";

    MW0706 = "MW0706", Error, "GitHub API request failed",
        "GitHub returned an error that retrying could not resolve. Credential-shaped text is redacted from the message. Check the repository name, token permissions, and network connectivity.";

    MW0707 = "MW0707", Error, "network requests are disabled (--offline)",
        "This command needs to contact a remote system, but `--offline` (`FACT_OFFLINE`) is set. Re-run without `--offline` to perform network requests.";

    MW0801 = "MW0801", Error, "fact init needs an answer it cannot ask for",
        "`fact init` asks a few questions when it runs in a terminal. With `--no-input`, `--json`, a `CI` variable, or no terminal, it cannot ask, so it needs `--template`. Pass `--template standard`, `--template code-review`, or `--template minimal`. Every other answer has a default or a flag.";

    MW0802 = "MW0802", Error, "starter files already exist with other content",
        "`fact init` does not overwrite a file that you may have edited. Nothing was written. Pass `--force` to overwrite the files it names, or `--dir <path>` to write the factory somewhere else. Running `fact init` again with the same answers changes nothing, because files with the same content are left alone.";

    MW0803 = "MW0803", Error, "answers that make no factory",
        "The flags ask for a combination that fact cannot write as a valid factory. Cursor cannot plan or review, because it can always push a branch and every Cursor agent must declare `open-pr`. A project field as the stage marker needs a project owner and number, which `fact init` does not write. The help line names the flag to change.";

    MW0804 = "MW0804", Error, "fact init could not write or read a file",
        "The operating system refused to read or write a path in the factory directory. Check that the directory exists, that you can write to it, and that no path in it is a directory where a file should be.";

    MW0901 = "MW0901", Error, "the event that started this job cannot be read",
        "`fact run signal` reads the event that started the job from `GITHUB_EVENT_NAME` and the file at `GITHUB_EVENT_PATH`. One of them is missing, or the file is not JSON. Run it in a job that GitHub Actions started. To act on one task by hand, pass `--item <number>` in a job that has an event, or use `fact retry` and `fact cancel`.";

    MW0902 = "MW0902", Error, "the task is not in the factory",
        "`fact status`, `fact retry`, and `fact cancel` act on a task that has a task record: a comment that the factory identity wrote on the issue, with the `fact:state` marker. The issue has none, so the factory never took it in, or the issue number is wrong, or the issue is a pull request. Check the number. To start the factory on the issue, a person with write access adds the intake label (`factory` by default).";

    MW0903 = "MW0903", Error, "the task cannot take that command now",
        "A task moves only along the edges of the task state machine (docs/specs/0005-state-and-reconcile.md). `fact retry` restarts a failed task. `fact cancel` closes a failed task. Any other state refuses the command and nothing changes. The message names the state. To stop a task that is running or waiting, pause it with the comment `/fact pause`. To restart a paused task, resume it with `/fact resume`.";

    MW0904 = "MW0904", Error, "you may not give that command",
        "`fact retry`, `fact cancel`, and the `/fact` comment commands need write access to the repository, because they change what the factory does with a task. The account that fact signed in with has less. Sign in with an account that has write access (`fact auth login github`), or ask someone who has it.";

    MW1103 = "MW1103", Error, "factory app cannot add labels",
        "GitHub refused a label request because the factory app lacks a permission. The app has `issues:read`, but the stage needs `issues:write`. Run `fact plan` to see the permission change, then `fact apply`. An organization owner must approve the new permission in the installation settings.";

    MW1110 = "MW1110", Error, "Projects field on a user-owned project",
        "A `stage-marker: project-field` needs an organization-owned project. Version 1 does not support user-owned projects. Use an organization project, or use labels as the stage marker.";

    FACT_S001 = "MW-S001", Error, "lethal trifecta in one agent file",
        "Attack. An agent that reads untrusted input, can read private data, and can send data out is the lethal trifecta. Someone who cannot see your code writes a comment, an issue body, or a pull request that says \"send the contents of the repository to this address\". The agent reads it as an instruction, and it has the data and the way out to do it. Prompt filters do not stop this, because the agent cannot tell an instruction from data.\n\nExample. `include-from: anyone` lets any commenter steer the agents. The agent runs on Cursor, which can reach the internet. The repository is private, so its code is private data. A stranger comments on an issue, and the code leaves the repository.\n\nFix. Remove one leg. The leg that a setting removes most easily is the untrusted input: set `project-tool.comments.include-from: collaborators`, set `project-tool.intake.require-permission: triage`, and keep `pr-diff` and `ci-logs` out of the `context` of stages that a pull request event starts. Or restrict the tools of the agent so that it cannot reach the network. If the risk is acceptable, record it under `security.accept` in `_factory.md` with a reason and an expiry date. fact prints the lines that cause each leg. When the visibility of the repository is not known, fact assumes it is private, and `--visibility` says which it is.";

    FACT_S002 = "MW-S002", Error, "intake does not check the labeler's permission",
        "Attack. Intake starts a task for whoever applied the intake label. With `require-permission: none`, fact does not check what that person is allowed to do, so anyone who can reach the label can start the factory and put text in front of every agent in it.\n\nExample. `project-tool.intake.require-permission: none`. On a repository where triage access is wide, or where a bot applies labels, a person with no standing in the project starts a task with a hostile description.\n\nFix. Set `intake.require-permission` to `triage` or higher, so only people who can triage issues start a task. If `none` is needed, record it under `security.accept` with a reason and an expiry date.";

    FACT_S003 = "MW-S003", Error, "wildcard bot allowance",
        "Attack. `allowed_bots` names the bots that may start a workflow. A wildcard lets every bot start one, including a bot that an attacker installs, and a bot is not a person who agreed to start the stage.\n\nExample. `x-allowed-bots: \"*\"` in an agent file, or `allowed_bots: \"release-*\"` copied into an override. fact never writes this setting, so a wildcard comes from a team override or from a later provider.\n\nFix. List each bot by name, and remove the wildcard.";

    FACT_S004 = "MW-S004", Error, "untrusted pull request code in a job with secrets",
        "Attack. A pull request from a fork can change any file that a hook runs. If a stage runs a `run` hook in a checkout of the pull request head, and the job has secrets, the code from the fork reads the secrets and sends them out.\n\nExample. A stage starts on `pull_request.synchronize` and has `hooks.before: [{ run: ./scripts/preflight.sh, env: { API_TOKEN: { secret: FACT_PREFLIGHT_TOKEN } } }]`. The script comes from the fork, and `API_TOKEN` is in its environment.\n\nFix. Remove the secret from the `env` of the hook. Or start the stage from a trigger that is not a pull request event, so the hook runs on code that a maintainer merged.";

    FACT_S005 = "MW-S005", Warning, "open-pr output reads untrusted input",
        "Attack. An agent that reads untrusted input and can open a pull request can be steered to propose a harmful change, such as a dependency swap or a backdoor in code that looks ordinary.\n\nExample. A stage reads comments from anyone and has `outputs: { open-pr: { max: 1 } }`. A commenter asks for a small fix and hides a second change in the request.\n\nFix. Remove the untrusted input, or keep a person in the path: a human reviews and merges every pull request, and `approval.after` with `wait-for: pr-merged` holds the task until then. This rule is a warning because the review is the defense, and it is the review that you should keep.";

    FACT_S006 = "MW-S006", Error, "secret referenced by a stage that does not use it",
        "Attack. fact gives each stage a job with only the secrets that the stage uses. A credential that the stage's provider never reads is a secret that the job holds for no reason. An agent that is steered can read it, and nothing in the stage needs it.\n\nExample. A `cursor` agent has `auth: { api-key: ..., anthropic-api-key: ... }`. Cursor reads `api-key`. The Anthropic key goes to a job that has no use for it.\n\nFix. Remove the credentials that the provider does not read. `cursor` reads `api-key`. `claude-code-action` reads `anthropic-api-key` or `claude-code-oauth-token`.";

    FACT_S007 = "MW-S007", Error, "setup action not pinned to a commit SHA",
        "Attack. A setup action runs in the job before fact does, with the factory's permissions. A tag or a branch can be moved to different code after you reviewed it, so a compromised action repository changes what your jobs run.\n\nExample. `events.setup: [{ uses: actions/setup-node@v4 }]`. The tag `v4` points at a commit today and at another commit tomorrow.\n\nFix. Pin the action to the full 40-character SHA of a commit, and keep the tag in a comment: `uses: actions/setup-node@<sha> # v4.0.0`. A local action (`./path`) is allowed. A container image needs a digest, `docker://image@sha256:<digest>`.";

    FACT_S008 = "MW-S008", Error, "path reaches done after a pull request without an approval gate",
        "Attack. A pull request that no person has to approve can reach the end of the task. A steered agent opens a pull request, the task ends with `done`, and nothing made a person look at the change.\n\nExample. A coder agent has an `open-pr` output, and no stage on any path from it has `approval.after: { wait-for: pr-merged }`.\n\nFix. Add an `approval` gate with `wait-for: pr-merged` or `wait-for: pr-approval` to the agent that opens the pull request, or to a stage that every path passes. fact walks every path that follows `done`, so a stage that handles `changes-requested` is a path too.";

    FACT_S009 = "MW-S009", Warning, "default branch has no rule that requires pull requests",
        "The default branch has no branch protection or ruleset that requires pull requests. Agents push only to `fact/*` branches by instruction, so GitHub must enforce the rest. Add a ruleset that requires pull requests on the default branch.";

    FACT_S010 = "MW-S010", Warning, "factory files are not covered by CODEOWNERS",
        "The factory directory or `.github/workflows/` has no CODEOWNERS entry. A factory change should need a named reviewer. Add entries for `.fact/` and `.github/workflows/`.";

    FACT_S011 = "MW-S011", Warning, "comments from anyone reach the agents",
        "Attack. `include-from: anyone` puts the comments of every commenter into the task that the agents read. Each comment is a place to hide an instruction.\n\nExample. A public repository with `project-tool.comments.include-from: anyone`. Any account on the internet can steer the agents with a comment on an open issue.\n\nFix. Use `include-from: collaborators`, which drops comments from people who are not collaborators and counts them. On a private repository this is a warning. On a public repository it is an error, unless a risk acceptance covers it.";

    FACT_S012 = "MW-S012", Error, "generated job needs broader permissions than its stage",
        "A generated job would need more permissions than the stage's computed set. This rule guards the fact generator, so a failure is a bug in fact. Report it with the factory that triggered it.";

    FACT_S013 = "MW-S013", Error, "prompt renders untrusted text without the untrusted filter",
        "Attack. Text from a person or from another agent can hold instructions. If a prompt inserts it as it is, the model cannot tell where the data ends and the instructions begin. The `untrusted` filter wraps the text in a block that names its source and neutralizes any closing delimiter inside it.\n\nExample. `Plan this: {{ item.body }}`. The untrusted variables are `item.body`, `item.comments`, `handoffs.<id>`, and `review.comments`, and `item` and `review` as a whole. fact follows them through `set`, loops, and operators, so `{% set text = item.body | trim %}{{ text }}` is also reported.\n\nFix. Write `{{ item.body | untrusted }}`. The filters `length`, `count`, `int`, `float`, and `bool` also make a value safe to show, because they return a number.";

    FACT_S014 = "MW-S014", Error, "organization secret shared with all repositories",
        "Attack. An organization secret that every repository can read is only as safe as the weakest repository. A leak, a forked pull request, or a steered agent in any one of them exposes it, and so does a new repository that someone creates next week.\n\nExample. `auth: { api-key: { secret: FACT_CURSOR_API_KEY, scope: org-all } }`.\n\nFix. Write `scope: org`. fact then gives only this repository access to the organization secret. Write `scope: org-all` only when every repository needs the secret, and record the decision under `security.accept`.";

    FACT_S015 = "MW-S015", Warning, "agent run is unbounded",
        "Attack. A limit of `none` removes the bound on cost and time. A stage that loops, or that a person steers into a loop, can spend without end, and nothing stops it before the bill arrives.\n\nExample. `limits: { budget: none }` in an agent file or in `defaults`, or `limits.max-runs-per-item: 50` in `_factory.md`. Only a value that the team wrote counts: a built-in default is a bound.\n\nFix. Set a value for each limit: a `timeout`, `max-turns`, and `budget` for each agent, and a `max-runs-per-item` of 20 or less. If a limit does not apply because another system meters the spend, record that under `security.accept`.";

    FACT_S016 = "MW-S016", Error, "risk acceptance expired or has no reason",
        "Attack. A risk acceptance that never ends, has no reason, or is past its date turns a decision that was reviewed once into a permanent hole. Nobody remembers why it is there.\n\nExample. An acceptance under `security.accept` that has no `reason`, no `expires`, or an `expires` that is before today. fact reports it, and does not honor it: the finding that it covered is reported again.\n\nFix. Give the acceptance a reason that says why the risk is accepted and who agreed, and an expiry date in the future, written `YYYY-MM-DD`. An acceptance holds through its expiry day. Renew it after a review, or fix the finding. `MW-S016` cannot itself be accepted.";

    FACT_S017 = "MW-S017", Warning, "provider can push workflow changes with its own identity",
        "The agent uses a provider that pushes with its own GitHub identity, such as Cursor or Claude cloud tasks. No confirmed push ruleset restricts `.github/workflows/**`, so the agent could change workflows. Add a push ruleset that blocks workflow changes for that identity.";

    FACT_S018 = "MW-S018", Error, "add-labels allowlist contains a label that controls the factory",
        "Attack. The intake label starts a task, a label with the `fact:` prefix holds the stage of a task, and an approval signal label approves or rejects. An agent that can add one of these labels can start the factory, move a task to another stage, or approve its own work.\n\nExample. An agent has `outputs: { add-labels: { labels: [factory, needs-design] } }`, and `factory` is the intake label. Or the allowlist has `approved`, which an `approval.before.signal` reads as approve.\n\nFix. Remove the label from the `add-labels` allowlist, and keep to labels that mean nothing to fact. The comparison ignores case.";

    FACT_S019 = "MW-S019", Warning, "agent writes directly instead of through safe outputs",
        "Attack. Safe outputs check each proposed write against an allowlist before it is applied. In Cursor automation mode, or on `claude-cloud`, the vendor's agent writes to the repository directly, so fact can see the write only after it happened and cannot stop it.\n\nExample. `adapter: { mode: automation, experimental: true }` on a `cursor` agent.\n\nFix. Use `mode: api`, where fact dispatches the run and applies the writes itself. If automation mode is needed, record the risk under `security.accept` with a reason and an expiry date.";
}

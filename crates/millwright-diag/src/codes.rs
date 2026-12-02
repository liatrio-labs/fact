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
        "`mw explain` was given an id that is not registered. Codes look like `MW0402`, for agent files, graph rules, and policy, or `MW-S001`, for security lint. The match ignores case. mw suggests the closest registered code when one is near.";

    MW0002 = "MW0002", Error, "command not yet implemented",
        "The command exists in the command tree, but mw v0.1 is built one slice at a time and this command has no implementation yet. The roadmap in `docs/roadmap.md` says which slice adds it.";

    MW0003 = "MW0003", Error, "internal error",
        "mw hit a problem that is a bug in mw, not a mistake in your files. Report it with the command that you ran and its output with `-vv`. The output never contains a secret.";

    MW0201 = "MW0201", Error, "plain string where a secret reference is expected",
        "A secret must be a reference, such as `{ secret: MW_ANTHROPIC_API_KEY }`, not a plain string. A plain string looks like a secret name, but mw cannot tell a name from a value, so it refuses the file. Write the reference form, and store the value with `mw secrets set NAME`.";

    MW0202 = "MW0202", Error, "token-shaped value found in the factory directory",
        "A file in the factory directory contains text that has the shape of a known credential, such as a GitHub token that starts with `ghp_`. Agent files are committed to the repository, so the value would leak. Remove the value, rotate it if it was real, and use a secret reference instead.";

    MW0203 = "MW0203", Error, "secret reference is malformed",
        "A secret reference is a map with exactly one of `secret`, `variable`, or `env`, which names where the value lives, and an optional `scope`, which goes only with `secret` and is `repo`, `org`, or `org-all`. A name has upper-case letters, digits, and `_`, and does not start with a digit. GitHub Actions also rejects names that start with `GITHUB_`. Fix the reference. A plain string is reported as `MW0201`.";

    MW0204 = "MW0204", Error, "reference does not resolve",
        "A setting names something that is not defined. Today that is a `profile` that `_factory.md` does not define under `profiles`. The message names where mw looked and suggests the closest name. Define the profile, or fix the spelling.";

    MW0205 = "MW0205", Error, "prompt or hook template does not compile",
        "The prompt body and each hook `comment` are MiniJinja templates that mw renders in strict mode. mw compiles them when you validate, against the variables that the stage can use, so a mistake fails here and not at run time: a syntax error, a variable that the stage does not define (a typo, or `handoffs.<id>` for an agent that is not upstream of this one), or a filter that does not exist. The variables are listed under \"The prompt body\" in `docs/specs/0002-agent-files.md`.";

    MW0401 = "MW0401", Error, "no intake agent",
        "Exactly one agent file must have `trigger: intake`. The intake agent is where a task enters the factory. Set `trigger: intake` on the first stage, and remove it from the others.";

    MW0402 = "MW0402", Error, "unknown agent in trigger",
        "Every trigger names an agent file that exists, in the form `<id>.<outcome>`. A misspelled id leaves a stage that never starts. mw suggests the closest id. Fix the spelling, or add the missing agent file.";

    MW0403 = "MW0403", Error, "trigger names an outcome the stage cannot produce",
        "A stage can finish only with the outcomes that its outputs and gates allow. A trigger on any other outcome would never fire. Use an outcome that the source stage can produce, or add the output that produces it.";

    MW0404 = "MW0404", Error, "two agents triggered by the same outcome",
        "Two agent files are triggered by the same `<id>.<outcome>`. Version 1 has no parallel stages, so both would start on one task and race. Give one of them a different trigger. Two files with `trigger: intake` are reported as `MW0401`.";

    MW0405 = "MW0405", Error, "orphan agent file",
        "An agent file is not reached by any path of triggers from a stage that starts on its own (`intake`, or a `command`, `event`, or `schedule` trigger), and it does not start on its own, so nothing starts it. Connect it to the flow, give it a trigger that starts it, or remove the file. A trigger that was already reported as `MW0402` or `MW0403` is not reported again as an orphan.";

    MW0406 = "MW0406", Error, "trigger cycle without max-loops",
        "A cycle of triggers can run forever. Each cycle needs at least one edge with `max-loops`, which bounds how many times the cycle runs. Add `max-loops` to one edge of the cycle.";

    MW0407 = "MW0407", Error, "required agent setting missing after inheritance",
        "After inheritance from `_factory.md` and the profile, the agent is missing `description`, `provider`, `trigger`, or a non-empty body. The message names the inheritance chain that mw checked. Set the key in the agent file, or in the defaults that the file inherits from.";

    MW0408 = "MW0408", Warning, "outcome leads to an unhelpful ending",
        "An outcome leads to a dead end that leaves the task in an unhelpful state. Examples are an unhandled `changes-requested`, and a `pr-merged` approval with no `open-pr` output upstream. Route the outcome to a stage, or add the output that makes the approval meaningful.";

    MW0409 = "MW0409", Error, "invalid agent file name",
        "File names must be valid ids. Names that start with `_` are reserved, and `_factory.md` is the only one in use. Two names must not differ only by case. If `name` is set, it must equal the file name without `.md`.";

    MW0410 = "MW0410", Error, "unknown key or key in the wrong file",
        "mw rejects every key that it does not know, so a typo cannot silently do nothing. The message suggests the closest key. A factory key in an agent file belongs in `_factory.md`, and an agent key at the top level of `_factory.md` belongs in an agent file. Keys that start with `x-` are ignored, so teams can attach their own metadata.";

    MW0411 = "MW0411", Error, "capability not supported by the adapter",
        "The agent needs something that its provider cannot do. Examples are a Cursor agent without an `open-pr` output, because Cursor can always push its branch, and a `tools` list on Cursor, which cannot restrict tools. Later slices add hook actions, approval `wait-for` values, and completion modes. Change the provider, or remove the feature.";

    MW0412 = "MW0412", Warning, "trigger cycle without team-set limits",
        "A trigger cycle runs agents again and again. The team did not set limits for an agent in the cycle, either in its file or in `_factory.md` `defaults.limits`, or a limit is set to `none`. Built-in defaults then apply. Set explicit `limits` in the agent file or in `defaults.limits`.";

    MW0413 = "MW0413", Error, "description or intent is missing or too long",
        "`description` is required. It is one line of at most 120 characters. `intent` is at most 500 characters. The description is shown in `mw graph`, `mw status`, `mw plan`, and status comments.";

    MW0414 = "MW0414", Error, "invalid outputs",
        "The `outputs` key is invalid. Examples are an unknown kind (mw suggests the closest one), `max` outside 1 to 10 or above 1 on `open-pr`, an option that the kind does not take, such as `labels` on `comment`, `add-labels` without a `labels` allowlist, a `branch` that does not start with `mw/`, or `outputs` in `defaults` or in a profile. When `outputs` is missing, the agent can write nothing. `outputs` is never inherited.";

    MW0415 = "MW0415", Warning, "limit the adapter cannot enforce",
        "The adapter of the agent cannot enforce a limit that the file sets. An example is `max-turns` on Cursor. The run still starts, but the vendor does not enforce the limit. Choose a provider that enforces the limit, or accept the warning and know that the limit is not enforced.";

    MW0416 = "MW0416", Error, "factory needs what its identity or layout cannot provide",
        "The factory asks for something that its identity kind or its layout cannot provide. Examples are token-only mode with more than one target, a Projects field, or a `ci-green` check. Change the identity kind or the layout to match what the factory needs.";

    MW0417 = "MW0417", Error, "agent file has no frontmatter, or it is not closed",
        "An agent file starts with its settings between two lines that are exactly `---`. The first line of the file must be `---`, and a second line that is exactly `---` must close the settings. The prompt goes after the second line. mw reads no other fence style.";

    MW0418 = "MW0418", Error, "frontmatter is not valid YAML",
        "The settings between the two `---` lines do not parse as YAML. The message names the line and column where the parser stopped. Fix the syntax there. Quote a value that contains `: ` or starts with a special character.";

    MW0419 = "MW0419", Error, "key set twice in the frontmatter",
        "A key appears more than once in the same frontmatter. mw does not pick a value silently, because the second one may have been meant to replace the first. Remove one of the two entries.";

    MW0420 = "MW0420", Error, "frontmatter is too large or too deeply nested",
        "The settings are over the size or nesting limit that mw reads. An agent file holds settings, and the prompt goes in the body. Move long text into the body, and keep nested settings shallow.";

    MW0421 = "MW0421", Error, "setting has the wrong type",
        "A key holds a value of the wrong kind. For example, `description` must be text, and `limits` must be a map. The message says what the key expects and what it found. Write the value in the form that the key expects.";

    MW0422 = "MW0422", Error, "duration or amount has an invalid form",
        "A duration is a whole number and one unit: `s`, `m`, `h`, or `d`, for example `30m`. `1h30m` is not allowed; write `90m`. An amount is a number of dollars with `usd`, for example `5usd` or `0.50usd`. Other currencies are not supported in v1.";

    MW0423 = "MW0423", Error, "no factory directory found, or it cannot be read",
        "mw looks for `.millwright/agents/` in the current directory, then in each parent up to the version-control root. Run `mw` inside the repository, pass `--dir <path>` (or `MW_DIR`) to name the directory, or create the directory with `mw init`.";

    MW0424 = "MW0424", Error, "setting has a value that is not allowed",
        "The key has the right type, but the value is not one that mw accepts. Examples are a `version` other than `1`, which this mw cannot read, a factory `name` that is not lowercase letters, digits, and `-`, starting with a letter, in at most 32 characters, a `provider` that is not an adapter in this mw, and a `trigger` that is not `intake` or `<agent>.<outcome>`, a `max-loops` below 1, a `command` that mw already uses, an `event` that v1 does not accept, or a `schedule` that is not five fields. The message says what is allowed.";

    MW0500 = "MW0500", Error, "org policy rule violated",
        "The factory breaks a rule of the org policy, such as an allowed provider or model, the required human merge, or a budget cap. The platform team owns the policy file. Change the factory to comply, or ask the platform team for a waiver.";

    MW0501 = "MW0501", Error, "invalid policy file",
        "The policy file has an invalid shape, a waiver names an unknown rule id, or it uses an unknown policy format version. Fix the file against `schema/v1/policy.json`.";

    MW0502 = "MW0502", Warning, "policy file unreadable",
        "mw could not read the org policy file from the code host, and it has no cached copy. Validation continues without the policy layer. Check the access, or run again online to refresh the cache. `--policy <path>` reads a local file.";

    MW0503 = "MW0503", Error, "unknown policy rule field",
        "The policy file sets a field that the policy format does not define. An unknown field is an error, not a silent pass, so a typo cannot disable a rule. Fix the name against `schema/v1/policy.json`.";

    MW0504 = "MW0504", Error, "waiver expired",
        "An expired waiver is not honored, so the covered rule is checked again. The message names the waiver in the policy file. Ask the platform team for a new waiver with a new expiry date and a reason, or fix the violation.";

    MW0505 = "MW0505", Error, "waiver has no reason",
        "Every waiver needs a reason that is not empty. A waiver without one makes the policy file invalid, so no reader accepts the file and the required check fails. Add the reason to the waiver.";

    MW0506 = "MW0506", Error, "mw version outside the policy range",
        "The policy requires an `mw-version` range, and the running `mw` or the lock is outside that range. Install a version inside the range, or ask the platform team to widen the range.";

    MW0701 = "MW0701", Error, "no GitHub credentials found",
        "millwright checked `GH_TOKEN`, `GITHUB_TOKEN`, the OS keychain (`mw auth login github`), and `gh auth token`, and found no GitHub token. Run `mw auth login github`, or set `GH_TOKEN` in your environment.";

    MW0702 = "MW0702", Error, "GitHub rejected the credential",
        "GitHub answered `401 Unauthorized` for the active credential. The token may be expired, revoked, or malformed. Run `mw auth login github` to sign in again, or replace `GH_TOKEN`.";

    MW0703 = "MW0703", Error, "GitHub sign-in did not complete",
        "The OAuth device flow failed, expired, or was cancelled before authorization finished. Run `mw auth login github` again and approve the sign-in request before the code expires.";

    MW0704 = "MW0704", Error, "cannot access the OS keychain",
        "millwright could not read or write credentials in the OS keychain. On a headless machine without a secret service, set `GH_TOKEN` instead; millwright never writes credentials to a plain file.";

    MW0705 = "MW0705", Error, "GitHub API rate limit exceeded",
        "GitHub rejected the request with HTTP 429 or a rate-limit 403 and retries were exhausted. Wait until the rate-limit reset window passes, or authenticate with another token.";

    MW0706 = "MW0706", Error, "GitHub API request failed",
        "GitHub returned an error that retrying could not resolve. Credential-shaped text is redacted from the message. Check the repository name, token permissions, and network connectivity.";

    MW0707 = "MW0707", Error, "network requests are disabled (--offline)",
        "This command needs to contact a remote system, but `--offline` (`MW_OFFLINE`) is set. Re-run without `--offline` to perform network requests.";

    MW0801 = "MW0801", Error, "mw init needs an answer it cannot ask for",
        "`mw init` asks a few questions when it runs in a terminal. With `--no-input`, `--json`, a `CI` variable, or no terminal, it cannot ask, so it needs `--template`. Pass `--template standard`, `--template code-review`, or `--template minimal`. Every other answer has a default or a flag.";

    MW0802 = "MW0802", Error, "starter files already exist with other content",
        "`mw init` does not overwrite a file that you may have edited. Nothing was written. Pass `--force` to overwrite the files it names, or `--dir <path>` to write the factory somewhere else. Running `mw init` again with the same answers changes nothing, because files with the same content are left alone.";

    MW0803 = "MW0803", Error, "answers that make no factory",
        "The flags ask for a combination that mw cannot write as a valid factory. Cursor cannot plan or review, because it can always push a branch and every Cursor agent must declare `open-pr`. A project field as the stage marker needs a project owner and number, which `mw init` does not write. The help line names the flag to change.";

    MW0804 = "MW0804", Error, "mw init could not write or read a file",
        "The operating system refused to read or write a path in the factory directory. Check that the directory exists, that you can write to it, and that no path in it is a directory where a file should be.";

    MW1103 = "MW1103", Error, "factory app cannot add labels",
        "GitHub refused a label request because the factory app lacks a permission. The app has `issues:read`, but the stage needs `issues:write`. Run `mw plan` to see the permission change, then `mw apply`. An organization owner must approve the new permission in the installation settings.";

    MW1110 = "MW1110", Error, "Projects field on a user-owned project",
        "A `stage-marker: project-field` needs an organization-owned project. Version 1 does not support user-owned projects. Use an organization project, or use labels as the stage marker.";

    MW_S001 = "MW-S001", Error, "lethal trifecta in one agent file",
        "One agent file has all three legs of the lethal trifecta: it reads untrusted input, it can read private data, and it can communicate outside the repository. A steered agent could then leak private data. Remove one leg. Keeping `include-from: collaborators` and gated intake usually removes the untrusted input.";

    MW_S002 = "MW-S002", Error, "intake does not check the labeler's permission",
        "Intake accepts a task from anyone who can apply the intake label, because `require-permission` is `none`. Set `intake.require-permission` to `triage` or higher. Accepting `none` needs a risk acceptance with a reason and an expiry.";

    MW_S003 = "MW-S003", Error, "wildcard bot allowance",
        "`allowed_bots` contains a wildcard, so any bot can start a stage. mw never generates this setting. Remove the wildcard, and list the bots by name.";

    MW_S004 = "MW-S004", Error, "untrusted pull request code in a job with secrets",
        "A stage would run code from a pull request head, for example a `run:` hook on a fork, in a job that has secrets in its environment. The fork can read those secrets. Keep secrets out of jobs that run untrusted code.";

    MW_S005 = "MW-S005", Warning, "open-pr output reads untrusted input",
        "The agent reads untrusted input and can open a pull request. A steered agent could propose a harmful change. Review each change, keep intake gated, and keep the human merge.";

    MW_S006 = "MW-S006", Error, "secret referenced by a stage that does not use it",
        "mw generates a separate environment for each stage. A stage that lists a secret that it does not use receives the secret for no reason. Remove the extra secret from the stage.";

    MW_S007 = "MW-S007", Error, "setup action not pinned to a commit SHA",
        "An action in `events.setup` uses a tag or a branch, and the code behind it can change. Pin the action to a full commit SHA, and keep the tag in a comment.";

    MW_S008 = "MW-S008", Error, "path reaches done after a pull request without an approval gate",
        "A path in the graph reaches `done` after a pull request exists, and no approval gate waits for the merge or an approval. A pull request could then finish without a person. Add an `approval` gate with `wait-for: pr-merged` or `wait-for: pr-approval`.";

    MW_S009 = "MW-S009", Warning, "default branch has no rule that requires pull requests",
        "The default branch has no branch protection or ruleset that requires pull requests. Agents push only to `mw/*` branches by instruction, so GitHub must enforce the rest. Add a ruleset that requires pull requests on the default branch.";

    MW_S010 = "MW-S010", Warning, "factory files are not covered by CODEOWNERS",
        "The factory directory or `.github/workflows/` has no CODEOWNERS entry. A factory change should need a named reviewer. Add entries for `.millwright/` and `.github/workflows/`.";

    MW_S011 = "MW-S011", Warning, "comments from anyone reach the agents",
        "`comments.include-from` is `anyone`, so anyone can steer the agents with comments. Use `include-from: collaborators`. On a public repository this is an error, unless a risk acceptance covers it.";

    MW_S012 = "MW-S012", Error, "generated job needs broader permissions than its stage",
        "A generated job would need more permissions than the stage's computed set. This rule guards the mw generator, so a failure is a bug in mw. Report it with the factory that triggered it.";

    MW_S013 = "MW-S013", Error, "prompt renders untrusted text without the untrusted filter",
        "A prompt inserts untrusted text, such as an issue body, without the `untrusted` filter. The filter marks the text as data and escapes any delimiter inside it. Add `| untrusted` where the text is rendered.";

    MW_S014 = "MW-S014", Error, "organization secret shared with all repositories",
        "An organization secret is visible to every repository. mw limits an organization secret to this repository unless `scope: org-all` is written. Write `scope: org-all` only when every repository needs the secret.";

    MW_S015 = "MW-S015", Warning, "agent run is unbounded",
        "An effective limit is `none`, or `max-runs-per-item` is above 20. An unbounded agent is a cost and abuse risk. Set a timeout, a turn limit, and a budget for each agent.";

    MW_S016 = "MW-S016", Error, "risk acceptance expired or has no reason",
        "A risk acceptance has passed its expiry date, or it has no reason. Renew it with a reason and a new expiry date, or fix the finding that it covers.";

    MW_S017 = "MW-S017", Warning, "provider can push workflow changes with its own identity",
        "The agent uses a provider that pushes with its own GitHub identity, such as Cursor or Claude cloud tasks. No confirmed push ruleset restricts `.github/workflows/**`, so the agent could change workflows. Add a push ruleset that blocks workflow changes for that identity.";

    MW_S018 = "MW-S018", Error, "add-labels allowlist contains a label that controls the factory",
        "An `add-labels` allowlist contains the intake label, a label with the `mw:` prefix, or a label that an approval signal uses. An agent could then start the factory, move a task, or approve it. Remove that label from the allowlist.";

    MW_S019 = "MW-S019", Warning, "agent writes directly instead of through safe outputs",
        "The agent uses Cursor automation mode, or another mode that writes directly instead of through safe outputs. mw checks the writes after the fact and cannot stop them. The mode needs `experimental: true`. Use the standard mode unless the team needs automation mode.";
}

//! Hook parsing and execution for `hooks.before` and `hooks.after`
//! (`docs/specs/0002-agent-files.md`, "Hooks").

use std::path::Path;
use std::process::Command;

use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::Method;
use millwright_adapters::issues::GitHubIssues;
use millwright_adapters::secret::scrub_secrets;
use millwright_adapters::{RunCx, TaskId};
use millwright_config::factory::FACTORY_FILE;
use millwright_config::frontmatter;
use millwright_config::inherit::{EffectiveAgent, Plain, Setting, Value};
use millwright_config::node::Node;
use millwright_config::parse::parse_entries;
use serde_json::{Value as Json, json};

use crate::auth::AuthDeps;
use crate::stage::prompt::{self, TemplateVars};
use crate::validate::Discovered;

/// `_factory.md` `coordination.project` settings needed by `set-status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectTarget {
    pub(crate) owner: String,
    pub(crate) number: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HookStep {
    pub(crate) when: Option<Vec<String>>,
    pub(crate) action: HookAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HookAction {
    Check(String),
    Run {
        command: String,
        env: Vec<(String, String)>,
    },
    AddLabel(Vec<String>),
    RemoveLabel(Vec<String>),
    SetStatus(String),
    Assign(Vec<String>),
    Comment(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HookRunOutcome {
    pub(crate) passed: bool,
    pub(crate) failure_summary: Option<String>,
    pub(crate) executed: usize,
    pub(crate) masks: Vec<String>,
}

/// Parses `hooks.before` or `hooks.after` from an agent's resolved settings.
#[must_use]
pub(crate) fn parse(agent: &EffectiveAgent, phase: &str) -> Vec<HookStep> {
    let Some(hooks) = agent.get("hooks") else {
        return Vec::new();
    };
    let Value::Map(phases) = &hooks.value else {
        return Vec::new();
    };
    let Some(Setting {
        value: Value::Plain(Plain::List(items)),
        ..
    }) = phases.iter().find(|setting| setting.key == phase)
    else {
        return Vec::new();
    };
    items.iter().filter_map(parse_step).collect()
}

fn parse_step(plain: &Plain) -> Option<HookStep> {
    let Plain::Map(pairs) = plain else {
        return None;
    };
    let when = pairs
        .iter()
        .find(|(k, _)| k == "if")
        .map(|(_, v)| text_list(v));
    let env = pairs
        .iter()
        .find(|(k, _)| k == "env")
        .map(|(_, v)| parse_env_refs(v))
        .unwrap_or_default();

    for (key, value) in pairs {
        let action = match key.as_str() {
            "check" => plain_text(value).map(HookAction::Check)?,
            "run" => plain_text(value).map(|command| HookAction::Run {
                command,
                env: env.clone(),
            })?,
            "add-label" => HookAction::AddLabel(text_list(value)),
            "remove-label" => HookAction::RemoveLabel(text_list(value)),
            "set-status" => plain_text(value).map(HookAction::SetStatus)?,
            "assign" => HookAction::Assign(text_list(value)),
            "comment" => plain_text(value).map(HookAction::Comment)?,
            _ => continue,
        };
        return Some(HookStep { when, action });
    }
    None
}

fn plain_text(plain: &Plain) -> Option<String> {
    match plain {
        Plain::Text(text) => Some(text.clone()),
        _ => None,
    }
}

fn text_list(plain: &Plain) -> Vec<String> {
    match plain {
        Plain::Text(text) => vec![text.clone()],
        Plain::List(items) => items.iter().filter_map(plain_text).collect(),
        _ => Vec::new(),
    }
}

fn parse_env_refs(plain: &Plain) -> Vec<(String, String)> {
    let Plain::Map(entries) = plain else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|(var, val)| ref_name(val).map(|name| (var.clone(), name)))
        .collect()
}

fn ref_name(plain: &Plain) -> Option<String> {
    let Plain::Map(entries) = plain else {
        return None;
    };
    entries
        .iter()
        .find(|(k, _)| matches!(k.as_str(), "secret" | "variable" | "env"))
        .and_then(|(_, v)| plain_text(v))
}

pub(crate) struct HookCx<'a> {
    pub(crate) client: &'a GitHubClient,
    pub(crate) adapter: &'a GitHubIssues,
    pub(crate) owner: &'a str,
    pub(crate) repo: &'a str,
    pub(crate) item: u64,
    pub(crate) item_kind: &'a str,
    pub(crate) stage_id: &'a str,
    pub(crate) workdir: &'a Path,
    pub(crate) deps: &'a AuthDeps,
    pub(crate) project: Option<&'a ProjectTarget>,
    pub(crate) vars: &'a TemplateVars<'a>,
}

/// Runs matching hook steps in order, stopping on the first failing `check`, `run`, or API call.
pub(crate) async fn execute(
    steps: &[HookStep],
    outcome_filter: Option<&str>,
    cx: &HookCx<'_>,
) -> HookRunOutcome {
    let mut out = HookRunOutcome {
        passed: true,
        failure_summary: None,
        executed: 0,
        masks: Vec::new(),
    };
    for step in steps {
        if let Some(allowed) = &step.when
            && !outcome_filter.is_some_and(|actual| allowed.iter().any(|w| w == actual))
        {
            continue;
        }
        out.executed += 1;
        if let Err(reason) = run_one(&step.action, cx, &mut out.masks).await {
            out.passed = false;
            out.failure_summary = Some(reason);
            return out;
        }
    }
    out
}

async fn run_one(
    action: &HookAction,
    cx: &HookCx<'_>,
    masks: &mut Vec<String>,
) -> Result<(), String> {
    match action {
        HookAction::Check(name) => run_check(name, cx).await,
        HookAction::Run { command, env } => run_shell(command, env, cx, masks),
        HookAction::AddLabel(labels) => add_labels(cx, labels).await,
        HookAction::RemoveLabel(labels) => remove_labels(cx, labels).await,
        HookAction::SetStatus(status) => set_status(cx, status).await,
        HookAction::Assign(assignees) => assign_people(cx, assignees).await,
        HookAction::Comment(template) => post_comment(cx, template).await,
    }
}

async fn run_check(name: &str, cx: &HookCx<'_>) -> Result<(), String> {
    match name {
        "acceptance-criteria" => check_acceptance_criteria(cx).await,
        "linked-task" => check_linked_task(cx).await,
        "ci-green" => check_ci_green(cx).await,
        other => Err(format!("unknown check `{other}`")),
    }
}

async fn check_acceptance_criteria(cx: &HookCx<'_>) -> Result<(), String> {
    let issue: Json = cx
        .client
        .get_json(&format!(
            "/repos/{}/{}/issues/{}",
            cx.owner, cx.repo, cx.item
        ))
        .await
        .map_err(|err| err.to_string())?;
    let body = issue.get("body").and_then(Json::as_str).unwrap_or_default();
    let has_checklist = body.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("- [ ] ")
            || trimmed.starts_with("- [x] ")
            || trimmed.starts_with("- [X] ")
            || trimmed.starts_with("* [ ] ")
            || trimmed.starts_with("* [x] ")
    });
    let has_heading = body
        .lines()
        .any(|line| line.to_ascii_lowercase().contains("acceptance criteria"));
    if has_checklist || has_heading {
        Ok(())
    } else {
        Err(format!(
            "check `acceptance-criteria` failed: #{} has no checklist or Acceptance criteria heading",
            cx.item
        ))
    }
}

async fn find_task_pull(cx: &HookCx<'_>) -> Result<Option<Json>, String> {
    let issue: Json = cx
        .client
        .get_json(&format!(
            "/repos/{}/{}/issues/{}",
            cx.owner, cx.repo, cx.item
        ))
        .await
        .map_err(|err| err.to_string())?;
    if issue.get("pull_request").is_some() {
        let pr: Json = cx
            .client
            .get_json(&format!(
                "/repos/{}/{}/pulls/{}",
                cx.owner, cx.repo, cx.item
            ))
            .await
            .map_err(|err| err.to_string())?;
        return Ok(Some(pr));
    }
    let pulls: Vec<Json> = cx
        .client
        .get_json(&format!(
            "/repos/{}/{}/pulls?state=open&per_page=100",
            cx.owner, cx.repo
        ))
        .await
        .map_err(|err| err.to_string())?;
    let branch_prefix = format!("mw/{}-", cx.item);
    let exact_branch = format!("mw/{}", cx.item);
    let marker = format!("<!-- mw:item {} -->", cx.item);
    Ok(pulls.into_iter().find(|pr| {
        let head_ref = pr
            .pointer("/head/ref")
            .and_then(Json::as_str)
            .unwrap_or_default();
        let body = pr.get("body").and_then(Json::as_str).unwrap_or_default();
        head_ref.starts_with(&branch_prefix)
            || head_ref == exact_branch
            || body.contains(&marker)
            || mentions_item(body, cx.item)
    }))
}

/// Whether `body` names the item as a whole issue reference, so `#12` does not match `#123`.
pub(crate) fn mentions_item(body: &str, item: u64) -> bool {
    let reference = format!("#{item}");
    body.match_indices(&reference).any(|(at, _)| {
        !body[at + reference.len()..]
            .chars()
            .next()
            .is_some_and(|next| next.is_ascii_alphanumeric() || next == '_')
    })
}

async fn check_linked_task(cx: &HookCx<'_>) -> Result<(), String> {
    let Some(pr) = find_task_pull(cx).await? else {
        return Err(format!(
            "check `linked-task` failed: no open pull request links #{}",
            cx.item
        ));
    };
    let body = pr.get("body").and_then(Json::as_str).unwrap_or_default();
    let head = pr
        .pointer("/head/ref")
        .and_then(Json::as_str)
        .unwrap_or_default();
    let marker = format!("<!-- mw:item {} -->", cx.item);
    if body.contains(&marker)
        || mentions_item(body, cx.item)
        || head.starts_with(&format!("mw/{}-", cx.item))
    {
        Ok(())
    } else {
        Err(format!(
            "check `linked-task` failed: pull request does not reference #{}",
            cx.item
        ))
    }
}

async fn check_ci_green(cx: &HookCx<'_>) -> Result<(), String> {
    let Some(pr) = find_task_pull(cx).await? else {
        return Err(format!(
            "check `ci-green` failed: no pull request found for #{}",
            cx.item
        ));
    };
    let sha = pr
        .pointer("/head/sha")
        .and_then(Json::as_str)
        .ok_or_else(|| "check `ci-green` failed: pull request head SHA missing".to_owned())?;
    let runs: Json = cx
        .client
        .get_json(&format!(
            "/repos/{}/{}/commits/{sha}/check-runs",
            cx.owner, cx.repo
        ))
        .await
        .map_err(|err| err.to_string())?;
    let check_runs = runs
        .get("check_runs")
        .and_then(Json::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if check_runs.is_empty() {
        return Err("check `ci-green` failed: no check runs reported on head".to_owned());
    }
    for run in check_runs {
        let name = run.get("name").and_then(Json::as_str).unwrap_or("check");
        let status = run.get("status").and_then(Json::as_str).unwrap_or_default();
        if status != "completed" {
            return Err(format!(
                "check `ci-green` failed: `{name}` is `{status}` (not completed)"
            ));
        }
        let conclusion = run
            .get("conclusion")
            .and_then(Json::as_str)
            .unwrap_or_default();
        if !matches!(conclusion, "success" | "neutral" | "skipped") {
            return Err(format!(
                "check `ci-green` failed: `{name}` concluded `{conclusion}`"
            ));
        }
    }
    let statuses: Json = cx
        .client
        .get_json(&format!(
            "/repos/{}/{}/commits/{sha}/status",
            cx.owner, cx.repo
        ))
        .await
        .map_err(|err| err.to_string())?;
    let reported = statuses
        .get("total_count")
        .and_then(Json::as_u64)
        .unwrap_or_default();
    let state = statuses
        .get("state")
        .and_then(Json::as_str)
        .unwrap_or_default();
    if reported > 0 && state != "success" {
        return Err(format!(
            "check `ci-green` failed: the commit statuses on head are `{state}`"
        ));
    }
    Ok(())
}

fn run_shell(
    command: &str,
    env_refs: &[(String, String)],
    cx: &HookCx<'_>,
    masks: &mut Vec<String>,
) -> Result<(), String> {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };
    cmd.current_dir(cx.workdir);
    cmd.env_clear();
    for base in ["PATH", "HOME", "TERM", "TMPDIR"] {
        if let Some(val) = cx.deps.env.var(base).or_else(|| std::env::var(base).ok()) {
            cmd.env(base, val);
        }
    }
    cmd.env("MW_ITEM_ID", cx.item.to_string());
    cmd.env("MW_ITEM_KIND", cx.item_kind);
    cmd.env("MW_STAGE", cx.stage_id);
    cmd.env("MW_REPO", format!("{}/{}", cx.owner, cx.repo));

    let mut secret_values = Vec::new();
    for (var, ref_name) in env_refs {
        if let Some(value) = cx.deps.env.var(ref_name) {
            cmd.env(var, &value);
            masks.push(value.clone());
            secret_values.push(value);
        }
    }

    let output = cmd
        .output()
        .map_err(|err| format!("hook `run` could not start `{command}`: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&stderr);
    }
    let mut masked = scrub_secrets(&combined);
    for secret in &secret_values {
        if !secret.is_empty() {
            masked = masked.replace(secret, "[REDACTED]");
        }
    }
    let lines: Vec<&str> = masked.lines().collect();
    let start = lines.len().saturating_sub(50);
    let tail = lines[start..].join("\n");
    let code = output.status.code().unwrap_or(1);
    Err(format!("hook `run` exited with {code}:\n{tail}"))
}

async fn add_labels(cx: &HookCx<'_>, labels: &[String]) -> Result<(), String> {
    if labels.is_empty() {
        return Ok(());
    }
    let body = json!({ "labels": labels }).to_string();
    cx.client
        .request(
            Method::Post,
            &format!("/repos/{}/{}/issues/{}/labels", cx.owner, cx.repo, cx.item),
            Some(body),
        )
        .await
        .map(|_| ())
        .map_err(|err| err.to_string())
}

async fn remove_labels(cx: &HookCx<'_>, labels: &[String]) -> Result<(), String> {
    for label in labels {
        let encoded = encode_segment(label);
        match cx
            .client
            .request(
                Method::Delete,
                &format!(
                    "/repos/{}/{}/issues/{}/labels/{encoded}",
                    cx.owner, cx.repo, cx.item
                ),
                None,
            )
            .await
        {
            Ok(_) => {}
            Err(err) if err.status() == Some(404) => {}
            Err(err) => return Err(err.to_string()),
        }
    }
    Ok(())
}

async fn assign_people(cx: &HookCx<'_>, assignees: &[String]) -> Result<(), String> {
    if assignees.is_empty() {
        return Ok(());
    }
    let body = json!({ "assignees": assignees }).to_string();
    cx.client
        .request(
            Method::Post,
            &format!(
                "/repos/{}/{}/issues/{}/assignees",
                cx.owner, cx.repo, cx.item
            ),
            Some(body),
        )
        .await
        .map(|_| ())
        .map_err(|err| err.to_string())
}

async fn post_comment(cx: &HookCx<'_>, template: &str) -> Result<(), String> {
    let body = prompt::render(template, cx.vars)?;
    let id = TaskId::new(cx.item.to_string());
    cx.adapter
        .reply(&RunCx::factory(), &id, &body)
        .await
        .map_err(|err| err.to_string())
}

async fn set_status(cx: &HookCx<'_>, status_name: &str) -> Result<(), String> {
    let Some(project) = cx.project else {
        return Err(
            "hook `set-status` requires `coordination.project` in `_factory.md`".to_owned(),
        );
    };
    let (project_id, field_id, option_id, item_id) =
        resolve_project_ids(cx, project, status_name).await?;
    let update_mutation = r"mutation($projectId:ID!,$itemId:ID!,$fieldId:ID!,$optionId:String!){updateProjectV2ItemFieldValue(input:{projectId:$projectId,itemId:$itemId,fieldId:$fieldId,value:{singleSelectOptionId:$optionId}}){projectV2Item{id}}}";
    let update_payload = json!({
        "query": update_mutation,
        "variables": {
            "projectId": project_id,
            "itemId": item_id,
            "fieldId": field_id,
            "optionId": option_id,
        }
    })
    .to_string();
    cx.client
        .request(Method::Post, "/graphql", Some(update_payload))
        .await
        .map(|_| ())
        .map_err(|err| err.to_string())
}

async fn resolve_project_ids(
    cx: &HookCx<'_>,
    project: &ProjectTarget,
    status_name: &str,
) -> Result<(String, String, String, String), String> {
    let lookup_query = r#"query($owner:String!,$number:Int!,$repoOwner:String!,$repoName:String!,$issueNumber:Int!){organization(login:$owner){projectV2(number:$number){id field(name:"Status"){... on ProjectV2SingleSelectField{id options{id name}}}}} user(login:$owner){projectV2(number:$number){id field(name:"Status"){... on ProjectV2SingleSelectField{id options{id name}}}}} repository(owner:$repoOwner,name:$repoName){issueOrPullRequest(number:$issueNumber){... on Issue{id projectItems(first:20){nodes{id project{id}}}} ... on PullRequest{id projectItems(first:20){nodes{id project{id}}}}}}}"#;
    let payload = json!({
        "query": lookup_query,
        "variables": {
            "owner": project.owner,
            "number": project.number,
            "repoOwner": cx.owner,
            "repoName": cx.repo,
            "issueNumber": cx.item,
        }
    })
    .to_string();
    let response = cx
        .client
        .request(Method::Post, "/graphql", Some(payload))
        .await
        .map_err(|err| err.to_string())?;
    let data: Json = serde_json::from_str(&response.body).map_err(|err| err.to_string())?;
    let project_node = data
        .pointer("/data/organization/projectV2")
        .filter(|v| !v.is_null())
        .or_else(|| {
            data.pointer("/data/user/projectV2")
                .filter(|v| !v.is_null())
        })
        .ok_or_else(|| format!("project {}/#{} not found", project.owner, project.number))?;
    let project_id = project_node
        .get("id")
        .and_then(Json::as_str)
        .ok_or_else(|| "project id missing".to_owned())?
        .to_owned();
    let field_id = project_node
        .pointer("/field/id")
        .and_then(Json::as_str)
        .ok_or_else(|| "project `Status` field missing".to_owned())?
        .to_owned();
    let option_id = project_node
        .pointer("/field/options")
        .and_then(Json::as_array)
        .and_then(|opts| {
            opts.iter().find(|opt| {
                opt.get("name")
                    .and_then(Json::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case(status_name))
            })
        })
        .and_then(|opt| opt.get("id"))
        .and_then(Json::as_str)
        .ok_or_else(|| format!("project `Status` option `{status_name}` not found"))?
        .to_owned();
    let item_id = ensure_project_item(cx, &data, &project_id).await?;
    Ok((project_id, field_id, option_id, item_id))
}

async fn ensure_project_item(
    cx: &HookCx<'_>,
    data: &Json,
    project_id: &str,
) -> Result<String, String> {
    let issue_node = data.pointer("/data/repository/issueOrPullRequest");
    if let Some(existing) = issue_node
        .and_then(|n| n.pointer("/projectItems/nodes"))
        .and_then(Json::as_array)
        .and_then(|nodes| {
            nodes
                .iter()
                .find(|node| node.pointer("/project/id").and_then(Json::as_str) == Some(project_id))
        })
        .and_then(|node| node.get("id"))
        .and_then(Json::as_str)
    {
        return Ok(existing.to_owned());
    }
    let content_id = issue_node
        .and_then(|n| n.get("id"))
        .and_then(Json::as_str)
        .ok_or_else(|| format!("could not attach #{} to project", cx.item))?;
    let add_mutation = r"mutation($projectId:ID!,$contentId:ID!){addProjectV2ItemById(input:{projectId:$projectId,contentId:$contentId}){item{id}}}";
    let add_payload = json!({
        "query": add_mutation,
        "variables": { "projectId": project_id, "contentId": content_id }
    })
    .to_string();
    let added = cx
        .client
        .request(Method::Post, "/graphql", Some(add_payload))
        .await
        .map_err(|err| err.to_string())?;
    let added_json: Json = serde_json::from_str(&added.body).map_err(|err| err.to_string())?;
    added_json
        .pointer("/data/addProjectV2ItemById/item/id")
        .and_then(Json::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("could not attach #{} to project", cx.item))
}

fn encode_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(char::from(byte));
            }
            _ => {
                let hex = b"0123456789ABCDEF";
                encoded.push('%');
                encoded.push(char::from(hex[(byte >> 4) as usize]));
                encoded.push(char::from(hex[(byte & 0x0f) as usize]));
            }
        }
    }
    encoded
}

/// Reads `coordination.project` from `_factory.md` if declared.
#[must_use]
pub(crate) fn project_target(found: &Discovered) -> Option<ProjectTarget> {
    let file = found.files.iter().find(|file| {
        std::path::Path::new(&file.path)
            .file_name()
            .and_then(|n| n.to_str())
            == Some(FACTORY_FILE)
    })?;
    let split = frontmatter::split(&file.text).ok()?;
    let entries = parse_entries(split.frontmatter).ok()?;
    let coordination = entries
        .iter()
        .find(|entry| entry.key.value == "coordination")
        .and_then(|entry| match &entry.value.value {
            Node::Map(inner) => Some(inner.as_slice()),
            _ => None,
        })?;
    let project = coordination
        .iter()
        .find(|entry| entry.key.value == "project")
        .and_then(|entry| match &entry.value.value {
            Node::Map(inner) => Some(inner.as_slice()),
            _ => None,
        })?;
    let owner = project
        .iter()
        .find(|entry| entry.key.value == "owner")
        .and_then(|entry| match &entry.value.value {
            Node::Text(text) => Some(text.clone()),
            _ => None,
        })?;
    let number = project
        .iter()
        .find(|entry| entry.key.value == "number")
        .and_then(|entry| match &entry.value.value {
            Node::Other(Json::Number(num)) => num.as_u64(),
            _ => None,
        })?;
    Some(ProjectTarget { owner, number })
}

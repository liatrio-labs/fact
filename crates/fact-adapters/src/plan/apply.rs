//! Apply: make GitHub match a plan, one idempotent step at a time
//! (`docs/specs/0005-state-and-reconcile.md`, "Apply and idempotency").
//!
//! Every step is written as "make this address match this value", never as "create". A step
//! that finds its work already done succeeds, so running apply again after any interruption
//! finishes the job. After each step the inventory is updated and the journal records the
//! step, so the next apply can say what happened.

use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt::Write as _;

use super::address::Address;
use super::engine::{
    Action, Change, Desired, FieldChange, InventoryEntry, Ownership, digest as digest_of,
};
use super::inventory::{self, InventoryError, Journal, Stamp, Stored};
use super::labels::{self, MARKER};
use crate::github::{GitHubClient, GitHubError};
use crate::http::{BoxFuture, Method};

/// Why a step stopped the apply.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    /// GitHub refused or did not answer.
    #[error(transparent)]
    GitHub(#[from] GitHubError),
    /// The inventory could not be read or written.
    #[error(transparent)]
    Inventory(#[from] InventoryError),
    /// A label exists with this name, and fact did not create it.
    #[error("label `{0}` exists and fact did not create it")]
    NotOwned(String),
    /// Another system refused or did not answer.
    #[error("{system}: {message}")]
    Remote {
        /// The system, for example `Claude Managed Agents`.
        system: &'static str,
        /// What it said, without any credential.
        message: String,
    },
    /// A step needs a field that the plan does not carry.
    #[error("the plan has no `{field}` for {address}")]
    Incomplete {
        /// The address.
        address: String,
        /// The field.
        field: &'static str,
    },
}

/// What one step did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The step ran.
    Done(String),
    /// The step was left out, and why.
    Skipped(String),
    /// The step cannot run until something else changes.
    Blocked(String),
}

/// A change that apply may run, with what it needs.
#[derive(Debug, Clone)]
pub struct Step {
    /// What the plan says.
    pub change: Change,
    /// What the files want, when the change is about something they want.
    pub want: Option<Desired>,
    /// True when a person agreed to take over a thing that fact did not create.
    pub adopt: bool,
    /// The system's id for the thing, when the plan read it. It goes in the inventory when the
    /// step does not write the thing and so does not learn the id from the answer.
    pub id: Option<String>,
}

/// Who applies, and to what.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    /// The repository owner.
    pub owner: &'a str,
    /// The repository name.
    pub repo: &'a str,
    /// The factory name.
    pub factory: &'a str,
    /// The login of the person.
    pub by: &'a str,
    /// The id of this apply.
    pub apply_id: &'a str,
    /// The version of fact.
    pub fact_version: &'a str,
}

/// One finished step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepReport {
    /// What the step was about.
    pub address: Address,
    /// What it did.
    pub action: Action,
    /// How it went.
    pub outcome: Outcome,
}

/// What an [`Executor`] did for a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Executed {
    /// What happened, for the report.
    pub note: String,
    /// The system's id for the thing, for the inventory.
    pub id: Option<String>,
}

/// Carries out the steps for resources that are not labels, such as the resources of another
/// system. Apply keeps the journal and the inventory for them as it does for labels.
pub trait Executor: Sync {
    /// The work for `step`, or `None` when the step is not about one of its resources.
    fn carry_out<'a>(
        &'a self,
        step: &'a Step,
        known: Option<&'a InventoryEntry>,
    ) -> Option<BoxFuture<'a, Result<Executed, ApplyError>>>;
}

struct LabelsOnly;

impl Executor for LabelsOnly {
    fn carry_out<'a>(
        &'a self,
        _: &'a Step,
        _: Option<&'a InventoryEntry>,
    ) -> Option<BoxFuture<'a, Result<Executed, ApplyError>>> {
        None
    }
}

/// Runs the steps in order.
///
/// `entries` is the inventory the plan was made from, to tell who owns what. `now` gives an RFC
/// 3339 time. `report` is called after each step, so that a person sees progress. A step that
/// fails stops the apply and leaves the journal in the inventory.
///
/// # Errors
///
/// The first step that fails, and the reports of the steps before it.
pub async fn run(
    client: &GitHubClient,
    context: &Context<'_>,
    steps: &[Step],
    entries: &[InventoryEntry],
    now: &dyn Fn() -> String,
    report: &mut dyn FnMut(&StepReport),
) -> Result<Vec<StepReport>, (ApplyError, Vec<StepReport>)> {
    run_with(client, context, steps, entries, now, report, &LabelsOnly).await
}

/// As [`run`], with `executor` carrying out the steps that are not about labels.
///
/// # Errors
///
/// As [`run`].
pub async fn run_with(
    client: &GitHubClient,
    context: &Context<'_>,
    steps: &[Step],
    entries: &[InventoryEntry],
    now: &dyn Fn() -> String,
    report: &mut dyn FnMut(&StepReport),
    executor: &dyn Executor,
) -> Result<Vec<StepReport>, (ApplyError, Vec<StepReport>)> {
    let mut reports = report_left_out(steps, report);
    let runnable: Vec<&Step> = steps
        .iter()
        .filter(|step| {
            !matches!(step.change.action, Action::Blocked | Action::Manual)
                && (step.change.action != Action::Adopt || step.adopt)
        })
        .collect();
    if runnable.is_empty() {
        return match clear_journal(client, context, now).await {
            Ok(()) => Ok(reports),
            Err(error) => Err((error, reports)),
        };
    }

    let planned: Vec<String> = runnable
        .iter()
        .map(|step| step.change.address.to_string())
        .collect();
    let journal = Journal {
        apply_id: context.apply_id.to_owned(),
        started_at: now(),
        by: context.by.to_owned(),
        planned,
        done: Vec::new(),
    };
    let message = format!(
        "fact apply {} by {} (fact {})",
        context.apply_id, context.by, context.fact_version
    );
    let begin = |stored: &mut Stored| {
        stored.set_journal(Some(&journal));
        stamp(stored, context, &now());
    };
    if let Err(error) =
        inventory::update(client, context.owner, context.repo, &message, begin).await
    {
        return Err((error.into(), reports));
    }

    for step in runnable {
        let outcome = match carry_out(client, context, step, entries, executor).await {
            Ok(outcome) => outcome,
            Err(error) => return Err((error, reports)),
        };
        let address = step.change.address.clone();
        let entry = outcome.entry.clone();
        let record = |stored: &mut Stored| {
            match &entry {
                Some(entry) => stored.upsert(entry),
                None => {
                    stored.remove(&address);
                }
            }
            if let Some(mut open) = stored.journal()
                && open.apply_id == context.apply_id
            {
                let name = address.to_string();
                if !open.done.contains(&name) {
                    open.done.push(name);
                }
                stored.set_journal(Some(&open));
            }
            stamp(stored, context, &now());
        };
        if let Err(error) =
            inventory::update(client, context.owner, context.repo, &message, record).await
        {
            return Err((error.into(), reports));
        }
        let finished = StepReport {
            address: step.change.address.clone(),
            action: step.change.action,
            outcome: Outcome::Done(outcome.note),
        };
        report(&finished);
        reports.push(finished);
    }

    let finish = |stored: &mut Stored| {
        if stored
            .journal()
            .is_some_and(|open| open.apply_id == context.apply_id)
        {
            stored.set_journal(None);
        }
        stamp(stored, context, &now());
    };
    if let Err(error) =
        inventory::update(client, context.owner, context.repo, &message, finish).await
    {
        return Err((error.into(), reports));
    }
    Ok(reports)
}

/// Reports the steps that will not run, at the start, so that a person sees them first.
fn report_left_out(steps: &[Step], report: &mut dyn FnMut(&StepReport)) -> Vec<StepReport> {
    let mut reports = Vec::new();
    for step in steps {
        if let Some(outcome) = left_out(step) {
            let finished = StepReport {
                address: step.change.address.clone(),
                action: step.change.action,
                outcome,
            };
            report(&finished);
            reports.push(finished);
        }
    }
    reports
}

/// Removes the journal that an apply left, when there is one and nothing is left to do. Without
/// it the next apply would report a stop that no longer matters. Reads first, and writes only
/// when a journal is there.
///
/// # Errors
///
/// A GitHub or inventory error.
pub async fn clear_journal(
    client: &GitHubClient,
    context: &Context<'_>,
    now: &dyn Fn() -> String,
) -> Result<(), ApplyError> {
    let Some(head) = inventory::read_head(client, context.owner, context.repo).await? else {
        return Ok(());
    };
    if Stored::from_text(&head.text)?.journal().is_none() {
        return Ok(());
    }
    let message = format!(
        "fact apply {} by {} (fact {})",
        context.apply_id, context.by, context.fact_version
    );
    let clear = |stored: &mut Stored| {
        stored.set_journal(None);
        stamp(stored, context, &now());
    };
    inventory::update(client, context.owner, context.repo, &message, clear).await?;
    Ok(())
}

fn stamp(stored: &mut Stored, context: &Context<'_>, at: &str) {
    stored.stamp(Stamp {
        factory: context.factory,
        at,
        by: context.by,
        fact_version: context.fact_version,
    });
}

fn left_out(step: &Step) -> Option<Outcome> {
    match step.change.action {
        Action::Blocked => Some(Outcome::Blocked(
            step.change
                .help
                .first()
                .cloned()
                .unwrap_or_else(|| "something stops it".to_owned()),
        )),
        Action::Manual => Some(Outcome::Skipped("a person has to do this".to_owned())),
        Action::Adopt if !step.adopt => Some(Outcome::Skipped(format!(
            "not adopted; pass --adopt {}",
            step.change.address.short()
        ))),
        _ => None,
    }
}

/// What a step did to the world, and what the inventory says afterwards.
struct Done {
    note: String,
    /// The entry to write, or `None` to remove the entry of the address.
    entry: Option<InventoryEntry>,
}

async fn carry_out(
    client: &GitHubClient,
    context: &Context<'_>,
    step: &Step,
    entries: &[InventoryEntry],
    executor: &dyn Executor,
) -> Result<Done, ApplyError> {
    let change = &step.change;
    let key = change.address.key();
    let known = entries.iter().find(|entry| entry.address.key() == key);
    let digest = step.want.as_ref().map(|want| digest_of(&want.fields));
    let entry = |ownership: Ownership, id: Option<String>| InventoryEntry {
        address: change.address.clone(),
        ownership,
        id: id
            .or_else(|| step.id.clone())
            .or_else(|| known.and_then(|known| known.id.clone())),
        digest: digest.clone(),
    };
    if let Some(work) = executor.carry_out(step, known) {
        let done = work.await?;
        let entry = match change.action {
            Action::Delete | Action::Release => None,
            Action::Adopt => Some(entry(Ownership::Adopted, done.id)),
            Action::Update | Action::Blocked | Action::Manual => Some(entry(
                known.map_or(Ownership::Owned, |known| known.ownership),
                done.id,
            )),
            Action::Create | Action::Reclaim => Some(entry(Ownership::Owned, done.id)),
        };
        return Ok(Done {
            note: done.note,
            entry,
        });
    }
    match change.action {
        Action::Create => {
            let (label, note) = create(client, context, change).await?;
            Ok(Done {
                note,
                entry: Some(entry(Ownership::Owned, label.node_id)),
            })
        }
        Action::Update => {
            let ownership = known.map_or(Ownership::Owned, |known| known.ownership);
            let label = update(client, context, change).await?;
            Ok(Done {
                note: describe_fields(&change.fields),
                entry: Some(entry(ownership, label.and_then(|label| label.node_id))),
            })
        }
        Action::Adopt => {
            let label = update(client, context, change).await?;
            Ok(Done {
                note: "marker added".to_owned(),
                entry: Some(entry(
                    Ownership::Adopted,
                    label.and_then(|label| label.node_id),
                )),
            })
        }
        Action::Reclaim => {
            let label = update(client, context, change).await?;
            Ok(Done {
                note: "recorded in the inventory".to_owned(),
                entry: Some(entry(
                    Ownership::Owned,
                    label.and_then(|label| label.node_id),
                )),
            })
        }
        Action::Delete => {
            delete(client, context, change.address.name()).await?;
            Ok(Done {
                note: "removed".to_owned(),
                entry: None,
            })
        }
        Action::Release => {
            unmark(client, context, change.address.name()).await?;
            Ok(Done {
                note: "stays on GitHub without fact's marker".to_owned(),
                entry: None,
            })
        }
        Action::Blocked | Action::Manual => Ok(Done {
            note: String::new(),
            entry: known.cloned(),
        }),
    }
}

fn describe_fields(fields: &[FieldChange]) -> String {
    let names: Vec<&str> = fields.iter().map(|field| field.path.as_str()).collect();
    if names.is_empty() {
        "already as wanted".to_owned()
    } else {
        names.join(", ")
    }
}

/// A label as GitHub returns it after a write.
#[derive(Debug, Deserialize)]
struct Written {
    #[serde(default)]
    node_id: Option<String>,
}

fn after<'a>(change: &'a Change, field: &str) -> Option<&'a str> {
    change
        .fields
        .iter()
        .find(|candidate| candidate.path == field)
        .and_then(|candidate| candidate.after.as_deref())
}

/// A name as one segment of a path: every byte that is not unreserved is percent-encoded.
fn segment(name: &str) -> String {
    let mut out = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn written(body: &str) -> Written {
    serde_json::from_str(body).unwrap_or(Written { node_id: None })
}

async fn create(
    client: &GitHubClient,
    context: &Context<'_>,
    change: &Change,
) -> Result<(Written, String), ApplyError> {
    let name = change.address.name();
    let mut body = json!({ "name": name });
    for field in ["color", "description"] {
        if let Some(value) = after(change, field) {
            body[field] = Value::String(value.to_owned());
        }
    }
    let path = format!("/repos/{}/{}/labels", context.owner, context.repo);
    match client
        .request(Method::Post, &path, Some(body.to_string()))
        .await
    {
        Ok(response) => Ok((written(&response.body), "created".to_owned())),
        Err(error) if error.status() == Some(422) => {
            let existing = read_label(client, context, name).await?;
            if !is_marked(&existing) {
                return Err(ApplyError::NotOwned(name.to_owned()));
            }
            let response = client
                .request(
                    Method::Patch,
                    &format!("{path}/{}", segment(name)),
                    Some(without_name(&body).to_string()),
                )
                .await?;
            Ok((
                written(&response.body),
                "already existed; made to match".to_owned(),
            ))
        }
        Err(error) => Err(error.into()),
    }
}

fn without_name(body: &Value) -> Value {
    let mut copy = body.clone();
    if let Some(object) = copy.as_object_mut() {
        object.remove("name");
    }
    copy
}

fn is_marked(label: &labels::Label) -> bool {
    label
        .description
        .as_deref()
        .is_some_and(|description| description.trim_end().ends_with(MARKER))
}

async fn read_label(
    client: &GitHubClient,
    context: &Context<'_>,
    name: &str,
) -> Result<labels::Label, ApplyError> {
    Ok(client
        .get_json(&format!(
            "/repos/{}/{}/labels/{}",
            context.owner,
            context.repo,
            segment(name)
        ))
        .await?)
}

/// Sets the fields of an existing label. With no fields to set it writes nothing, so a
/// `reclaim` of a label that already matches costs no request.
async fn update(
    client: &GitHubClient,
    context: &Context<'_>,
    change: &Change,
) -> Result<Option<Written>, ApplyError> {
    let mut body = serde_json::Map::new();
    for field in ["color", "description"] {
        if let Some(value) = after(change, field) {
            body.insert(field.to_owned(), Value::String(value.to_owned()));
        }
    }
    if body.is_empty() {
        return Ok(None);
    }
    let name = change.address.name();
    let path = format!(
        "/repos/{}/{}/labels/{}",
        context.owner,
        context.repo,
        segment(name)
    );
    match client
        .request(
            Method::Patch,
            &path,
            Some(Value::Object(body.clone()).to_string()),
        )
        .await
    {
        Ok(response) => Ok(Some(written(&response.body))),
        Err(error) if error.status() == Some(404) && change.action == Action::Update => {
            let mut full = body;
            full.insert("name".to_owned(), Value::String(name.to_owned()));
            let response = client
                .request(
                    Method::Post,
                    &format!("/repos/{}/{}/labels", context.owner, context.repo),
                    Some(Value::Object(full).to_string()),
                )
                .await?;
            Ok(Some(written(&response.body)))
        }
        Err(error) => Err(error.into()),
    }
}

/// Takes fact's marker off a label it is letting go of, so that a later plan does not mistake the
/// label for one fact created and delete it. A label that is gone or already unmarked needs nothing.
async fn unmark(
    client: &GitHubClient,
    context: &Context<'_>,
    name: &str,
) -> Result<(), ApplyError> {
    let label = match read_label(client, context, name).await {
        Ok(label) => label,
        Err(ApplyError::GitHub(error)) if error.status() == Some(404) => return Ok(()),
        Err(error) => return Err(error),
    };
    if !is_marked(&label) {
        return Ok(());
    }
    let description = label.description.as_deref().unwrap_or_default().trim_end();
    let kept = description
        .strip_suffix(MARKER)
        .unwrap_or(description)
        .trim_end();
    let path = format!(
        "/repos/{}/{}/labels/{}",
        context.owner,
        context.repo,
        segment(name)
    );
    let body = json!({ "description": kept });
    client
        .request(Method::Patch, &path, Some(body.to_string()))
        .await?;
    Ok(())
}

async fn delete(
    client: &GitHubClient,
    context: &Context<'_>,
    name: &str,
) -> Result<(), ApplyError> {
    let path = format!(
        "/repos/{}/{}/labels/{}",
        context.owner,
        context.repo,
        segment(name)
    );
    match client.request(Method::Delete, &path, None).await {
        Ok(_) => Ok(()),
        Err(error) if error.status() == Some(404) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

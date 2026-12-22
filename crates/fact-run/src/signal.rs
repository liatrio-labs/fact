//! Signals: what to do about one event on one task (`docs/specs/0002-agent-files.md`, "Approvals"
//! and the `command` trigger; `docs/specs/0005-state-and-reconcile.md`).
//!
//! [`decide`] is a pure function of the task record, the event, and the facts the caller read:
//! who the person is, what they may do, and what the stage's gate is. It returns the record to
//! write and the replies to post. The signal job (`fact run signal`) reads the facts and applies
//! the decision; nothing here talks to a project tool.

use std::fmt;

use crate::guard::Touch;
use crate::limits::Seconds;
use crate::phase::Phase;
use crate::record::{Approval, Pause, TaskRecord};
use crate::status::{Status, TaskEvent, next_status};
use crate::time::format_utc;

/// What a person may do in the project tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Permission {
    None,
    Read,
    Write,
    Maintain,
    Admin,
}

impl Permission {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Permission::None => "none",
            Permission::Read => "read",
            Permission::Write => "write",
            Permission::Maintain => "maintain",
            Permission::Admin => "admin",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Permission> {
        [
            Permission::None,
            Permission::Read,
            Permission::Write,
            Permission::Maintain,
            Permission::Admin,
        ]
        .into_iter()
        .find(|permission| permission.as_str() == text)
    }
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A command in a comment: `/fact approve`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Approve,
    Reject,
    Retry,
    Pause,
    Resume,
    Cancel,
    /// Any other word. A stage may be triggered by `{ command: "/fact <word>" }`.
    Other(String),
}

impl Command {
    /// The first `/fact <word>` at the start of a line. Case matters; the word is letters,
    /// digits, `-` and `_`.
    #[must_use]
    pub fn parse(body: &str) -> Option<Command> {
        body.lines().find_map(|line| {
            let rest = line.trim_start().strip_prefix("/fact")?;
            let rest = rest.strip_prefix(char::is_whitespace)?;
            let word: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            Some(match word.as_str() {
                "" => return None,
                "approve" => Command::Approve,
                "reject" => Command::Reject,
                "retry" => Command::Retry,
                "pause" => Command::Pause,
                "resume" => Command::Resume,
                "cancel" => Command::Cancel,
                _ => Command::Other(word),
            })
        })
    }
}

/// What counts as approval at a gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitFor {
    Command,
    Signal { approve: String, reject: String },
    PrApproval,
    PrMerged,
}

/// An approval gate that a task waits at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gate {
    pub wait_for: WaitFor,
    pub min_role: Permission,
}

/// Someone who acted, with what the caller found out about them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub login: String,
    pub permission: Permission,
    /// Whether the gate's `approvers` list allows them. True when the gate has no list.
    pub approver: bool,
}

/// A reviewer's verdict on a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Review {
    Approved,
    ChangesRequested,
    Other,
}

/// An event on a task, in the factory's terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    /// The intake label was applied by `by`.
    Intake {
        by: Person,
    },
    /// A comment. `trusted` is the adapter's comment filter.
    Comment {
        by: Person,
        trusted: bool,
        body: String,
    },
    /// A label named by a gate's `signal` settings was applied.
    Label {
        by: Person,
        label: String,
    },
    /// The stage marker changed. `factory` is true when the factory identity changed it.
    Marker {
        by: Person,
        factory: bool,
        stage: Option<String>,
    },
    /// A pull request of the task changes the factory: what its diff touches.
    Guard {
        touch: Touch,
    },
    /// A person named the repository of a task that waits for one.
    Target {
        by: Person,
        repository: String,
    },
    /// The Cursor automation of the stage left a result comment on the task.
    AutomationResult,
    PrMerged,
    PrClosed,
    PrReview {
        by: Person,
        review: Review,
    },
}

/// Which repository a new task works on, in the factory repository layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target<'a> {
    /// The factory works on its home repository alone.
    Home,
    /// The task's repository, chosen or implied by a single target, as `owner/name`.
    One(&'a str),
    /// The factory has several targets and the task names none. The strings are what the person
    /// can do to name one, in the project tool's words, for example the label `fact:repo:api`.
    Missing(&'a [String]),
}

/// What the caller knows about the factory and the task's stage.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    pub factory: &'a str,
    pub item: &'a str,
    pub intake_stage: &'a str,
    /// Every stage, for telling a manual move from noise.
    pub stages: &'a [&'a str],
    /// `max-items-in-flight` is reached: a new task waits.
    pub queue_intake: bool,
    /// The gate the task waits at, when it waits at one.
    pub gate: Option<&'a Gate>,
    /// Whether an agent file is triggered by `rejected`.
    pub rejected_routes: bool,
    /// Whether an agent file is triggered by `changes-requested`.
    pub changes_routes: bool,
    pub now: Seconds,
    /// Where a task that starts now works.
    pub target: Target<'a>,
    /// The stages that a command starts, as pairs of the word (`triage` for `/fact triage`) and the
    /// stage id.
    pub starts: &'a [(&'a str, &'a str)],
}

/// What to do about an event.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Decision {
    /// The record to write, when it changed.
    pub record: Option<TaskRecord>,
    /// Comments to post on the task.
    pub replies: Vec<String>,
    /// The stage's job must run again from the recorded phase.
    pub retrigger: bool,
    /// The marker must be put back to what the record says.
    pub revert_marker: bool,
    /// A comment to post on the pull request that caused the decision.
    pub pull_reply: Option<String>,
    /// A command that a stage trigger may name.
    pub command: Option<String>,
    /// Why nothing changed, for the log.
    pub ignored: Option<String>,
}

impl Decision {
    fn ignore(why: impl Into<String>) -> Decision {
        Decision {
            ignored: Some(why.into()),
            ..Decision::default()
        }
    }

    fn refuse(why: impl Into<String>) -> Decision {
        let why = why.into();
        Decision {
            replies: vec![why.clone()],
            ignored: Some(why),
            ..Decision::default()
        }
    }

    fn change(record: TaskRecord, retrigger: bool) -> Decision {
        Decision {
            record: Some(record),
            retrigger,
            ..Decision::default()
        }
    }
}

/// Decides what to do about `incoming` for a task with `record` (`None` before intake).
#[must_use]
pub fn decide(record: Option<&TaskRecord>, incoming: &Incoming, cx: &Context<'_>) -> Decision {
    match (record, incoming) {
        (None, Incoming::Intake { by }) => intake(by, cx),
        (Some(_), Incoming::Intake { .. }) => {
            Decision::ignore("the task is already in the factory")
        }
        (None, _) => Decision::ignore("the task is not in the factory"),
        (Some(record), _) if record.status.is_terminal() => {
            Decision::ignore(format!("the task is {}", record.status))
        }
        (Some(record), Incoming::Target { by, repository }) => {
            on_target(record, by, repository, cx)
        }
        (Some(record), Incoming::Comment { by, trusted, body }) => {
            comment(record, by, *trusted, body, cx)
        }
        (Some(record), Incoming::Label { by, label }) => on_label(record, by, label, cx),
        (Some(record), Incoming::Marker { by, factory, stage }) => {
            marker(record, by, *factory, stage.as_deref(), cx)
        }
        (Some(record), Incoming::AutomationResult) => automation_result(record),
        (Some(record), Incoming::PrMerged) => pull_request(record, cx, true),
        (Some(record), Incoming::PrClosed) => pull_request(record, cx, false),
        (Some(record), Incoming::Guard { touch }) => guard(record, touch, cx),
        (Some(record), Incoming::PrReview { by, review }) => on_review(record, by, *review, cx),
    }
}

fn intake(by: &Person, cx: &Context<'_>) -> Decision {
    if by.permission < Permission::Write {
        return Decision::refuse(format!(
            "@{} needs write access to start the factory on a task; the label was ignored.",
            by.login
        ));
    }
    let Ok(status) = next_status(
        None,
        TaskEvent::Intake {
            at_capacity: cx.queue_intake,
        },
    ) else {
        return Decision::ignore("intake is not legal");
    };
    let mut record = TaskRecord::new(cx.factory, cx.item, cx.intake_stage);
    record.status = status;
    record.log(&format_utc(cx.now), "intake", &by.login);
    match cx.target {
        Target::Home => {}
        Target::One(repository) => record.target = Some(repository.to_owned()),
        Target::Missing(choices) => {
            record.status = Status::Waiting;
            let mut decision = Decision::change(record, false);
            decision.replies.push(format!(
                "This factory works on several repositories. Say which one this task is for by adding one of these labels: {}. The task waits until you do.",
                choices
                    .iter()
                    .map(|choice| format!("`{choice}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            return decision;
        }
    }
    let mut decision = Decision::change(record, status == Status::Running);
    if status == Status::Queued {
        decision.replies.push(
            "The factory is at its limit of tasks in flight. This task is queued and starts when there is room.".to_owned(),
        );
    }
    decision
}

/// A task that waits for its repository gets it, and starts.
fn on_target(record: &TaskRecord, by: &Person, repository: &str, cx: &Context<'_>) -> Decision {
    if record.target.is_some() {
        return Decision::ignore("the task already has a repository");
    }
    if record.status != Status::Waiting || record.phase.is_some() || record.pause.is_some() {
        return Decision::ignore("the task is not waiting for a repository");
    }
    if by.permission < Permission::Write {
        return Decision::refuse(format!(
            "@{} needs write access to choose the repository of a task; the label was ignored.",
            by.login
        ));
    }
    let Ok(status) = next_status(
        None,
        TaskEvent::Intake {
            at_capacity: cx.queue_intake,
        },
    ) else {
        return Decision::ignore("intake is not legal");
    };
    let mut next = record.clone();
    next.status = status;
    next.target = Some(repository.to_owned());
    next.log(&format_utc(cx.now), "target", &by.login);
    let mut decision = Decision::change(next, status == Status::Running);
    if status == Status::Queued {
        decision.replies.push(
            "The factory is at its limit of tasks in flight. This task is queued and starts when there is room.".to_owned(),
        );
    }
    decision
}

fn comment(
    record: &TaskRecord,
    by: &Person,
    trusted: bool,
    body: &str,
    cx: &Context<'_>,
) -> Decision {
    let Some(command) = Command::parse(body) else {
        return reply_to_needs_info(record, by, trusted, cx);
    };
    if !trusted {
        return Decision::ignore("the comment is not from someone the factory trusts");
    }
    match command {
        Command::Approve => decide_gate(record, by, cx, GateMove::Approve, |wait| {
            matches!(wait, WaitFor::Command)
        }),
        Command::Reject => decide_gate(record, by, cx, GateMove::Reject, |wait| {
            matches!(wait, WaitFor::Command)
        }),
        Command::Retry => retry(record, by, cx),
        Command::Cancel => move_task(record, by, cx, TaskEvent::Cancel, "cancel"),
        Command::Pause => pause(record, by, cx),
        Command::Resume => resume(record, by, cx),
        Command::Other(word) => start_by_command(record, by, cx, word),
    }
}

/// `/fact <word>` for a stage that `{ command: "/fact <word>" }` triggers. The word is a decision of
/// the gate that the task waits at after its stage: the person must be able to approve it, and
/// the task moves to the named stage instead of the stages that its outcome triggers. With no
/// such gate there is no one to say that the stage is finished, so nothing moves.
fn start_by_command(record: &TaskRecord, by: &Person, cx: &Context<'_>, word: String) -> Decision {
    let Some(&(_, stage)) = cx.starts.iter().find(|(known, _)| *known == word) else {
        return Decision {
            command: Some(word),
            ..Decision::default()
        };
    };
    if record.phase != Some(Phase::ApprovalAfter) {
        return Decision::ignore(format!(
            "`/fact {word}` starts `{stage}` only for a task that waits at the approval after its stage"
        ));
    }
    let mut decision = decide_gate(record, by, cx, GateMove::Approve, |wait| {
        matches!(wait, WaitFor::Command)
    });
    let Some(mut next) = decision.record.take() else {
        decision.command = Some(word);
        return decision;
    };
    let Some(attempt) = record.next_attempt_for(stage) else {
        return Decision::refuse("the requested stage has no attempt numbers left");
    };
    stage.clone_into(&mut next.stage);
    next.attempt = attempt;
    next.phase = None;
    next.log(
        &format_utc(cx.now),
        "command",
        &format!("{} /fact {word}", by.login),
    );
    decision.record = Some(next);
    decision.command = Some(word);
    decision
}

fn reply_to_needs_info(
    record: &TaskRecord,
    by: &Person,
    trusted: bool,
    cx: &Context<'_>,
) -> Decision {
    if !trusted || record.status != Status::Waiting || record.phase != Some(Phase::Agent) {
        return Decision::ignore("the comment is not a command or a reply the task waits for");
    }
    let mut next = record.clone();
    next.status = Status::Running;
    next.log(&format_utc(cx.now), "reply", &by.login);
    Decision::change(next, true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GateMove {
    Approve,
    Reject,
}

fn decide_gate(
    record: &TaskRecord,
    by: &Person,
    cx: &Context<'_>,
    movement: GateMove,
    allowed: impl Fn(&WaitFor) -> bool,
) -> Decision {
    let Some(phase) = waiting_phase(record) else {
        return Decision::ignore("the task is not waiting at an approval gate");
    };
    let Some(gate) = cx.gate else {
        return Decision::ignore("the stage has no approval gate");
    };
    if !allowed(&gate.wait_for) {
        return Decision::refuse(format!(
            "This gate does not take that: it waits for {}.",
            describe(&gate.wait_for)
        ));
    }
    if by.permission < gate.min_role {
        return Decision::refuse(format!(
            "@{} cannot decide this gate: it needs {} access, and they have {}.",
            by.login, gate.min_role, by.permission
        ));
    }
    if !by.approver {
        return Decision::refuse(format!(
            "@{} is not one of the approvers of this gate.",
            by.login
        ));
    }
    apply_gate(record, phase, movement, &by.login, cx)
}

fn describe(wait: &WaitFor) -> &'static str {
    match wait {
        WaitFor::Command => "a `/fact approve` or `/fact reject` comment",
        WaitFor::Signal { .. } => "a label",
        WaitFor::PrApproval => "a review of the pull request",
        WaitFor::PrMerged => "the pull request to be merged or closed",
    }
}

fn waiting_phase(record: &TaskRecord) -> Option<Phase> {
    match (record.status, record.phase) {
        (Status::Waiting, Some(phase @ (Phase::ApprovalBefore | Phase::ApprovalAfter))) => {
            Some(phase)
        }
        _ => None,
    }
}

fn apply_gate(
    record: &TaskRecord,
    phase: Phase,
    movement: GateMove,
    by: &str,
    cx: &Context<'_>,
) -> Decision {
    let at = format_utc(cx.now);
    let mut next = record.clone();
    match movement {
        GateMove::Approve => {
            let approval = Approval {
                by: by.to_owned(),
                at: at.clone(),
            };
            let stage = next.current_mut();
            if phase == Phase::ApprovalBefore {
                stage.approval_before = Some(approval);
            } else {
                stage.approval_after = Some(approval);
            }
            let Ok(status) = next_status(Some(record.status), TaskEvent::Approved) else {
                return Decision::ignore("approval is not legal");
            };
            next.status = status;
            next.log(&at, "approved", by);
            Decision::change(next, true)
        }
        GateMove::Reject => {
            next.current_mut().outcome = Some("rejected".to_owned());
            let event = TaskEvent::Rejected {
                triggers_file: cx.rejected_routes,
            };
            let Ok(status) = next_status(Some(record.status), event) else {
                return Decision::ignore("rejection is not legal");
            };
            next.status = status;
            next.log(&at, "rejected", by);
            Decision::change(next, cx.rejected_routes)
        }
    }
}

fn on_label(record: &TaskRecord, by: &Person, label: &str, cx: &Context<'_>) -> Decision {
    let Some(Gate {
        wait_for: WaitFor::Signal { approve, reject },
        ..
    }) = cx.gate
    else {
        return Decision::ignore("no gate waits for a label");
    };
    let movement = if label == approve {
        GateMove::Approve
    } else if label == reject {
        GateMove::Reject
    } else {
        return Decision::ignore("the label is not one the gate watches");
    };
    decide_gate(record, by, cx, movement, |wait| {
        matches!(wait, WaitFor::Signal { .. })
    })
}

fn pull_request(record: &TaskRecord, cx: &Context<'_>, merged: bool) -> Decision {
    let Some(phase) = waiting_phase(record) else {
        return Decision::ignore("the task is not waiting at an approval gate");
    };
    if !matches!(cx.gate.map(|gate| &gate.wait_for), Some(WaitFor::PrMerged)) {
        return Decision::ignore("no gate waits for the pull request to be merged");
    }
    let movement = if merged {
        GateMove::Approve
    } else {
        GateMove::Reject
    };
    apply_gate(record, phase, movement, "pull request", cx)
}

fn on_review(record: &TaskRecord, by: &Person, verdict: Review, cx: &Context<'_>) -> Decision {
    let Some(phase) = waiting_phase(record) else {
        return Decision::ignore("the task is not waiting at an approval gate");
    };
    let Some(gate) = cx.gate.filter(|gate| gate.wait_for == WaitFor::PrApproval) else {
        return Decision::ignore("no gate waits for a review");
    };
    if by.permission < gate.min_role || !by.approver {
        return Decision::refuse(format!(
            "@{} is not allowed to decide this gate by review.",
            by.login
        ));
    }
    match verdict {
        Review::Approved => apply_gate(record, phase, GateMove::Approve, &by.login, cx),
        Review::ChangesRequested => changes_requested(record, by, cx),
        Review::Other => Decision::ignore("a comment-only review does not decide the gate"),
    }
}

fn changes_requested(record: &TaskRecord, by: &Person, cx: &Context<'_>) -> Decision {
    let at = format_utc(cx.now);
    let mut next = record.clone();
    next.current_mut().outcome = Some("changes-requested".to_owned());
    let event = if cx.changes_routes {
        TaskEvent::Completed {
            triggers_file: true,
        }
    } else {
        TaskEvent::Failed
    };
    let Ok(status) = next_status(Some(record.status), event) else {
        return Decision::ignore("changes requested is not legal");
    };
    next.status = status;
    next.log(
        &at,
        if cx.changes_routes {
            "changes-requested"
        } else {
            "unhandled-changes"
        },
        &by.login,
    );
    Decision::change(next, cx.changes_routes)
}

fn retry(record: &TaskRecord, by: &Person, cx: &Context<'_>) -> Decision {
    let Ok(status) = next_status(Some(record.status), TaskEvent::Retry) else {
        return Decision::ignore("only a failed task can be retried");
    };
    let mut next = record.clone();
    next.status = status;
    next.phase = None;
    let Some(attempt) = record.attempt.checked_add(1) else {
        return Decision::refuse("the stage has no attempt numbers left");
    };
    next.attempt = attempt;
    next.current_mut().outcome = None;
    next.log(&format_utc(cx.now), "retry", &by.login);
    Decision::change(next, true)
}

fn move_task(
    record: &TaskRecord,
    by: &Person,
    cx: &Context<'_>,
    event: TaskEvent,
    name: &str,
) -> Decision {
    let Ok(status) = next_status(Some(record.status), event) else {
        return Decision::ignore(format!(
            "`/fact {name}` is not legal while the task is {}",
            record.status
        ));
    };
    let mut next = record.clone();
    next.status = status;
    next.log(&format_utc(cx.now), name, &by.login);
    Decision::change(next, false)
}

fn pause(record: &TaskRecord, by: &Person, cx: &Context<'_>) -> Decision {
    let mut decision = move_task(record, by, cx, TaskEvent::Pause, "pause");
    if let Some(next) = decision.record.as_mut() {
        next.pause = Some(Pause {
            reason: format!("paused by @{}", by.login),
            resume_role: Permission::Write.to_string(),
        });
    }
    decision
}

/// A diff that changes the factory stops a task that is running or waiting. A task that is
/// already paused, or has ended, stays as it is.
fn guard(record: &TaskRecord, touch: &Touch, cx: &Context<'_>) -> Decision {
    if touch.is_empty() {
        return Decision::ignore("the change leaves the factory alone");
    }
    let factory = Person {
        login: String::new(),
        permission: Permission::Admin,
        approver: false,
    };
    let mut decision = move_task(
        record,
        &factory,
        cx,
        TaskEvent::Pause,
        "pause (factory change)",
    );
    if let Some(next) = decision.record.as_mut() {
        next.pause = Some(touch.pause());
        let message = touch.message();
        decision.replies.push(message.clone());
        decision.pull_reply = Some(message);
    }
    decision
}

fn resume(record: &TaskRecord, by: &Person, cx: &Context<'_>) -> Decision {
    let needed = record
        .pause
        .as_ref()
        .and_then(|pause| Permission::parse(&pause.resume_role))
        .unwrap_or(Permission::Write);
    if record.status == Status::Paused && by.permission < needed {
        return Decision::refuse(format!(
            "@{} cannot resume this task: it needs {needed} access, and they have {}.",
            by.login, by.permission
        ));
    }
    let Ok(status) = next_status(Some(record.status), TaskEvent::Resume) else {
        return Decision::ignore("only a paused task can be resumed");
    };
    let mut next = record.clone();
    next.status = status;
    next.pause = None;
    next.log(&format_utc(cx.now), "resume", &by.login);
    Decision::change(next, true)
}

fn automation_result(record: &TaskRecord) -> Decision {
    if crate::automation::awaits_result(record) {
        Decision {
            retrigger: true,
            ..Decision::default()
        }
    } else {
        Decision::ignore("the task does not wait for an automation result")
    }
}

fn marker(
    record: &TaskRecord,
    by: &Person,
    factory: bool,
    stage: Option<&str>,
    cx: &Context<'_>,
) -> Decision {
    if factory {
        return Decision::ignore("the factory changed its own marker");
    }
    let moved = stage.filter(|shown| *shown != record.stage && cx.stages.contains(shown));
    match moved {
        Some(shown) if by.permission >= Permission::Write => {
            let Some(attempt) = record.next_attempt_for(shown) else {
                return Decision {
                    revert_marker: true,
                    ..Decision::refuse("the requested stage has no attempt numbers left")
                };
            };
            let mut next = record.clone();
            shown.clone_into(&mut next.stage);
            next.phase = None;
            next.status = Status::Running;
            next.attempt = attempt;
            next.log(&format_utc(cx.now), "manual_move", &by.login);
            // The person's label started the stage's job already.
            Decision::change(next, false)
        }
        Some(_) => Decision {
            revert_marker: true,
            replies: vec![format!(
                "@{} needs write access to move a task between stages; the marker was put back.",
                by.login
            )],
            ignored: Some("a marker change without permission".to_owned()),
            ..Decision::default()
        },
        None => Decision {
            revert_marker: true,
            ignored: Some("the marker disagrees with the record".to_owned()),
            ..Decision::default()
        },
    }
}

#[cfg(test)]
mod tests;

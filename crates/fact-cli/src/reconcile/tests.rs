//! `fact reconcile` end to end, against a stateful fake of GitHub and the records that the stage
//! runner will write.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use anstream::{AutoStream, ColorChoice};
use clap::Parser;
use fact_adapters::http::{Clock, HttpTransport};
use fact_adapters::{RunRef, RunStatus};
use fact_run::phase::Phase;
use fact_run::reconcile::{PollTarget, Polled};
use fact_run::time::format_utc;
use fact_run::{Status, TaskRecord};
use fact_testkit::github::FakeGitHub;
use serde_json::Value;

use super::poll::{AgentPoll, NoPoll};
use super::*;
use crate::cli::{Cli, Command};
use crate::testing::tasks::{at, plain_replies_on, record_on, repository, seed_task};
use crate::testing::{self, Env, factory_path};

const NOW: u64 = 1_796_172_012;

struct Outcome {
    code: u8,
    out: String,
    err: String,
}

#[derive(Debug)]
struct Ticking(AtomicU64);

impl Clock for Ticking {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(self.0.fetch_add(1, Ordering::Relaxed))
    }
}

/// Writes a record on a task after the first time reconcile reads its comments, like a signal
/// job that runs at the same moment.
#[derive(Debug)]
struct Racing {
    fake: FakeGitHub,
    number: u64,
    rival: TaskRecord,
    fired: std::sync::atomic::AtomicBool,
}

impl Racing {
    fn rewrite(&self) {
        let id = self.fake.issue_comments(self.number)[0].id;
        let body = fact_run::comment::render(
            &self.rival,
            &fact_run::comment::View {
                rows: &[],
                description: "",
                intent: "",
            },
        );
        let patch = fact_adapters::http::HttpRequest {
            method: fact_adapters::http::Method::Patch,
            url: format!("https://api.github.com/repos/acme/web/issues/comments/{id}"),
            headers: BTreeMap::new(),
            body: Some(serde_json::json!({ "body": body }).to_string()),
        };
        drop(self.fake.send(patch));
    }
}

impl HttpTransport for Racing {
    fn send(
        &self,
        request: fact_adapters::http::HttpRequest,
    ) -> fact_adapters::http::BoxFuture<
        '_,
        Result<fact_adapters::http::HttpResponse, fact_adapters::http::TransportError>,
    > {
        let reads = request.method == fact_adapters::http::Method::Get
            && request
                .url
                .contains(&format!("/issues/{}/comments", self.number));
        let answer = self.fake.send(request);
        if reads && !self.fired.swap(true, Ordering::SeqCst) {
            self.rewrite();
        }
        answer
    }
}

fn reconcile_with(fake: &FakeGitHub, global: &[&str], extra: &[&str], ticking: bool) -> Outcome {
    reconcile_polling(fake, &NoPoll, global, extra, ticking)
}

fn reconcile_polling<P: Poll>(
    fake: &FakeGitHub,
    poll: &P,
    global: &[&str],
    extra: &[&str],
    ticking: bool,
) -> Outcome {
    reconcile_over(Arc::new(fake.clone()), poll, global, extra, ticking)
}

fn reconcile_over<P: Poll>(
    transport: Arc<dyn HttpTransport>,
    poll: &P,
    global: &[&str],
    extra: &[&str],
    ticking: bool,
) -> Outcome {
    reconcile_factory("reconcile", transport, poll, global, extra, ticking)
}

fn reconcile_factory<P: Poll>(
    factory: &str,
    transport: Arc<dyn HttpTransport>,
    poll: &P,
    global: &[&str],
    extra: &[&str],
    ticking: bool,
) -> Outcome {
    let mut deps = testing::deps(true, Some(transport));
    deps.env = Arc::new(Env(BTreeMap::from([(
        "GH_TOKEN".to_owned(),
        testing::fake_token(),
    )])));
    if ticking {
        deps.clock = Arc::new(Ticking(AtomicU64::new(NOW)));
    }
    let directory = factory_path(factory);
    let mut args = vec!["fact", "--directory", &directory, "--repo", "acme/web"];
    args.extend_from_slice(global);
    args.push("reconcile");
    args.extend_from_slice(extra);
    let cli = Cli::try_parse_from(&args).expect("the command line parses");
    let Command::Reconcile(command) = &cli.command else {
        panic!("not a reconcile command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    let code = run_with_poll(command, &cli.global, &deps, poll, &mut output);
    let (out, err) = output.into_parts();
    Outcome {
        code,
        out: String::from_utf8(out.into_inner()).expect("stdout is text"),
        err: String::from_utf8(err.into_inner()).expect("stderr is text"),
    }
}

fn reconcile(fake: &FakeGitHub) -> Outcome {
    reconcile_with(fake, &[], &[], false)
}

fn ago(seconds: u64) -> String {
    format_utc(NOW - seconds)
}

fn task(fake: &FakeGitHub, number: u64, stage: &str, status: Status) -> TaskRecord {
    fake.put_issue(number, &format!("Task {number}"));
    let mut record = at(stage, status, Some(Phase::Agent));
    record.graph_digest = Some(crate::workflow::for_tests(std::path::Path::new(
        &factory_path("reconcile"),
    )));
    record.item = format!("acme/web#{number}");
    record.log(&ago(7200), "intake", "alice");
    record
}

fn seed(fake: &FakeGitHub, number: u64, record: &TaskRecord) {
    seed_task(fake, number, record);
}

fn running(fake: &FakeGitHub, number: u64) {
    let mut record = task(fake, number, "coder", Status::Running);
    record.current_mut().started_at = Some(ago(600));
    record.current_mut().deadline = Some(format_utc(NOW + 1800));
    seed(fake, number, &record);
}

fn queued(fake: &FakeGitHub, number: u64, ended_ago: Option<u64>) {
    let mut record = task(fake, number, "coder", Status::Queued);
    record.phase = None;
    if let Some(seconds) = ended_ago {
        record.current_mut().last_run_ended_at = Some(ago(seconds));
    }
    seed(fake, number, &record);
}

fn labels(fake: &FakeGitHub, number: u64) -> Vec<String> {
    fake.issue_labels(number).into_iter().collect()
}

fn writes(fake: &FakeGitHub) -> Vec<String> {
    fake.requests()
        .into_iter()
        .filter(|line| !line.starts_with("GET "))
        .collect()
}

#[test]
fn a_stage_past_its_deadline_fails_and_says_why() {
    let fake = repository();
    let mut record = task(&fake, 41, "coder", Status::Running);
    record.current_mut().started_at = Some(ago(3000));
    record.current_mut().deadline = Some(ago(60));
    seed(&fake, 41, &record);
    let done = reconcile(&fake);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(
        done.out,
        "  #41: timed-out, now failed at coder\n  Checked 1 tasks, changed 1.\n"
    );
    let record = record_on(&fake, 41).expect("a record");
    assert_eq!(record.status, Status::Failed);
    assert_eq!(record.events.last().map(|e| e.1.as_str()), Some("timeout"));
    assert_eq!(labels(&fake, 41), ["fact:failed", "fact:stage:coder"]);
    let replies = plain_replies_on(&fake, 41);
    assert_eq!(replies.len(), 1);
    assert!(replies[0].contains("ran past its deadline"), "{replies:?}");
}

#[test]
fn a_second_run_changes_nothing() {
    let fake = repository();
    let mut late = task(&fake, 41, "coder", Status::Running);
    late.current_mut().deadline = Some(ago(60));
    seed(&fake, 41, &late);
    let mut idle = task(&fake, 40, "coder", Status::Running);
    idle.events.clear();
    idle.log(&ago(1200), "intake", "alice");
    seed(&fake, 40, &idle);
    queued(&fake, 39, None);
    assert_eq!(reconcile(&fake).code, 0);
    let before = writes(&fake).len();
    let again = reconcile(&fake);
    assert_eq!(again.code, 0, "{}", again.err);
    assert_eq!(writes(&fake).len(), before, "{:?}", writes(&fake));
    assert_eq!(again.out, "  Checked 3 tasks, changed 0.\n");
}

#[test]
fn a_task_that_shows_no_run_is_started_again_and_a_run_that_is_recorded_is_left_alone() {
    let fake = repository();
    let mut idle = task(&fake, 40, "coder", Status::Running);
    idle.events.clear();
    idle.log(&ago(1200), "intake", "alice");
    seed(&fake, 40, &idle);
    running(&fake, 38);
    let done = reconcile(&fake);
    assert_eq!(
        done.out,
        "  #40: restarted, now running at coder\n  Checked 2 tasks, changed 1.\n"
    );
    assert!(
        fake.requests()
            .iter()
            .any(|r| r == "DELETE /repos/acme/web/issues/40/labels/fact%3Astage%3Acoder"),
        "{:?}",
        fake.requests()
    );
    assert_eq!(labels(&fake, 40), ["fact:running", "fact:stage:coder"]);
    let record = record_on(&fake, 40).expect("a record");
    assert_eq!(
        record.events.last().map(|e| e.1.as_str()),
        Some("restarted")
    );
    assert_eq!(record_on(&fake, 38).map(|r| r.events.len()), Some(1));
}

#[test]
fn queued_tasks_start_oldest_first_while_there_is_room() {
    let fake = repository();
    running(&fake, 30);
    queued(&fake, 33, None);
    queued(&fake, 32, None);
    let done = reconcile(&fake);
    assert_eq!(
        done.out,
        "  #32: started, now running at coder\n  Checked 3 tasks, changed 1.\n"
    );
    assert_eq!(labels(&fake, 32), ["fact:running", "fact:stage:coder"]);
    assert_eq!(labels(&fake, 33), ["fact:stage:queued"]);
    assert_eq!(
        record_on(&fake, 32).map(|r| r.status),
        Some(Status::Running)
    );
    assert_eq!(record_on(&fake, 33).map(|r| r.status), Some(Status::Queued));
}

#[test]
fn a_queued_task_waits_for_the_cooldown_of_its_agent() {
    let fake = repository();
    queued(&fake, 33, Some(120));
    assert_eq!(reconcile(&fake).out, "  Checked 1 tasks, changed 0.\n");
    let fake = repository();
    queued(&fake, 33, Some(300));
    assert_eq!(
        reconcile(&fake).out,
        "  #33: started, now running at coder\n  Checked 1 tasks, changed 1.\n"
    );
}

#[test]
fn tasks_that_wait_for_a_person_are_left_alone() {
    let fake = repository();
    for (number, status) in [
        (20, Status::Waiting),
        (21, Status::Paused),
        (22, Status::Failed),
    ] {
        let mut record = task(&fake, number, "coder", status);
        record.current_mut().deadline = Some(ago(3600));
        seed(&fake, number, &record);
    }
    let done = reconcile(&fake);
    assert_eq!(done.out, "  Checked 3 tasks, changed 0.\n");
    assert!(writes(&fake).is_empty(), "{:?}", writes(&fake));
}

fn waiting_for_a_command(fake: &FakeGitHub, number: u64) {
    waiting_at(fake, number, "reconcile");
}

fn waiting_at(fake: &FakeGitHub, number: u64, factory: &str) {
    let mut record = task(fake, number, "coder", Status::Waiting);
    record.graph_digest = Some(crate::workflow::for_tests(std::path::Path::new(
        &factory_path(factory),
    )));
    record.phase = Some(Phase::ApprovalBefore);
    seed(fake, number, &record);
}

#[test]
fn an_approval_written_while_no_signal_job_ran_moves_the_task() {
    let fake = repository();
    waiting_for_a_command(&fake, 30);
    fake.put_comment_at(30, "alice", "MEMBER", "/fact approve", &ago(600));
    let done = reconcile(&fake);
    assert_eq!(done.code, 0, "{}", done.err);
    assert_eq!(
        done.out,
        "  #30: caught-up, now running at coder\n  Checked 1 tasks, changed 1.\n"
    );
    let record = record_on(&fake, 30).expect("a record");
    assert_eq!(record.status, Status::Running);
    assert_eq!(
        record.stages["coder"]
            .approval_before
            .as_ref()
            .map(|a| a.by.as_str()),
        Some("alice")
    );
    let again = reconcile(&fake);
    assert_eq!(again.out, "  Checked 1 tasks, changed 0.\n");
}

#[test]
fn a_rejection_written_while_no_signal_job_ran_stops_the_task() {
    let fake = repository();
    waiting_for_a_command(&fake, 31);
    fake.put_comment_at(
        31,
        "alice",
        "MEMBER",
        "Not this one.\n/fact reject",
        &ago(600),
    );
    let done = reconcile(&fake);
    assert_eq!(done.code, 0, "{}", done.err);
    assert!(done.out.contains("#31: caught-up"), "{}", done.out);
    assert_ne!(
        record_on(&fake, 31).map(|r| r.status),
        Some(Status::Waiting)
    );
}

#[test]
fn a_command_from_someone_who_may_not_approve_changes_nothing_and_gets_no_reply() {
    let fake = repository();
    waiting_for_a_command(&fake, 32);
    fake.put_comment_at(32, "rae", "NONE", "/fact approve", &ago(600));
    fake.put_comment_at(32, "wendy", "MEMBER", "/fact approve", &ago(500));
    let before = fake.issue_comments(32).len();
    let done = reconcile(&fake);
    assert_eq!(done.out, "  Checked 1 tasks, changed 0.\n");
    assert_eq!(fake.issue_comments(32).len(), before);
    assert_eq!(
        record_on(&fake, 32).map(|r| r.status),
        Some(Status::Waiting)
    );
}

#[test]
fn a_command_from_before_the_wait_began_is_not_an_approval() {
    let fake = repository();
    waiting_for_a_command(&fake, 33);
    fake.put_comment_at(33, "alice", "MEMBER", "/fact approve", &ago(9000));
    let done = reconcile(&fake);
    assert_eq!(done.out, "  Checked 1 tasks, changed 0.\n");
    assert_eq!(
        record_on(&fake, 33).map(|r| r.status),
        Some(Status::Waiting)
    );
}

#[test]
fn other_commands_are_left_to_the_signal_job() {
    let fake = repository();
    waiting_for_a_command(&fake, 34);
    fake.put_comment_at(34, "alice", "MEMBER", "/fact cancel", &ago(600));
    let done = reconcile(&fake);
    assert_eq!(done.out, "  Checked 1 tasks, changed 0.\n");
    assert_eq!(
        record_on(&fake, 34).map(|r| r.status),
        Some(Status::Waiting)
    );
}

fn reconcile_signal(fake: &FakeGitHub) -> Outcome {
    reconcile_factory(
        "reconcile-signal",
        Arc::new(fake.clone()),
        &NoPoll,
        &[],
        &[],
        false,
    )
}

#[test]
fn an_approval_label_put_on_while_no_signal_job_ran_moves_the_task() {
    let fake = repository();
    waiting_at(&fake, 36, "reconcile-signal");
    fake.put_label_event_at(36, "alice", "approved", &ago(600));
    let done = reconcile_signal(&fake);
    assert_eq!(done.code, 0, "{}", done.err);
    assert!(done.out.contains("#36: caught-up"), "{}", done.out);
    assert_eq!(
        record_on(&fake, 36).map(|r| r.status),
        Some(Status::Running)
    );
}

#[test]
fn a_label_from_someone_who_may_not_approve_or_from_before_the_wait_changes_nothing() {
    let fake = repository();
    waiting_at(&fake, 37, "reconcile-signal");
    fake.put_label_event_at(37, "rae", "approved", &ago(600));
    fake.put_label_event_at(37, "alice", "approved", &ago(9000));
    fake.put_label_event_at(37, "alice", "unrelated", &ago(500));
    let done = reconcile_signal(&fake);
    assert_eq!(done.out, "  Checked 1 tasks, changed 0.\n");
    assert_eq!(
        record_on(&fake, 37).map(|r| r.status),
        Some(Status::Waiting)
    );
}

fn waiting_for_a_merge(fake: &FakeGitHub, number: u64, branch: &str) {
    let mut record = task(fake, number, "reviewer", Status::Waiting);
    record.phase = Some(Phase::ApprovalAfter);
    record.current_mut().branch = Some(branch.to_owned());
    seed(fake, number, &record);
    fake.put_branch(branch);
}

#[test]
fn a_pull_request_merged_while_no_signal_job_ran_approves_the_gate() {
    let fake = repository();
    waiting_for_a_merge(&fake, 38, "fact/38-change");
    let pull = fake.open_pull("fact/38-change", "main", "A change", "fact[bot]");
    fake.close_pull(pull, true);
    let done = reconcile(&fake);
    assert_eq!(done.code, 0, "{}", done.err);
    assert!(done.out.contains("#38: caught-up"), "{}", done.out);
    let record = record_on(&fake, 38).expect("a record");
    assert_ne!(record.status, Status::Waiting);
    assert!(record.stages["reviewer"].approval_after.is_some());
}

#[test]
fn a_pull_request_that_is_open_or_closed_without_a_merge_is_not_an_approval() {
    let fake = repository();
    waiting_for_a_merge(&fake, 39, "fact/39-open");
    waiting_for_a_merge(&fake, 40, "fact/40-closed");
    let _open = fake.open_pull("fact/39-open", "main", "Open", "fact[bot]");
    let closed = fake.open_pull("fact/40-closed", "main", "Closed", "fact[bot]");
    fake.close_pull(closed, false);
    let done = reconcile(&fake);
    assert_eq!(done.out, "  Checked 2 tasks, changed 0.\n");
}

fn waiting_for_a_review(fake: &FakeGitHub, number: u64, branch: &str) -> u64 {
    let mut record = task(fake, number, "reviewer", Status::Waiting);
    record.graph_digest = Some(crate::workflow::for_tests(std::path::Path::new(
        &factory_path("reconcile-review"),
    )));
    record.phase = Some(Phase::ApprovalAfter);
    record.current_mut().branch = Some(branch.to_owned());
    seed(fake, number, &record);
    fake.put_branch(branch);
    fake.open_pull(branch, "main", "A change", "fact[bot]")
}

fn reconcile_review(fake: &FakeGitHub) -> Outcome {
    reconcile_factory(
        "reconcile-review",
        Arc::new(fake.clone()),
        &NoPoll,
        &[],
        &[],
        false,
    )
}

#[test]
fn an_approval_review_written_while_no_signal_job_ran_approves_the_gate() {
    let fake = repository();
    let pull = waiting_for_a_review(&fake, 40, "fact/40-change");
    fake.put_review_at(pull, "alice", "APPROVED", &ago(600));
    let done = reconcile_review(&fake);
    assert_eq!(done.code, 0, "{}", done.err);
    assert!(done.out.contains("#40: caught-up"), "{}", done.out);
    let record = record_on(&fake, 40).expect("a record");
    assert_eq!(
        record.stages["reviewer"]
            .approval_after
            .as_ref()
            .map(|a| a.by.as_str()),
        Some("alice")
    );
    assert_eq!(
        reconcile_review(&fake).out,
        "  Checked 1 tasks, changed 0.\n"
    );
}

#[test]
fn a_review_from_someone_who_may_not_decide_or_from_before_the_wait_changes_nothing() {
    let fake = repository();
    let pull = waiting_for_a_review(&fake, 41, "fact/41-change");
    fake.put_review_at(pull, "rae", "APPROVED", &ago(600));
    fake.put_review_at(pull, "alice", "APPROVED", &ago(9000));
    fake.put_review_at(pull, "alice", "COMMENTED", &ago(500));
    let before = writes(&fake).len();
    let done = reconcile_review(&fake);
    assert_eq!(done.out, "  Checked 1 tasks, changed 0.\n");
    assert_eq!(writes(&fake).len(), before);
    assert_eq!(
        record_on(&fake, 41).map(|r| r.status),
        Some(Status::Waiting)
    );
}

#[test]
fn a_review_that_asks_for_changes_while_no_signal_job_ran_is_routed_as_the_signal_would() {
    let fake = repository();
    let pull = waiting_for_a_review(&fake, 42, "fact/42-change");
    fake.put_review_at(pull, "mia", "CHANGES_REQUESTED", &ago(600));
    let done = reconcile_review(&fake);
    assert_eq!(done.code, 0, "{}", done.err);
    assert!(done.out.contains("#42: caught-up"), "{}", done.out);
    assert_ne!(
        record_on(&fake, 42).map(|r| r.status),
        Some(Status::Waiting)
    );
}

#[test]
fn an_open_pull_request_without_a_review_is_left_alone() {
    let fake = repository();
    waiting_for_a_review(&fake, 43, "fact/43-change");
    let done = reconcile_review(&fake);
    assert_eq!(done.out, "  Checked 1 tasks, changed 0.\n");
}

fn moved_marker(fake: &FakeGitHub, number: u64, actor: &str, label: &str) {
    let mut late = task(fake, number, "coder", Status::Running);
    late.current_mut().deadline = Some(ago(60));
    seed(fake, number, &late);
    fake.unlabel_issue(number, "fact:stage:coder");
    fake.label_issue(number, label);
    fake.put_label_event_at(number, actor, label, &ago(600));
}

#[test]
fn a_stage_label_that_a_writer_moved_while_no_signal_job_ran_moves_the_task() {
    let fake = repository();
    moved_marker(&fake, 42, "alice", "fact:stage:planner");
    let done = reconcile(&fake);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert!(done.out.contains("#42: caught-up"), "{}", done.out);
    let record = record_on(&fake, 42).expect("a record");
    assert_eq!(record.stage, "planner");
    let again = reconcile(&fake);
    assert_eq!(again.out, "  Checked 1 tasks, changed 0.\n");
}

#[test]
fn a_stage_label_that_a_reader_moved_is_still_left_alone() {
    let fake = repository();
    moved_marker(&fake, 43, "rae", "fact:stage:planner");
    let done = reconcile(&fake);
    assert_eq!(done.out, "  Checked 1 tasks, changed 0.\n");
    assert_eq!(
        record_on(&fake, 43).map(|r| r.stage),
        Some("coder".to_owned())
    );
    assert_eq!(plain_replies_on(&fake, 43).len(), 0);
}

#[test]
fn a_dry_run_names_the_approval_it_found_and_writes_nothing() {
    let fake = repository();
    waiting_for_a_command(&fake, 35);
    fake.put_comment_at(35, "alice", "MEMBER", "/fact approve", &ago(600));
    let before = writes(&fake).len();
    let done = reconcile_with(&fake, &[], &["--dry-run"], false);
    assert_eq!(done.code, 0, "{}", done.err);
    assert!(done.out.contains("#35: caught-up"), "{}", done.out);
    assert!(done.out.contains("would change 1"), "{}", done.out);
    assert_eq!(writes(&fake).len(), before);
    assert_eq!(
        record_on(&fake, 35).map(|r| r.status),
        Some(Status::Waiting)
    );
}

#[test]
fn a_dry_run_says_what_would_change_and_writes_nothing() {
    let fake = repository();
    let mut late = task(&fake, 41, "coder", Status::Running);
    late.current_mut().deadline = Some(ago(60));
    seed(&fake, 41, &late);
    let before = writes(&fake).len();
    let done = reconcile_with(&fake, &[], &["--dry-run"], false);
    assert_eq!(done.code, 0, "{}", done.err);
    assert_eq!(
        done.out,
        "  #41: timed-out, now failed at coder\n  Checked 1 tasks, would change 1.\n"
    );
    assert_eq!(writes(&fake).len(), before);
    assert_eq!(
        record_on(&fake, 41).map(|r| r.status),
        Some(Status::Running)
    );
}

#[test]
fn a_task_without_a_readable_record_is_skipped_and_the_rest_goes_on() {
    let fake = repository();
    fake.put_issue(50, "Labelled by hand");
    fake.label_issue(50, "fact:stage:coder");
    fake.label_issue(50, "fact:running");
    let mut late = task(&fake, 51, "coder", Status::Running);
    late.current_mut().deadline = Some(ago(60));
    seed(&fake, 51, &late);
    let done = reconcile(&fake);
    assert_eq!(done.code, 0, "{}", done.err);
    assert_eq!(
        done.out,
        "  #51: timed-out, now failed at coder\n  Checked 2 tasks, changed 1.\n"
    );
    assert!(
        done.err.contains("#50: skipped (no task record)"),
        "{}",
        done.err
    );
}

#[test]
fn the_time_budget_stops_the_run_and_the_next_run_goes_on() {
    let fake = repository();
    for number in 60..66 {
        let mut late = task(&fake, number, "coder", Status::Running);
        late.current_mut().deadline = Some(ago(60));
        seed(&fake, number, &late);
    }
    let done = reconcile_with(&fake, &["--json"], &["--time-budget", "3s"], true);
    assert_eq!(done.code, 0);
    let first: Value = serde_json::from_str(&done.out).expect("one JSON document");
    assert_eq!(first["stopped"], true);
    let checked = first["checked"].as_u64().expect("a count");
    assert!(checked > 0 && checked < 6, "{first}");
    assert_eq!(first["changed"][0]["item"], "60");
    assert_eq!(reconcile(&fake).code, 0);
    for number in 60..66 {
        assert_eq!(
            record_on(&fake, number).map(|r| r.status),
            Some(Status::Failed),
            "#{number}"
        );
    }
}

#[test]
fn json_says_what_changed() {
    let fake = repository();
    let mut late = task(&fake, 41, "coder", Status::Running);
    late.current_mut().deadline = Some(ago(60));
    seed(&fake, 41, &late);
    let done = reconcile_with(&fake, &["--json"], &[], false);
    let document: Value = serde_json::from_str(&done.out).expect("one JSON document");
    assert_eq!(document["schema"], "fact.reconcile/v1");
    assert_eq!(document["dry_run"], false);
    assert_eq!(document["checked"], 1);
    assert_eq!(document["stopped"], false);
    assert_eq!(
        document["changed"][0],
        serde_json::json!({"item": "41", "action": "timed-out", "stage": "coder", "status": "failed"})
    );
}

#[test]
fn the_time_budget_must_be_a_duration_of_at_least_a_second() {
    for bad in ["soon", "0s"] {
        assert!(
            Cli::try_parse_from(["fact", "reconcile", "--time-budget", bad]).is_err(),
            "{bad}"
        );
    }
    let cli = Cli::try_parse_from(["fact", "reconcile", "--time-budget", "90s"]).expect("parses");
    let Command::Reconcile(args) = cli.command else {
        panic!("not a reconcile command");
    };
    assert_eq!(args.time_budget, Some(Duration::from_secs(90)));
}

#[test]
fn offline_reconcile_says_it_needs_github() {
    let fake = repository();
    let done = reconcile_with(&fake, &["--offline"], &[], false);
    assert_eq!(done.code, 7);
    assert!(done.err.contains("cannot run offline"), "{}", done.err);
}

#[test]
fn a_task_that_changes_between_the_read_and_the_write_is_left_to_the_next_run() {
    let fake = repository();
    let mut late = task(&fake, 41, "coder", Status::Running);
    late.current_mut().deadline = Some(ago(60));
    seed(&fake, 41, &late);
    let mut rival = late.clone();
    rival.status = Status::Paused;
    rival.log(&ago(1), "pause", "alice");
    let racing = Racing {
        fake: fake.clone(),
        number: 41,
        rival,
        fired: std::sync::atomic::AtomicBool::new(false),
    };
    let mut deps = testing::deps(true, Some(Arc::new(racing) as Arc<dyn HttpTransport>));
    deps.env = Arc::new(Env(BTreeMap::from([(
        "GH_TOKEN".to_owned(),
        testing::fake_token(),
    )])));
    let directory = factory_path("reconcile");
    let cli = Cli::try_parse_from([
        "fact",
        "--directory",
        &directory,
        "--repo",
        "acme/web",
        "reconcile",
    ])
    .expect("parses");
    let Command::Reconcile(command) = &cli.command else {
        panic!("not a reconcile command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    assert_eq!(run_with_deps(command, &cli.global, &deps, &mut output), 0);
    let (out, err) = output.into_parts();
    let out = String::from_utf8(out.into_inner()).expect("text");
    let err = String::from_utf8(err.into_inner()).expect("text");
    assert_eq!(out, "  Checked 1 tasks, changed 0.\n");
    assert!(
        err.contains("changed while reconcile was reading it"),
        "{err}"
    );
    assert_eq!(record_on(&fake, 41).map(|r| r.status), Some(Status::Paused));
    assert_eq!(plain_replies_on(&fake, 41).len(), 0);
}

#[test]
fn a_stage_label_that_a_person_moved_is_left_for_a_signal() {
    let fake = repository();
    let mut late = task(&fake, 41, "coder", Status::Running);
    late.current_mut().deadline = Some(ago(60));
    seed(&fake, 41, &late);
    fake.unlabel_issue(41, "fact:stage:coder");
    fake.label_issue(41, "fact:stage:planner");
    let done = reconcile(&fake);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(done.out, "  Checked 1 tasks, changed 0.\n");
    assert!(
        done.err
            .contains("#41: skipped (its stage marker does not match its record)"),
        "{}",
        done.err
    );
    assert_eq!(
        record_on(&fake, 41).map(|r| r.status),
        Some(Status::Running)
    );
    assert_eq!(labels(&fake, 41), ["fact:running", "fact:stage:planner"]);
    assert_eq!(plain_replies_on(&fake, 41).len(), 0);
}

/// Answers for the runs it knows by id, and remembers what it was asked.
#[derive(Default)]
struct Scripted {
    answers: BTreeMap<String, Result<Option<Polled>, String>>,
    cancel_fails: Option<String>,
    asked: std::sync::Mutex<Vec<String>>,
    cancelled: std::sync::Mutex<Vec<String>>,
}

impl Scripted {
    fn says(run: &str, state: Polled) -> Self {
        Scripted {
            answers: BTreeMap::from([(run.to_owned(), Ok(Some(state)))]),
            ..Scripted::default()
        }
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("lock").clone()
    }

    fn cancelled(&self) -> Vec<String> {
        self.cancelled.lock().expect("lock").clone()
    }
}

impl Poll for Scripted {
    fn status(
        &self,
        _cx: &RunCx,
        target: &PollTarget<'_>,
    ) -> impl Future<Output = Result<Option<Polled>, ProviderError>> {
        self.asked.lock().expect("lock").push(target.run.to_owned());
        std::future::ready(match self.answers.get(target.run) {
            Some(Ok(state)) => Ok(state.clone()),
            Some(Err(reason)) => Err(ProviderError::Failed {
                reason: reason.clone(),
            }),
            None => Ok(None),
        })
    }

    fn cancel(
        &self,
        _cx: &RunCx,
        target: &PollTarget<'_>,
    ) -> impl Future<Output = Result<(), ProviderError>> {
        self.cancelled
            .lock()
            .expect("lock")
            .push(target.run.to_owned());
        std::future::ready(match &self.cancel_fails {
            Some(reason) => Err(ProviderError::Failed {
                reason: reason.clone(),
            }),
            None => Ok(()),
        })
    }
}

/// A task in the agent phase whose stage record names a provider and a run.
fn running_run(fake: &FakeGitHub, number: u64, run: &str, deadline: Option<u64>) {
    let mut record = task(fake, number, "coder", Status::Running);
    let stage = record.current_mut();
    stage.started_at = Some(ago(600));
    stage.deadline = Some(deadline.map_or_else(|| format_utc(NOW + 1800), ago));
    stage.provider = Some("cursor".to_owned());
    stage.run = Some(run.to_owned());
    seed(fake, number, &record);
}

#[test]
fn a_run_that_failed_at_the_provider_fails_the_task_with_the_reason() {
    let fake = repository();
    running_run(&fake, 41, "bc-1", None);
    let poll = Scripted::says(
        "bc-1",
        Polled::Failed("the automation ran out of budget".into()),
    );
    let done = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(
        done.out,
        "  #41: run-failed, now failed at coder\n  Checked 1 tasks, changed 1.\n"
    );
    let record = record_on(&fake, 41).expect("a record");
    assert_eq!(record.status, Status::Failed);
    assert_eq!(
        record.events.last().map(|e| e.1.as_str()),
        Some("run_failed")
    );
    assert_eq!(labels(&fake, 41), ["fact:failed", "fact:stage:coder"]);
    let replies = plain_replies_on(&fake, 41);
    assert_eq!(replies.len(), 1);
    assert!(
        replies[0].contains("the automation ran out of budget"),
        "{replies:?}"
    );
    assert_eq!(poll.cancelled(), Vec::<String>::new());

    let again = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(again.out, "  Checked 1 tasks, changed 0.\n");
    assert_eq!(
        poll.asked(),
        ["bc-1"],
        "a failed task is not asked about again"
    );
}

#[test]
fn a_run_that_was_stopped_at_the_provider_fails_the_task_as_cancelled() {
    let fake = repository();
    running_run(&fake, 41, "bc-1", None);
    let poll = Scripted::says("bc-1", Polled::Cancelled);
    let done = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(
        done.out,
        "  #41: run-cancelled, now failed at coder\n  Checked 1 tasks, changed 1.\n"
    );
    let record = record_on(&fake, 41).expect("a record");
    assert_eq!(
        record.events.last().map(|e| e.1.as_str()),
        Some("cancelled")
    );
}

#[test]
fn a_run_that_is_working_inside_its_deadline_is_left_alone() {
    let fake = repository();
    running_run(&fake, 41, "bc-1", None);
    let poll = Scripted::says("bc-1", Polled::Active);
    let done = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(done.out, "  Checked 1 tasks, changed 0.\n");
    assert!(writes(&fake).is_empty(), "{:?}", writes(&fake));
    assert_eq!(poll.asked(), ["bc-1"]);
}

#[test]
fn a_task_with_no_recorded_run_is_not_asked_about() {
    let fake = repository();
    running(&fake, 38);
    let poll = Scripted::default();
    let done = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(done.out, "  Checked 1 tasks, changed 0.\n");
    assert_eq!(poll.asked(), Vec::<String>::new());
}

#[test]
fn a_run_still_working_past_the_deadline_is_stopped_and_the_task_fails() {
    let fake = repository();
    running_run(&fake, 41, "bc-1", Some(60));
    let poll = Scripted::says("bc-1", Polled::Active);
    let done = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(
        done.out,
        "  #41: timed-out, now failed at coder\n  Checked 1 tasks, changed 1.\n"
    );
    assert_eq!(poll.cancelled(), ["bc-1"]);
    let replies = plain_replies_on(&fake, 41);
    assert!(
        replies[0].contains("asked the provider to stop"),
        "{replies:?}"
    );
}

#[test]
fn a_dry_run_asks_but_stops_nothing() {
    let fake = repository();
    running_run(&fake, 41, "bc-1", Some(60));
    let poll = Scripted::says("bc-1", Polled::Active);
    let before = writes(&fake).len();
    let done = reconcile_polling(&fake, &poll, &[], &["--dry-run"], false);
    assert_eq!(
        done.out,
        "  #41: timed-out, now failed at coder\n  Checked 1 tasks, would change 1.\n"
    );
    assert_eq!(poll.asked(), ["bc-1"]);
    assert_eq!(poll.cancelled(), Vec::<String>::new());
    assert_eq!(writes(&fake).len(), before);
}

#[test]
fn a_refused_stop_still_fails_the_task_and_is_reported() {
    let fake = repository();
    running_run(&fake, 41, "bc-1", Some(60));
    let poll = Scripted {
        cancel_fails: Some("the provider is down".to_owned()),
        ..Scripted::says("bc-1", Polled::Active)
    };
    let done = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(done.code, 0, "{}", done.err);
    assert_eq!(record_on(&fake, 41).map(|r| r.status), Some(Status::Failed));
    assert!(
        done.err
            .contains("#41: the provider did not stop the run (the provider is down)"),
        "{}",
        done.err
    );
    let json = reconcile_polling(&fake, &Scripted::default(), &["--json"], &[], false);
    assert!(!json.out.contains("not_stopped"), "{}", json.out);
}

#[test]
fn a_provider_that_does_not_answer_leaves_the_task_for_the_next_run() {
    let fake = repository();
    running_run(&fake, 41, "bc-1", Some(60));
    running_run(&fake, 42, "bc-2", Some(60));
    let mut poll = Scripted::says("bc-2", Polled::Failed("out of turns".into()));
    poll.answers
        .insert("bc-1".to_owned(), Err("503 from the provider".to_owned()));
    let done = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(done.code, 0, "{}", done.err);
    assert_eq!(
        done.out,
        "  #42: run-failed, now failed at coder\n  Checked 2 tasks, changed 1.\n"
    );
    assert!(
        done.err
            .contains("#41: skipped (the provider did not answer: 503 from the provider)"),
        "{}",
        done.err
    );
    assert_eq!(
        record_on(&fake, 41).map(|r| r.status),
        Some(Status::Running)
    );
    assert_eq!(poll.cancelled(), Vec::<String>::new());
}

#[test]
fn a_finished_run_whose_result_never_arrived_fails_the_task_after_its_deadline() {
    let fake = repository();
    running_run(&fake, 41, "bc-1", None);
    running_run(&fake, 42, "bc-2", Some(60));
    let poll = Scripted {
        answers: BTreeMap::from([
            ("bc-1".to_owned(), Ok(Some(Polled::Finished))),
            ("bc-2".to_owned(), Ok(Some(Polled::Finished))),
        ]),
        ..Scripted::default()
    };
    let done = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(
        done.out,
        "  #42: interrupted, now failed at coder\n  Checked 2 tasks, changed 1.\n"
    );
    assert_eq!(
        record_on(&fake, 41).map(|r| r.status),
        Some(Status::Running)
    );
}

#[test]
fn the_json_report_names_a_stop_that_the_provider_refused() {
    let fake = repository();
    running_run(&fake, 41, "bc-1", Some(60));
    let poll = Scripted {
        cancel_fails: Some("no".to_owned()),
        ..Scripted::says("bc-1", Polled::Active)
    };
    let done = reconcile_polling(&fake, &poll, &["--json"], &[], false);
    let document: Value = serde_json::from_str(&done.out).expect("json");
    assert_eq!(document["not_stopped"][0]["item"], "41");
    assert_eq!(document["not_stopped"][0]["why"], "no");
    assert_eq!(document["changed"][0]["action"], "timed-out");
}

#[test]
fn an_agent_provider_answers_for_its_own_name_only() {
    let fake = repository();
    running_run(&fake, 41, "run-1", Some(60));
    let agents = fact_testkit::fake::FakeAgents::new();
    let other = AgentPoll {
        provider: "claude-code-action",
        agent: &agents,
    };
    let done = reconcile_polling(&fake, &other, &[], &[], false);
    assert_eq!(
        done.out,
        "  #41: timed-out, now failed at coder\n  Checked 1 tasks, changed 1.\n"
    );
    let replies = plain_replies_on(&fake, 41);
    assert!(replies[0].contains("cannot tell whether"), "{replies:?}");
    let still = agents
        .finish_with_usage(&RunRef::new("run-1"), Duration::ZERO, None, None)
        .expect("the run exists");
    assert_eq!(still, RunStatus::Finished, "the run was never stopped");
}

#[test]
fn an_agent_provider_stops_a_run_that_is_past_its_deadline() {
    let fake = repository();
    running_run(&fake, 41, "run-1", Some(60));
    let agents = fact_testkit::fake::FakeAgents::new();
    let poll = AgentPoll {
        provider: "cursor",
        agent: &agents,
    };
    let done = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(
        done.out,
        "  #41: timed-out, now failed at coder\n  Checked 1 tasks, changed 1.\n"
    );
    let status = agents
        .finish_with_usage(&RunRef::new("run-1"), Duration::ZERO, None, None)
        .expect("the run exists");
    assert_eq!(status, RunStatus::Cancelled);
}

#[test]
fn an_agent_provider_that_does_not_know_the_run_gives_no_answer() {
    let fake = repository();
    running_run(&fake, 41, "run-unknown", None);
    let agents = fact_testkit::fake::FakeAgents::new();
    let poll = AgentPoll {
        provider: "cursor",
        agent: &agents,
    };
    let done = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(done.out, "  Checked 1 tasks, changed 0.\n");
    assert!(!done.err.contains("skipped"), "{}", done.err);
}

/// Does what a person does after `fact apply`: nothing is asked.
struct Quiet;

impl crate::apply::Prompter for Quiet {
    fn interactive(&self) -> bool {
        false
    }

    fn confirm(&mut self, _question: &str) -> bool {
        false
    }
}

/// A repository whose factory was applied, so that its labels are in the inventory.
fn applied() -> FakeGitHub {
    let fake = repository();
    fake.set_up_app();
    fake.put_secret("FACT_ANTHROPIC_API_KEY", "a value");
    apply_factory(&fake);
    fake
}

fn apply_factory(fake: &FakeGitHub) {
    let mut deps = testing::deps(true, Some(Arc::new(fake.clone()) as Arc<dyn HttpTransport>));
    deps.env = Arc::new(Env(BTreeMap::from([(
        "GH_TOKEN".to_owned(),
        testing::fake_token(),
    )])));
    let directory = factory_path("reconcile");
    let cli = Cli::try_parse_from([
        "fact",
        "--directory",
        &directory,
        "--repo",
        "acme/web",
        "apply",
        "--yes",
        "--skip-local",
    ])
    .expect("the command line parses");
    let Command::Apply(command) = &cli.command else {
        panic!("not an apply command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    let code = crate::apply::run_with_deps(command, &cli.global, &deps, &mut Quiet, &mut output);
    let (out, err) = output.into_parts();
    assert_eq!(
        code,
        0,
        "{}\n{}",
        String::from_utf8_lossy(&out.into_inner()),
        String::from_utf8_lossy(&err.into_inner())
    );
}

fn drift_tasks(fake: &FakeGitHub) -> Vec<u64> {
    fake.issues_titled(fact_adapters::issues::DRIFT_TITLE)
}

#[test]
fn a_factory_that_matches_its_files_has_no_drift_task() {
    let fake = applied();
    let done = reconcile(&fake);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(done.out, "  Checked 0 tasks, changed 0.\n");
    assert_eq!(drift_tasks(&fake), Vec::<u64>::new());
}

#[test]
fn drift_opens_one_task_with_the_plan_and_a_second_run_writes_nothing() {
    let fake = applied();
    fake.remove_label("fact:stage:coder");
    let first = reconcile(&fake);
    assert_eq!(first.code, 0, "{}\n{}", first.out, first.err);
    let tasks = drift_tasks(&fake);
    assert_eq!(tasks.len(), 1, "{}", first.out);
    let number = tasks[0];
    assert_eq!(
        first.out,
        format!(
            "  Drift: 1 change to restore; the drift task #{number} opened.\n  Checked 0 tasks, changed 0.\n"
        ),
    );
    let body = fake.issue_body(number).expect("a body");
    assert!(body.starts_with("<!-- fact:drift -->"), "{body}");
    assert!(body.contains("fact:stage:coder"), "{body}");
    assert_eq!(labels(&fake, number), Vec::<String>::new());
    let before = writes(&fake).len();
    let second = reconcile(&fake);
    assert!(second.out.contains("already shows them"), "{}", second.out);
    assert_eq!(drift_tasks(&fake), [number]);
    assert_eq!(writes(&fake).len(), before, "a second run writes nothing");
}

#[test]
fn a_changed_plan_updates_the_description_of_the_same_task() {
    let fake = applied();
    fake.remove_label("fact:stage:coder");
    reconcile(&fake);
    let number = drift_tasks(&fake)[0];
    fake.remove_label("fact:stage:reviewer");
    let done = reconcile(&fake);
    assert!(
        done.out.contains(&format!(
            "2 changes to restore; the drift task #{number} updated."
        )),
        "{}",
        done.out
    );
    let body = fake.issue_body(number).expect("a body");
    assert!(body.contains("fact:stage:reviewer"), "{body}");
    assert_eq!(drift_tasks(&fake), [number]);
}

#[test]
fn the_task_is_closed_with_a_note_when_the_drift_is_gone() {
    let fake = applied();
    fake.remove_label("fact:stage:coder");
    reconcile(&fake);
    let number = drift_tasks(&fake)[0];
    apply_factory(&fake);
    let done = reconcile(&fake);
    assert_eq!(
        done.out,
        format!(
            "  Drift: the drift task #{number} closed; the factory is clean.\n  Checked 0 tasks, changed 0.\n"
        ),
    );
    assert!(!fake.issue_is_open(number));
    assert_eq!(fake.issue_comments(number).len(), 1);
    let again = reconcile(&fake);
    assert_eq!(again.out, "  Checked 0 tasks, changed 0.\n");
    assert_eq!(fake.issue_comments(number).len(), 1);
}

#[test]
fn a_dry_run_says_what_it_would_do_with_the_drift_task_and_writes_nothing() {
    let fake = applied();
    fake.remove_label("fact:stage:coder");
    let before = writes(&fake);
    let done = reconcile_with(&fake, &[], &["--dry-run"], false);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert!(
        done.out
            .contains("Drift: 1 change to restore; the drift task would be opened."),
        "{}",
        done.out
    );
    assert_eq!(drift_tasks(&fake), Vec::<u64>::new());
    assert_eq!(writes(&fake), before);
}

#[test]
fn json_names_the_drift_action_and_the_task() {
    let fake = applied();
    fake.remove_label("fact:stage:coder");
    let done = reconcile_with(&fake, &["--json"], &[], false);
    let document: Value = serde_json::from_str(&done.out).expect("JSON");
    let number = drift_tasks(&fake)[0].to_string();
    assert_eq!(document["drift"]["action"], "opened", "{}", done.out);
    assert_eq!(document["drift"]["issue"], number.as_str());
    assert_eq!(document["drift"]["changes"], 1);
}

#[test]
fn an_issue_of_a_person_with_the_same_title_is_not_the_drift_task() {
    let fake = applied();
    fake.put_issue(900, fact_adapters::issues::DRIFT_TITLE);
    fake.remove_label("fact:stage:coder");
    reconcile(&fake);
    let tasks = drift_tasks(&fake);
    assert_eq!(tasks.len(), 2, "{tasks:?}");
    assert_eq!(fake.issue_body(900).as_deref(), Some(""));
    apply_factory(&fake);
    reconcile(&fake);
    assert!(
        fake.issue_is_open(900),
        "the issue of the person stays open"
    );
    assert_eq!(fake.issue_body(900).as_deref(), Some(""));
}

/// A repository that answers every read of labels with an error.
#[derive(Debug)]
struct NoLabels(FakeGitHub);

impl HttpTransport for NoLabels {
    fn send(
        &self,
        request: fact_adapters::http::HttpRequest,
    ) -> fact_adapters::http::BoxFuture<
        '_,
        Result<fact_adapters::http::HttpResponse, fact_adapters::http::TransportError>,
    > {
        if request.url.contains("/labels") && !request.url.contains("/issues/") {
            return Box::pin(std::future::ready(Ok(fact_adapters::http::HttpResponse {
                status: 403,
                headers: BTreeMap::new(),
                body: "{\"message\":\"Resource not accessible\"}".to_owned(),
            })));
        }
        self.0.send(request)
    }
}

#[test]
fn a_repository_that_cannot_be_read_skips_the_drift_check_and_the_rest_goes_on() {
    let fake = applied();
    fake.remove_label("fact:stage:coder");
    let mut record = task(&fake, 41, "coder", Status::Running);
    record.current_mut().deadline = Some(ago(60));
    seed(&fake, 41, &record);
    let done = reconcile_over(Arc::new(NoLabels(fake.clone())), &NoPoll, &[], &[], false);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert!(done.out.contains("#41: timed-out"), "{}", done.out);
    assert!(!done.out.contains("Drift"), "{}", done.out);
    assert!(done.err.contains("Drift check skipped"), "{}", done.err);
    assert_eq!(drift_tasks(&fake), Vec::<u64>::new());
}

/// Sends the Cursor API to its fake and everything else to the fake of GitHub.
#[derive(Debug)]
struct Both {
    github: FakeGitHub,
    cursor: fact_testkit::cursor::FakeCursor,
}

impl HttpTransport for Both {
    fn send(
        &self,
        request: fact_adapters::http::HttpRequest,
    ) -> fact_adapters::http::BoxFuture<
        '_,
        Result<fact_adapters::http::HttpResponse, fact_adapters::http::TransportError>,
    > {
        if request.url.starts_with("https://api.cursor.com") {
            self.cursor.send(request)
        } else {
            self.github.send(request)
        }
    }
}

/// `fact reconcile` as the workflow runs it: the providers answer for the stages that name them.
fn reconcile_providers(
    transport: Arc<dyn HttpTransport>,
    factory: &str,
    env: &[(&str, &str)],
) -> Outcome {
    let mut deps = testing::deps(true, Some(transport));
    let mut vars = BTreeMap::from([("GH_TOKEN".to_owned(), testing::fake_token())]);
    vars.extend(env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
    deps.env = Arc::new(Env(vars));
    let directory = factory_path(factory);
    let cli = Cli::try_parse_from([
        "fact",
        "--directory",
        &directory,
        "--repo",
        "acme/web",
        "reconcile",
    ])
    .expect("the command line parses");
    let Command::Reconcile(command) = &cli.command else {
        panic!("not a reconcile command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    let code = run_with_deps(command, &cli.global, &deps, &mut output);
    let (out, err) = output.into_parts();
    Outcome {
        code,
        out: String::from_utf8(out.into_inner()).expect("stdout is text"),
        err: String::from_utf8(err.into_inner()).expect("stderr is text"),
    }
}

fn provider_run(fake: &FakeGitHub, number: u64, stage: &str, provider: &str, run: &str) {
    let mut record = task(fake, number, stage, Status::Running);
    if provider == "cursor" {
        record.graph_digest = Some(crate::workflow::for_tests(std::path::Path::new(
            &factory_path("reconcile-cursor"),
        )));
    }
    let current = record.current_mut();
    current.started_at = Some(ago(600));
    current.deadline = Some(format_utc(NOW + 1800));
    current.provider = Some(provider.to_owned());
    current.run = Some(run.to_owned());
    seed(fake, number, &record);
}

#[test]
fn a_claude_stage_whose_workflow_run_failed_fails_the_task_before_its_deadline() {
    let fake = repository();
    provider_run(&fake, 41, "coder", "claude-code-action", "9001");
    fake.put_run("9001", "completed", Some("failure"));
    let done = reconcile_providers(Arc::new(fake.clone()), "reconcile", &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(
        done.out,
        "  #41: run-failed, now failed at coder\n  Checked 1 tasks, changed 1.\n"
    );
    let replies = plain_replies_on(&fake, 41);
    assert!(replies[0].contains("failure"), "{replies:?}");
}

#[test]
fn a_claude_stage_whose_workflow_run_is_still_going_is_left_alone() {
    let fake = repository();
    provider_run(&fake, 41, "coder", "claude-code-action", "9001");
    fake.put_run("9001", "in_progress", None);
    let done = reconcile_providers(Arc::new(fake.clone()), "reconcile", &[]);
    assert_eq!(done.out, "  Checked 1 tasks, changed 0.\n");
}

#[test]
fn a_claude_stage_past_its_deadline_has_its_workflow_run_cancelled() {
    let fake = repository();
    provider_run(&fake, 41, "coder", "claude-code-action", "9001");
    let mut late = record_on(&fake, 41).expect("record");
    late.current_mut().deadline = Some(ago(60));
    let body = fact_run::comment::render(
        &late,
        &fact_run::comment::View {
            rows: &[],
            description: "",
            intent: "",
        },
    );
    let id = fake.issue_comments(41)[0].id;
    drop(fake.send(fact_adapters::http::HttpRequest {
        method: fact_adapters::http::Method::Patch,
        url: format!("https://api.github.com/repos/acme/web/issues/comments/{id}"),
        headers: BTreeMap::new(),
        body: Some(serde_json::json!({ "body": body }).to_string()),
    }));
    fake.put_run("9001", "in_progress", None);
    let done = reconcile_providers(Arc::new(fake.clone()), "reconcile", &[]);
    assert_eq!(
        done.out,
        "  #41: timed-out, now failed at coder\n  Checked 1 tasks, changed 1.\n"
    );
    assert!(
        fake.requests()
            .contains(&"POST /repos/acme/web/actions/runs/9001/cancel".to_owned()),
        "{:?}",
        fake.requests()
    );
}

fn cursor_stage(key: Option<&str>) -> (FakeGitHub, fact_testkit::cursor::FakeCursor, Outcome) {
    let fake = repository();
    provider_run(&fake, 41, "builder", "cursor", "bc-9");
    let cursor = fact_testkit::cursor::FakeCursor::new("key-1");
    cursor.put_agent("bc-9");
    cursor.end("bc-9", "ERROR", "the build broke");
    let transport = Arc::new(Both {
        github: fake.clone(),
        cursor: cursor.clone(),
    });
    let env: Vec<(&str, &str)> = key
        .map(|key| ("FACT_CURSOR_API_KEY", key))
        .into_iter()
        .collect();
    let done = reconcile_providers(transport, "reconcile-cursor", &env);
    (fake, cursor, done)
}

#[test]
fn a_cursor_stage_whose_agent_run_failed_fails_the_task_when_the_job_has_the_key() {
    let (fake, _cursor, done) = cursor_stage(Some("key-1"));
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(
        done.out,
        "  #41: run-failed, now failed at builder\n  Checked 1 tasks, changed 1.\n"
    );
    assert!(plain_replies_on(&fake, 41)[0].contains("builder"));
}

#[test]
fn a_cursor_stage_gets_no_answer_without_the_key() {
    let (fake, cursor, done) = cursor_stage(None);
    assert_eq!(done.out, "  Checked 1 tasks, changed 0.\n");
    assert!(cursor.requests().is_empty(), "{:?}", cursor.requests());
    drop(fake);
}

fn finishing(fake: &FakeGitHub, number: u64, point: fact_run::finish::Checkpoint) -> TaskRecord {
    let mut record = task(fake, number, "coder", Status::Running);
    record.phase = Some(if point == fact_run::finish::Checkpoint::Outputs {
        Phase::Outputs
    } else {
        Phase::HooksAfter
    });
    record.current_mut().outcome = Some("done".to_owned());
    record.current_mut().started_at = Some(ago(90_000));
    record.current_mut().deadline = Some(ago(88_200));
    record.current_mut().run = Some("agent-not-the-owner".to_owned());
    let mut finish = fact_run::finish::FinishAttempt::start(&record, "9017".to_owned());
    finish.point = point;
    record.finish = Some(finish);
    record
}

#[test]
fn an_unknown_finish_holds_once_at_thirty_minutes_even_after_a_restart() {
    use fact_run::finish::Checkpoint;
    let fake = repository();
    for (number, age) in [(41, 1799), (42, 1800)] {
        let mut record = finishing(&fake, number, Checkpoint::Outputs);
        record.finish.as_mut().unwrap().unknown_since = Some(NOW - age);
        seed(&fake, number, &record);
    }
    let poll = Scripted {
        answers: BTreeMap::from([("9017".to_owned(), Err("temporarily unavailable".to_owned()))]),
        ..Default::default()
    };
    let first = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(first.code, 0, "{}", first.err);
    assert!(first.out.contains("#42: finish-held"), "{}", first.out);
    assert_eq!(poll.asked(), ["9017", "9017"]);
    assert_eq!(record_on(&fake, 41).unwrap().status, Status::Running);
    assert_eq!(record_on(&fake, 42).unwrap().status, Status::Failed);
    assert!(plain_replies_on(&fake, 42)[0].contains("30 minutes"));
    assert_eq!(poll.cancelled(), Vec::<String>::new());
    assert_eq!(reconcile(&fake).code, 0);
    assert_eq!(plain_replies_on(&fake, 42).len(), 1);
}

#[test]
fn workflow_poll_is_independent_of_the_agent_and_resets_uncertainty() {
    let fake = repository();
    let record = finishing(&fake, 42, fact_run::finish::Checkpoint::Outputs);
    seed(&fake, 42, &record);
    assert_eq!(reconcile(&fake).code, 0);
    assert_eq!(
        record_on(&fake, 42).unwrap().finish.unwrap().unknown_since,
        Some(NOW)
    );
    fake.put_run("9017", "in_progress", None);
    let live = reconcile_providers(Arc::new(fake.clone()), "reconcile", &[]);
    assert_eq!(live.code, 0, "{}", live.err);
    let saved = record_on(&fake, 42).unwrap();
    assert_eq!(saved.finish.unwrap().unknown_since, None);
    assert_eq!(saved.status, Status::Running);
    assert!(
        fake.requests()
            .contains(&"GET /repos/acme/web/actions/runs/9017".to_owned())
    );
}

#[test]
fn a_lost_finish_only_requests_one_safe_continuation() {
    use fact_run::finish::Checkpoint;
    let fake = repository();
    let poll = Scripted::says("9017", Polled::Cancelled);
    for (n, point) in [
        (41, Checkpoint::Outputs),
        (42, Checkpoint::NextHook(0)),
        (43, Checkpoint::ApplyingHook(1)),
        (44, Checkpoint::NextHook(0)),
        (45, Checkpoint::NextHook(0)),
    ] {
        let mut record = finishing(&fake, n, point);
        if n == 44 {
            record.finish = None;
        }
        if n == 45 {
            record.graph_digest = Some("prior-definition".to_owned());
        }
        seed(&fake, n, &record);
    }
    let dry = reconcile_polling(&fake, &poll, &[], &["--dry-run"], false);
    assert_eq!(dry.code, 0, "{}", dry.err);
    assert_eq!(writes(&fake), Vec::<String>::new());
    let done = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(done.code, 0, "{}", done.err);
    for n in [41, 43, 44] {
        assert_eq!(record_on(&fake, n).unwrap().status, Status::Failed);
        assert_eq!(plain_replies_on(&fake, n).len(), 1);
    }
    assert_eq!(record_on(&fake, 45).unwrap().status, Status::Paused);
    let next = record_on(&fake, 42).unwrap();
    assert_eq!(next.finish.unwrap().requested_at, Some(NOW));
    assert_eq!(next.attempt, 1);
    let count = writes(&fake).len();
    let again = reconcile_polling(&fake, &poll, &[], &[], false);
    assert_eq!(again.code, 0, "{}", again.err);
    assert_eq!(writes(&fake).len(), count);
}

#[test]
fn a_stale_finish_observation_does_not_hold_a_new_attempt() {
    let fake = repository();
    let record = finishing(&fake, 41, fact_run::finish::Checkpoint::Outputs);
    seed(&fake, 41, &record);
    let mut rival = record;
    rival.attempt += 1;
    rival.finish = Some(fact_run::finish::FinishAttempt::start(
        &rival,
        "9018".to_owned(),
    ));
    let transport = Arc::new(Racing {
        fake: fake.clone(),
        number: 41,
        rival: rival.clone(),
        fired: std::sync::atomic::AtomicBool::new(false),
    });
    let done = reconcile_over(
        transport,
        &Scripted::says("9017", Polled::Cancelled),
        &[],
        &[],
        false,
    );
    assert_eq!(done.code, 0, "{}", done.err);
    assert_eq!(record_on(&fake, 41).unwrap(), rival);
    assert_eq!(plain_replies_on(&fake, 41), Vec::<String>::new());
}

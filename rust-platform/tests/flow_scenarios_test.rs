//! Requirement-flow scenarios with simulated GitLab data
//! (docs/方案/harness-runner-refactor-design.md chapter 11).
//!
//! `MemoryFlowApi` plays GitLab (tracker and flow API share its state); a
//! scripted launcher plays the harness runs.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use symphony_platform::agent::{RunOutcome, RunReport};
use symphony_platform::flow::approvals::{
    ApprovalRecords, ApprovalSource, MemoryApprovalSource, OpenApprovalSource,
};
use symphony_platform::flow::memory::MemoryRepo;
use symphony_platform::flow::{ChildTask, IssueStateStore, MemoryFlowApi, ProtectedBranch};
use symphony_platform::models::OrchestratorEvent;
use symphony_platform::orchestrator::scheduler::DispatchConfig;
use symphony_platform::orchestrator::{
    FlowContext, FlowSettings, LaunchRequest, Orchestrator, RunLauncher,
};
use symphony_platform::server::api::StateResponse;
use symphony_platform::stage::{self, Stage, LABEL_BLOCKED, LABEL_FAILED};

type AgentAction = Box<dyn Fn(&MemoryFlowApi) + Send + Sync>;

/// One scripted harness run.
struct Step {
    outcome: RunOutcome,
    /// Run this long (cancellable) before finishing.
    hold: Duration,
    /// What "the agent" does on GitLab before the run ends.
    agent: Option<AgentAction>,
    timed_out: Vec<String>,
    discarded: Vec<String>,
}

impl Step {
    fn ends(outcome: RunOutcome) -> Self {
        Self {
            outcome,
            hold: Duration::ZERO,
            agent: None,
            timed_out: Vec::new(),
            discarded: Vec::new(),
        }
    }
    fn discarding(mut self, change: &str) -> Self {
        self.discarded.push(change.to_string());
        self
    }
    fn after(mut self, agent: impl Fn(&MemoryFlowApi) + Send + Sync + 'static) -> Self {
        self.agent = Some(Box::new(agent));
        self
    }
    fn holding(mut self, d: Duration) -> Self {
        self.hold = d;
        self
    }
    fn timing_out(mut self, cmd: &str) -> Self {
        self.timed_out.push(cmd.to_string());
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Launch {
    iid: u64,
    stage: Option<Stage>,
    attempt: Option<u32>,
    run_index: u32,
    failure_count: u32,
}

/// Runs without a script wait until they are cancelled.
struct Script {
    api: Arc<MemoryFlowApi>,
    steps: Mutex<HashMap<u64, VecDeque<Step>>>,
    launches: Mutex<Vec<Launch>>,
    outcomes: Mutex<Vec<(u64, RunOutcome)>>,
}

impl Script {
    fn new(api: Arc<MemoryFlowApi>) -> Arc<Self> {
        Arc::new(Self {
            api,
            steps: Mutex::new(HashMap::new()),
            launches: Mutex::new(Vec::new()),
            outcomes: Mutex::new(Vec::new()),
        })
    }
    fn push(&self, iid: u64, step: Step) {
        self.steps
            .lock()
            .unwrap()
            .entry(iid)
            .or_default()
            .push_back(step);
    }
    fn launches(&self) -> Vec<Launch> {
        self.launches.lock().unwrap().clone()
    }
    fn launches_of(&self, iid: u64) -> usize {
        self.launches().iter().filter(|l| l.iid == iid).count()
    }
}

#[async_trait]
impl RunLauncher for Script {
    async fn launch(&self, req: LaunchRequest) -> RunReport {
        let iid: u64 = req.issue.id.parse().unwrap();
        self.launches.lock().unwrap().push(Launch {
            iid,
            stage: req.run.map(|r| r.stage),
            attempt: req.attempt,
            run_index: req.run.map_or(0, |r| r.run_index),
            failure_count: req.run.map_or(0, |r| r.failure_count),
        });
        let step = self
            .steps
            .lock()
            .unwrap()
            .get_mut(&iid)
            .and_then(VecDeque::pop_front);
        let report = match step {
            None => {
                req.cancel.cancelled().await;
                RunReport::new(RunOutcome::Cancelled)
            }
            Some(step) => {
                let cancelled = tokio::select! {
                    _ = tokio::time::sleep(step.hold) => false,
                    _ = req.cancel.cancelled() => true,
                };
                if cancelled {
                    RunReport::new(RunOutcome::Cancelled)
                } else {
                    if let Some(agent) = &step.agent {
                        agent(&self.api);
                    }
                    RunReport {
                        outcome: step.outcome,
                        timed_out_commands: step.timed_out,
                        credit_used: 0.0,
                        discarded_changes: step.discarded,
                    }
                }
            }
        };
        self.outcomes
            .lock()
            .unwrap()
            .push((iid, report.outcome.clone()));
        report
    }
}

struct Harness {
    api: Arc<MemoryFlowApi>,
    script: Arc<Script>,
    store: Arc<IssueStateStore>,
    tx: mpsc::Sender<OrchestratorEvent>,
    cancel: CancellationToken,
}

fn settings() -> FlowSettings {
    FlowSettings {
        // Continuations wait long unless a test wants them.
        continuation_delays_ms: [60_000, 60_000, 60_000],
        login_check_command: "false".to_string(),
        login_check_interval: Duration::from_millis(100),
        ..FlowSettings::default()
    }
}

struct Opts {
    settings: FlowSettings,
    max_agents: usize,
    stall_timeout_ms: i64,
    approvals: Arc<dyn ApprovalSource>,
    repos: Vec<String>,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            settings: settings(),
            max_agents: 5,
            stall_timeout_ms: 300_000,
            // Gate checks have their own tests.
            approvals: Arc::new(OpenApprovalSource),
            repos: Vec::new(),
        }
    }
}

fn start(api: Arc<MemoryFlowApi>, settings: FlowSettings, max_agents: usize) -> Harness {
    start_opts(
        api,
        Opts {
            settings,
            max_agents,
            ..Opts::default()
        },
    )
}

fn start_with(
    api: Arc<MemoryFlowApi>,
    settings: FlowSettings,
    max_agents: usize,
    stall_timeout_ms: i64,
) -> Harness {
    start_opts(
        api,
        Opts {
            settings,
            max_agents,
            stall_timeout_ms,
            ..Opts::default()
        },
    )
}

fn start_opts(api: Arc<MemoryFlowApi>, opts: Opts) -> Harness {
    let Opts {
        settings,
        max_agents,
        stall_timeout_ms,
        approvals,
        repos,
    } = opts;
    let cancel = CancellationToken::new();
    let config = DispatchConfig {
        active_states: stage::dispatch_labels(),
        terminal_states: vec!["Closed".to_string()],
        max_concurrent_agents: max_agents,
        poll_interval_ms: 3_600_000,
        ..DispatchConfig::default()
    };
    // Failure retries back off at most 50 ms in tests.
    let mut o = Orchestrator::new(config, stall_timeout_ms, 50, cancel.clone());
    let script = Script::new(api.clone());
    let store = Arc::new(IssueStateStore::in_memory());
    o.set_tracker(api.clone());
    o.set_flow(Arc::new(FlowContext {
        api: api.clone(),
        approvals,
        store: store.clone(),
        project: "acme/app".to_string(),
        repos,
        settings,
    }));
    o.set_launcher(script.clone());
    let tx = o.event_sender();
    tokio::spawn(async move { o.run().await });
    Harness {
        api,
        script,
        store,
        tx,
        cancel,
    }
}

impl Harness {
    async fn tick(&self) {
        self.tx.send(OrchestratorEvent::ForceRefresh).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    async fn state(&self) -> StateResponse {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(OrchestratorEvent::QueryState { reply })
            .await
            .unwrap();
        rx.await.unwrap()
    }

    async fn until(&self, what: &str, mut cond: impl FnMut(&Self) -> bool) {
        for _ in 0..100 {
            if cond(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    async fn idle(&self) {
        // Let pending events settle.
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn has(labels: &[String], label: &str) -> bool {
    labels.iter().any(|l| l == label)
}

// ---------------------------------------------------------------------------
// Admission (design §3.1)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn todo_is_moved_to_in_progress_and_dispatched_as_development() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(1, "d", &["Todo", "type/feature"]);
    let h = start(api.clone(), settings(), 5);
    h.until("dispatch", |h| h.script.launches_of(1) == 1).await;
    assert_eq!(h.script.launches()[0].stage, Some(Stage::InProgress));
    let labels = api.labels(1);
    assert!(
        has(&labels, "In Progress") && !has(&labels, "Todo"),
        "{labels:?}"
    );
    assert!(has(&labels, "type/feature"));
}

#[tokio::test]
async fn blocked_failed_and_waiting_issues_get_no_harness_run() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(2, "d", &["In Progress", LABEL_BLOCKED]);
    api.add_issue(3, "d", &["doc:spec", LABEL_FAILED]);
    api.add_issue(4, "d", &["doc:spec-review"]);
    let h = start(api.clone(), settings(), 5);
    h.tick().await;
    h.idle().await;
    assert!(h.script.launches().is_empty(), "{:?}", h.script.launches());
}

#[tokio::test]
async fn spec_and_plan_runs_go_before_development() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(10, "d", &["In Progress"]);
    api.add_issue(11, "d", &["Todo"]);
    api.add_issue(12, "d", &["doc:plan"]);
    api.add_issue(13, "d", &["doc:spec"]);
    let h = start(api.clone(), settings(), 2);
    h.until("two dispatches", |h| h.script.launches().len() == 2)
        .await;
    h.idle().await;
    let first: Vec<u64> = h.script.launches().iter().map(|l| l.iid).collect();
    assert_eq!(first, vec![13, 12]);
}

#[tokio::test]
async fn several_stage_labels_raise_an_alert_and_use_the_priority_stage() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(20, "d", &["doc:spec", "In Progress"]);
    let h = start(api.clone(), settings(), 5);
    h.until("dispatch", |h| h.script.launches_of(20) == 1).await;
    assert_eq!(h.script.launches()[0].stage, Some(Stage::InProgress));
    let alerts = h.state().await.alerts;
    assert!(
        alerts
            .iter()
            .any(|a| a.issue_id == "20" && a.kind == "label_conflict"),
        "{alerts:?}"
    );
}

/// Scenario 17: merged and closed, but `In Progress` is still on the issue.
#[tokio::test]
async fn closed_issue_with_a_dispatch_label_is_not_dispatched_again() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(30, "d", &["In Progress"]);
    let mut s = settings();
    s.continuation_delays_ms = [50, 50, 50];
    let h = start(api.clone(), s, 5);
    h.script.push(
        30,
        Step::ends(RunOutcome::Finished).after(|api| {
            api.lock().issues.get_mut(&30).unwrap().closed = true;
        }),
    );
    h.until("first run", |h| h.script.launches_of(30) == 1)
        .await;
    h.idle().await;
    h.tick().await;
    h.idle().await;
    assert_eq!(h.script.launches_of(30), 1);
    let state = h.state().await;
    assert!(state.running.is_empty() && state.retrying.is_empty());
    assert!(has(&api.labels(30), "In Progress"));
}

// ---------------------------------------------------------------------------
// Failure counting (design §5.6)
// ---------------------------------------------------------------------------

/// Scenario 6: kiro-cli fails to start three times.
#[tokio::test]
async fn three_failures_in_a_stage_group_add_symphony_failed() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(40, "d", &["doc:spec"]);
    let h = start(api.clone(), settings(), 5);
    for _ in 0..3 {
        h.script.push(
            40,
            Step::ends(RunOutcome::Failed("harness command not found".into())),
        );
    }
    h.until("symphony/failed", |h| has(&h.api.labels(40), LABEL_FAILED))
        .await;
    h.idle().await;
    assert_eq!(h.script.launches_of(40), 3);
    let notes = api.note_bodies(40);
    assert!(
        notes
            .iter()
            .any(|n| n.contains("<!-- symphony:failed group=spec count=3")
                && n.contains("harness command not found")),
        "{notes:?}"
    );
    let state = h.state().await;
    assert!(state.running.is_empty() && state.retrying.is_empty());
    // Not dispatched again while the label stays.
    h.tick().await;
    h.idle().await;
    assert_eq!(h.script.launches_of(40), 3);
    assert_eq!(h.store.load("40").failures(stage::StageGroup::Spec), 3);
}

#[tokio::test]
async fn removing_symphony_failed_resets_the_counters_and_dispatches_again() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(41, "d", &["In Progress"]);
    let h = start(api.clone(), settings(), 5);
    for _ in 0..3 {
        h.script
            .push(41, Step::ends(RunOutcome::Failed("refusal".into())));
    }
    h.until("symphony/failed", |h| has(&h.api.labels(41), LABEL_FAILED))
        .await;
    h.idle().await;
    api.act_as("alice", |api| api.edit_labels(41, &[], &[LABEL_FAILED]));
    h.tick().await;
    h.until("dispatched again", |h| h.script.launches_of(41) == 4)
        .await;
    assert_eq!(h.store.load("41").failures(stage::StageGroup::Dev), 0);
}

#[tokio::test]
async fn transient_errors_retry_without_counting() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(42, "d", &["In Progress"]);
    let h = start(api.clone(), settings(), 5);
    for _ in 0..4 {
        h.script.push(
            42,
            Step::ends(RunOutcome::Transient(
                "Your connection was interrupted".into(),
            )),
        );
    }
    h.until("five runs", |h| h.script.launches_of(42) == 5)
        .await;
    assert!(!has(&api.labels(42), LABEL_FAILED));
    assert_eq!(h.store.load("42").failures(stage::StageGroup::Dev), 0);
}

#[tokio::test]
async fn the_same_command_timing_out_twice_counts_one_failure() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(43, "d", &["In Progress"]);
    let mut s = settings();
    s.continuation_delays_ms = [20, 20, 20];
    let h = start(api.clone(), s, 5);
    h.script
        .push(43, Step::ends(RunOutcome::Finished).timing_out("pnpm e2e"));
    h.script
        .push(43, Step::ends(RunOutcome::Finished).timing_out("pnpm e2e"));
    h.until("third run", |h| h.script.launches_of(43) == 3)
        .await;
    let rec = h.store.load("43");
    assert_eq!(rec.failures(stage::StageGroup::Dev), 1);
    assert!(rec
        .last_reason(stage::StageGroup::Dev)
        .unwrap()
        .contains("pnpm e2e"));
}

#[tokio::test]
async fn a_stalled_run_is_cancelled_and_counted() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(44, "d", &["doc:plan"]);
    let h = start_with(api.clone(), settings(), 5, 200);
    h.script.push(
        44,
        Step::ends(RunOutcome::Finished).holding(Duration::from_secs(30)),
    );
    h.until("dispatch", |h| h.script.launches_of(44) == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    h.tick().await;
    h.until("retried", |h| h.script.launches_of(44) == 2).await;
    let rec = h.store.load("44");
    assert_eq!(rec.failures(stage::StageGroup::Plan), 1);
    assert!(rec
        .last_reason(stage::StageGroup::Plan)
        .unwrap()
        .contains("stall"));
}

// ---------------------------------------------------------------------------
// Lost login (design §5.6, scenario 7)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn lost_login_pauses_all_dispatch_without_counting_failures() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(50, "d", &["In Progress"]);
    api.add_issue(51, "d", &["In Progress"]);
    let h = start(api.clone(), settings(), 5);
    // 51 is running when 50's harness reports the lost login.
    h.until("both running", |h| h.script.launches().len() == 2)
        .await;
    h.script.push(
        52,
        Step::ends(RunOutcome::Finished), // never used while paused
    );
    // 50 fails to start the next time: login lost.
    h.script.push(
        50,
        Step::ends(RunOutcome::LoginLost(
            "harness exited (code Some(1)); stderr tail: error: You are not logged in".into(),
        )),
    );
    // End 50's current run so the scripted one starts.
    api.act_as("alice", |api| api.edit_labels(50, &[LABEL_BLOCKED], &[]));
    h.tick().await;
    h.until("50 released", |h| {
        h.script
            .outcomes
            .lock()
            .unwrap()
            .iter()
            .any(|(i, _)| *i == 50)
    })
    .await;
    api.act_as("alice", |api| api.edit_labels(50, &[], &[LABEL_BLOCKED]));
    h.tick().await;
    h.until("login lost", |h| h.script.launches_of(50) == 2)
        .await;
    h.idle().await;
    let state = h.state().await;
    assert!(state.dispatch_paused.is_some(), "{state:?}");
    assert!(state.alerts.iter().any(|a| a.kind == "login_lost"));
    // 51 was cancelled and not counted.
    h.until("51 cancelled", |_| {
        api.lock().issues.contains_key(&51) && {
            let o = h.script.outcomes.lock().unwrap();
            o.iter()
                .any(|(i, out)| *i == 51 && *out == RunOutcome::Cancelled)
        }
    })
    .await;
    h.idle().await;
    assert_eq!(h.store.load("51").failures(stage::StageGroup::Dev), 0);
    assert_eq!(h.store.load("50").failures(stage::StageGroup::Dev), 0);
    // Nothing is dispatched while paused; the probe ("false") keeps it paused.
    api.add_issue(52, "d", &["doc:spec"]);
    h.tick().await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    h.tick().await;
    h.idle().await;
    assert_eq!(h.script.launches_of(52), 0);
    assert!(h.state().await.dispatch_paused.is_some());
    // The inbox "resume" button.
    h.tx.send(OrchestratorEvent::ResumeDispatch).await.unwrap();
    h.until("dispatch resumed", |h| h.script.launches_of(52) == 1)
        .await;
    let state = h.state().await;
    assert!(state.dispatch_paused.is_none());
    assert!(!state.alerts.iter().any(|a| a.kind == "login_lost"));
}

#[tokio::test]
async fn a_successful_login_check_resumes_dispatch() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(53, "d", &["doc:spec"]);
    let mut s = settings();
    s.login_check_command = "true".to_string();
    let h = start(api.clone(), s, 5);
    h.script.push(
        53,
        Step::ends(RunOutcome::LoginLost("You are not logged in".into())),
    );
    h.until("paused", |h| h.script.launches_of(53) == 1).await;
    h.idle().await;
    assert!(h.state().await.dispatch_paused.is_some());
    tokio::time::sleep(Duration::from_millis(150)).await;
    h.tick().await; // runs the probe
    h.until("resumed and dispatched", |h| h.script.launches_of(53) == 2)
        .await;
    assert!(h.state().await.dispatch_paused.is_none());
}

// ---------------------------------------------------------------------------
// Post-run label check and changes during a run (design §3.2, scenarios 8,
// 10, 11)
// ---------------------------------------------------------------------------

/// Scenario 11: the spec agent jumps straight to Todo.
#[tokio::test]
async fn an_illegal_stage_change_by_the_agent_is_rolled_back_and_counted() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(60, "d", &["doc:spec"]);
    let h = start(api.clone(), settings(), 5);
    h.script.push(
        60,
        Step::ends(RunOutcome::Finished).after(|api| {
            api.edit_labels(60, &["Todo"], &["doc:spec"]);
        }),
    );
    h.until("rolled back", |h| {
        h.store.load("60").failures(stage::StageGroup::Spec) == 1
    })
    .await;
    let labels = api.labels(60);
    assert!(
        has(&labels, "doc:spec") && !has(&labels, "Todo"),
        "{labels:?}"
    );
    let notes = api.note_bodies(60);
    assert!(
        notes
            .iter()
            .any(|n| n.contains("<!-- symphony:illegal-transition") && n.contains("Todo")),
        "{notes:?}"
    );
    // The spec stage runs again (failure retry).
    h.until("spec runs again", |h| h.script.launches_of(60) == 2)
        .await;
    assert_eq!(h.script.launches()[1].stage, Some(Stage::Spec));
}

#[tokio::test]
async fn allowed_hand_offs_and_changes_by_people_are_kept() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(61, "d", &["doc:spec"]);
    api.add_issue(62, "d", &["doc:plan"]);
    let h = start(api.clone(), settings(), 5);
    // The agent hands the spec to review: allowed.
    h.script.push(
        61,
        Step::ends(RunOutcome::Finished).after(|api| {
            api.edit_labels(61, &["doc:spec-review"], &["doc:spec"]);
        }),
    );
    // A person moves the plan issue back to spec during the run.
    h.script.push(
        62,
        Step::ends(RunOutcome::Finished).after(|api| {
            api.act_as("alice", |api| {
                api.edit_labels(62, &["doc:spec"], &["doc:plan"])
            });
        }),
    );
    h.until("both finished", |h| {
        h.script.outcomes.lock().unwrap().len() == 2
    })
    .await;
    h.idle().await;
    assert!(has(&api.labels(61), "doc:spec-review"));
    assert!(has(&api.labels(62), "doc:spec"));
    assert_eq!(h.store.load("61").failures(stage::StageGroup::Spec), 0);
    assert_eq!(h.store.load("62").failures(stage::StageGroup::Plan), 0);
    for iid in [61, 62] {
        assert!(!api
            .note_bodies(iid)
            .iter()
            .any(|n| n.contains("illegal-transition")));
    }
}

/// Scenario 10: closed, moved out of the stage, or blocked while running.
#[tokio::test]
async fn changes_during_a_run_cancel_it_within_one_poll_without_counting() {
    let api = Arc::new(MemoryFlowApi::default());
    for iid in [63, 64, 65] {
        api.add_issue(iid, "d", &["In Progress"]);
    }
    let h = start(api.clone(), settings(), 5);
    h.until("three running", |h| h.script.launches().len() == 3)
        .await;
    api.act_as("alice", |api| {
        api.lock().issues.get_mut(&63).unwrap().closed = true;
        api.edit_labels(64, &["doc:plan-review"], &["In Progress"]);
        api.edit_labels(65, &[LABEL_BLOCKED], &[]);
    });
    h.tick().await;
    h.until("all cancelled", |h| {
        h.script
            .outcomes
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, o)| *o == RunOutcome::Cancelled)
            .count()
            == 3
    })
    .await;
    h.idle().await;
    let state = h.state().await;
    assert!(state.running.is_empty(), "{:?}", state.running);
    assert!(state.retrying.is_empty(), "{:?}", state.retrying);
    for iid in ["63", "64", "65"] {
        assert_eq!(h.store.load(iid).failures(stage::StageGroup::Dev), 0);
    }
    assert!(
        has(&api.labels(64), "doc:plan-review"),
        "kept the person's change"
    );
}

/// Scenario 8: GitLab returns 5xx.
#[tokio::test]
async fn gitlab_errors_skip_the_poll_and_leave_running_work_alone() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(66, "d", &["In Progress"]);
    let h = start(api.clone(), settings(), 5);
    h.until("running", |h| h.script.launches_of(66) == 1).await;
    api.add_issue(67, "d", &["doc:spec"]);
    api.lock().fail_next = 1_000;
    h.tick().await;
    h.tick().await;
    h.idle().await;
    let state = h.state().await;
    assert_eq!(state.running.len(), 1, "running work is untouched");
    assert_eq!(h.script.launches_of(67), 0);
    assert!(h.script.outcomes.lock().unwrap().is_empty());
    api.lock().fail_next = 0;
    h.tick().await;
    h.until("dispatch after recovery", |h| h.script.launches_of(67) == 1)
        .await;
    assert_eq!(h.store.load("66").failures(stage::StageGroup::Dev), 0);
}

// ---------------------------------------------------------------------------
// Gates (design §3.4, §6.1, scenarios 12 and 13)
// ---------------------------------------------------------------------------

const INTENT: &str = "## 目标\n导出报表\n## 验收标准\n- [ ] 可以导出 CSV\n";
const SPEC: &str = "<!-- symphony:spec -->\n## 方案\n异步导出\n";
const TASKS: &str = "<!-- symphony:tasks -->\n1. #71 导出接口\n";

/// Issue with an intent, a spec comment, a Task list and one child Task,
/// all approved.
fn approved_issue(api: &MemoryFlowApi, approvals: &MemoryApprovalSource, iid: u64, stage: &str) {
    api.add_issue(iid, INTENT, &[stage]);
    api.post_note(iid, SPEC);
    api.post_note(iid, TASKS);
    let child = ChildTask {
        iid: iid + 100,
        title: "导出接口".into(),
        closed: false,
    };
    api.lock().children.insert(iid, vec![child.clone()]);
    approvals.approve(iid, stage::Gate::G1, INTENT);
    approvals.approve(iid, stage::Gate::G2, SPEC);
    approvals.approve(
        iid,
        stage::Gate::G3,
        &symphony_platform::flow::approvals::g3_anchor(TASKS, &[child]),
    );
}

fn gated(approvals: Arc<MemoryApprovalSource>) -> Opts {
    Opts {
        approvals,
        ..Opts::default()
    }
}

/// web-platform changes labels with the same token as the agent: a
/// send-back recorded by web-platform during the run is kept (design §3.5).
#[tokio::test]
async fn a_send_back_recorded_by_web_platform_during_a_run_is_kept() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    approved_issue(&api, &approvals, 76, "In Progress");
    let h = start_opts(api.clone(), gated(approvals.clone()));
    let recorder = approvals.clone();
    h.script.push(
        76,
        Step::ends(RunOutcome::Finished).after(move |api| {
            recorder.human_action(76, "sent_back");
            api.edit_labels(76, &["doc:plan"], &["In Progress"]);
        }),
    );
    h.until("run finished", |h| {
        h.script.outcomes.lock().unwrap().len() == 1
    })
    .await;
    h.idle().await;
    assert!(has(&api.labels(76), "doc:plan"), "{:?}", api.labels(76));
    assert_eq!(h.store.load("76").failures(stage::StageGroup::Dev), 0);
    assert!(!api
        .note_bodies(76)
        .iter()
        .any(|n| n.contains("illegal-transition")));
}

#[tokio::test]
async fn approved_issues_are_dispatched_and_ticking_criteria_keeps_the_approval() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    approved_issue(&api, &approvals, 70, "Todo");
    // Ticking an acceptance criterion does not change the anchor.
    api.lock().issues.get_mut(&70).unwrap().description = INTENT.replace("[ ]", "[x]");
    let h = start_opts(api.clone(), gated(approvals));
    h.until("dispatch", |h| h.script.launches_of(70) == 1).await;
}

/// Scenario 12: someone adds Todo by hand, there is no G3 approval.
#[tokio::test]
async fn todo_without_g3_is_blocked_and_reported() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    api.add_issue(72, INTENT, &["Todo"]);
    approvals.approve(72, stage::Gate::G1, INTENT);
    let h = start_opts(api.clone(), gated(approvals));
    h.until("blocked", |h| has(&h.api.labels(72), LABEL_BLOCKED))
        .await;
    h.idle().await;
    assert_eq!(h.script.launches_of(72), 0);
    let labels = api.labels(72);
    assert!(has(&labels, "Todo"), "not rolled back: {labels:?}");
    let notes = api.note_bodies(72);
    assert!(
        notes
            .iter()
            .any(|n| n.contains("<!-- symphony:approval-blocked gates=G2,G3 -->")),
        "{notes:?}"
    );
    let alerts = h.state().await.alerts;
    assert!(alerts
        .iter()
        .any(|a| a.issue_id == "72" && a.kind == "approval_mismatch"));
}

/// Scenario 13: the intent was edited after G3.
#[tokio::test]
async fn intent_changed_after_g3_blocks_development_without_rollback() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    approved_issue(&api, &approvals, 73, "In Progress");
    api.lock().issues.get_mut(&73).unwrap().description =
        format!("{INTENT}\n## 新增\n顺便做 PDF\n");
    let h = start_opts(api.clone(), gated(approvals.clone()));
    h.until("blocked", |h| has(&h.api.labels(73), LABEL_BLOCKED))
        .await;
    assert_eq!(h.script.launches_of(73), 0);
    assert!(has(&api.labels(73), "In Progress"));
    assert!(approvals.invalidations.lock().unwrap().is_empty());
    assert!(api
        .note_bodies(73)
        .iter()
        .any(|n| n.contains("gates=G1 -->") && n.contains("审批后内容被修改")));
}

#[tokio::test]
async fn a_lapsed_gate_before_spec_or_plan_sends_the_issue_back_to_review() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    // Spec dispatch, intent edited after G1.
    api.add_issue(74, INTENT, &["doc:spec"]);
    approvals.approve(74, stage::Gate::G1, "old intent");
    // Plan dispatch, spec comment edited after G2.
    api.add_issue(75, INTENT, &["doc:plan"]);
    api.post_note(75, &format!("{SPEC}\n改成同步导出"));
    approvals.approve(75, stage::Gate::G1, INTENT);
    approvals.approve(75, stage::Gate::G2, SPEC);
    let h = start_opts(api.clone(), gated(approvals.clone()));
    h.until("both sent back", |h| {
        has(&h.api.labels(74), "doc:intent-review") && has(&h.api.labels(75), "doc:spec-review")
    })
    .await;
    assert!(!has(&api.labels(74), "doc:spec"));
    assert!(!has(&api.labels(75), "doc:plan"));
    assert!(h.script.launches().is_empty());
    let inv = approvals.invalidations.lock().unwrap().clone();
    assert!(inv.contains(&(74, stage::Gate::G1)) && inv.contains(&(75, stage::Gate::G2)));
    assert!(api
        .note_bodies(75)
        .iter()
        .any(|n| n.contains("<!-- symphony:gate-reverted gate=G2 -->")));
}

#[tokio::test]
async fn a_fast_track_label_counts_only_when_a_g3_approver_added_it() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    let mut records = ApprovalRecords {
        track: "full".into(),
        ..ApprovalRecords::default()
    };
    records.approvers.insert("G3".into(), vec!["alice".into()]);
    for iid in [76, 77] {
        approvals.set(iid, records.clone());
        api.add_issue(iid, INTENT, &["Todo"]);
    }
    api.act_as("alice", |api| api.edit_labels(76, &["hotfix"], &[]));
    // The token's account (the agent) cannot fast-track.
    api.edit_labels(77, &["hotfix"], &[]);
    let mut opts = gated(approvals);
    opts.settings.fast_labels = vec!["hotfix".into()];
    let h = start_opts(api.clone(), opts);
    h.until("76 dispatched, 77 blocked", |h| {
        h.script.launches_of(76) == 1 && has(&h.api.labels(77), LABEL_BLOCKED)
    })
    .await;
    assert_eq!(h.script.launches_of(77), 0);
}

#[tokio::test]
async fn new_approvals_reset_the_failure_budget() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    approved_issue(&api, &approvals, 78, "In Progress");
    let h = start_opts(api.clone(), gated(approvals.clone()));
    for _ in 0..2 {
        h.script
            .push(78, Step::ends(RunOutcome::Failed("boom".into())));
    }
    h.until("third run", |h| h.script.launches_of(78) == 3)
        .await;
    assert_eq!(h.store.load("78").failures(stage::StageGroup::Dev), 2);
    // The intent changes, the approver accepts the change: new G1 hash.
    let new_intent = format!("{INTENT}- [ ] 支持 PDF\n");
    api.lock().issues.get_mut(&78).unwrap().description = new_intent.clone();
    approvals.approve(78, stage::Gate::G1, &new_intent);
    // End the waiting run so the next admission sees the new approvals.
    api.act_as("alice", |api| api.edit_labels(78, &[LABEL_BLOCKED], &[]));
    h.tick().await;
    h.idle().await;
    api.act_as("alice", |api| api.edit_labels(78, &[], &[LABEL_BLOCKED]));
    h.tick().await;
    h.until("dispatched after re-approval", |h| {
        h.script.launches_of(78) == 4
    })
    .await;
    assert_eq!(h.store.load("78").failures(stage::StageGroup::Dev), 0);
    assert!(!has(&api.labels(78), LABEL_FAILED));
}

#[tokio::test]
async fn development_waits_for_a_protected_default_branch() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_repo(
        "acme/app",
        MemoryRepo {
            default_branch: "main".into(),
            protected: None,
            ..MemoryRepo::default()
        },
    );
    api.add_issue(79, "d", &["In Progress"]);
    api.add_issue(80, "d", &["doc:spec"]);
    let mut opts = Opts {
        repos: vec!["acme/app".into()],
        ..Opts::default()
    };
    opts.settings.protection_check_ttl = Duration::ZERO;
    let h = start_opts(api.clone(), opts);
    h.until("spec dispatched", |h| h.script.launches_of(80) == 1)
        .await;
    h.idle().await;
    assert_eq!(h.script.launches_of(79), 0, "development needs protection");
    let alerts = h.state().await.alerts;
    assert!(
        alerts.iter().any(|a| a.kind == "branch_protection"),
        "{alerts:?}"
    );
    api.lock().repos.get_mut("acme/app").unwrap().protected = Some(ProtectedBranch {
        push_access_levels: vec![40],
    });
    h.tick().await;
    h.until("development dispatched", |h| h.script.launches_of(79) == 1)
        .await;
    assert!(!h
        .state()
        .await
        .alerts
        .iter()
        .any(|a| a.kind == "branch_protection"));
}

#[tokio::test]
async fn unreadable_approvals_hold_dispatch() {
    struct Down;
    #[async_trait]
    impl ApprovalSource for Down {
        async fn records(
            &self,
            _: &str,
            _: u64,
        ) -> Result<ApprovalRecords, symphony_platform::flow::approvals::ApprovalError> {
            Err(
                symphony_platform::flow::approvals::ApprovalError::Unavailable(
                    "connection refused".into(),
                ),
            )
        }
        async fn invalidate(
            &self,
            _: &str,
            _: u64,
            _: stage::Gate,
            _: &str,
        ) -> Result<(), symphony_platform::flow::approvals::ApprovalError> {
            Ok(())
        }
    }
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(81, "d", &["doc:spec"]);
    let h = start_opts(
        api.clone(),
        Opts {
            approvals: Arc::new(Down),
            ..Opts::default()
        },
    );
    h.tick().await;
    h.idle().await;
    assert_eq!(h.script.launches_of(81), 0);
    assert!(has(&api.labels(81), "doc:spec"));
    assert!(h
        .state()
        .await
        .alerts
        .iter()
        .any(|a| a.kind == "approvals_unavailable"));
}

// ---------------------------------------------------------------------------
// Progress and blocked questions (design §3.1, §5.6, scenario 9)
// ---------------------------------------------------------------------------

fn quick_continuations() -> FlowSettings {
    let mut s = settings();
    s.continuation_delays_ms = [20, 20, 20];
    s
}

/// Scenario 9: three runs in a row change nothing.
/// Prompt variables (design §5.3): every run knows its stage, which run of
/// the stage group it is and how many failures the group counted.
#[tokio::test]
async fn runs_carry_the_stage_run_index_and_failure_count() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(95, "d", &["Todo"]);
    api.add_issue(96, "d", &["doc:spec"]);
    let h = start(api.clone(), quick_continuations(), 5);
    h.script
        .push(95, Step::ends(RunOutcome::Failed("refusal".into())));
    h.script.push(
        95,
        Step::ends(RunOutcome::Finished).after(|api| api.post_note(95, "Task 1 done")),
    );
    h.until("third dev run", |h| h.script.launches_of(95) == 3)
        .await;
    h.until("spec run", |h| h.script.launches_of(96) == 1).await;
    let runs: Vec<(Option<Stage>, u32, u32)> = h
        .script
        .launches()
        .iter()
        .filter(|l| l.iid == 95)
        .map(|l| (l.stage, l.run_index, l.failure_count))
        .collect();
    assert_eq!(
        runs,
        vec![
            (Some(Stage::InProgress), 1, 0),
            (Some(Stage::InProgress), 2, 1),
            (Some(Stage::InProgress), 3, 1),
        ]
    );
    let spec = h
        .script
        .launches()
        .into_iter()
        .find(|l| l.iid == 96)
        .unwrap();
    assert_eq!((spec.stage, spec.run_index), (Some(Stage::Spec), 1));
    assert_eq!(h.store.load("95").runs.get("dev"), Some(&3));
}

#[tokio::test]
async fn three_runs_without_progress_count_one_failure() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(90, "d", &["In Progress"]);
    let h = start(api.clone(), quick_continuations(), 5);
    for _ in 0..3 {
        h.script.push(90, Step::ends(RunOutcome::Finished));
    }
    h.until("fourth run", |h| h.script.launches_of(90) == 4)
        .await;
    let rec = h.store.load("90");
    assert_eq!(rec.failures(stage::StageGroup::Dev), 1);
    assert!(rec
        .last_reason(stage::StageGroup::Dev)
        .unwrap()
        .contains("no progress"));
    assert_eq!(rec.no_progress_streak, 0);
}

#[tokio::test]
async fn a_run_that_pushes_or_comments_is_progress() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_repo(
        "acme/app",
        MemoryRepo {
            default_branch: "main".into(),
            protected: Some(ProtectedBranch {
                push_access_levels: vec![40],
            }),
            ..MemoryRepo::default()
        },
    );
    api.add_issue(91, "d", &["In Progress"]);
    api.post_note(
        91,
        "## Codex Workpad\n<!-- symphony:integration branch=integration/91-export -->",
    );
    let h = start_opts(
        api.clone(),
        Opts {
            settings: quick_continuations(),
            repos: vec!["acme/app".into()],
            ..Opts::default()
        },
    );
    h.script.push(91, Step::ends(RunOutcome::Finished));
    h.script.push(
        91,
        Step::ends(RunOutcome::Finished).after(|api| {
            api.lock()
                .repos
                .get_mut("acme/app")
                .unwrap()
                .branches
                .insert("integration/91-export".into(), "c1".into());
        }),
    );
    h.script.push(
        91,
        Step::ends(RunOutcome::Finished).after(|api| api.post_note(91, "Task 1 merged")),
    );
    h.script.push(91, Step::ends(RunOutcome::Finished));
    h.until("fifth run", |h| h.script.launches_of(91) == 5)
        .await;
    let rec = h.store.load("91");
    assert_eq!(rec.failures(stage::StageGroup::Dev), 0);
    assert_eq!(
        rec.no_progress_streak, 1,
        "only the last run changed nothing"
    );
}

#[tokio::test]
async fn a_comment_by_a_person_answers_a_blocked_question() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(92, "d", &["doc:plan"]);
    api.add_issue(93, "d", &["doc:plan"]);
    api.add_issue(94, "d", &["In Progress"]);
    for iid in [92, 93] {
        // The agent asked and blocked the issue.
        api.post_note(iid, "需要确认：导出是否包含已删除的数据？");
        api.edit_labels(iid, &[LABEL_BLOCKED], &[]);
    }
    api.act_as("alice", |api| api.post_note(92, "不包含"));
    api.post_note(93, "another note by the token's account");
    // Approval mismatch: answered only in the inbox.
    api.edit_labels(94, &[LABEL_BLOCKED], &[]);
    api.post_note(94, "<!-- symphony:approval-blocked gates=G1 -->\n...");
    api.act_as("alice", |api| api.post_note(94, "这样改可以吗"));
    let h = start(api.clone(), settings(), 5);
    h.until("92 unblocked and dispatched", |h| {
        h.script.launches_of(92) == 1
    })
    .await;
    h.idle().await;
    assert!(!has(&api.labels(92), LABEL_BLOCKED));
    assert!(has(&api.labels(93), LABEL_BLOCKED));
    assert!(has(&api.labels(94), LABEL_BLOCKED));
    assert_eq!(h.script.launches_of(93) + h.script.launches_of(94), 0);
}

// ---------------------------------------------------------------------------
// Merger (design §6.2, scenarios 14–16)
// ---------------------------------------------------------------------------

use symphony_platform::flow::{Commit, MergeRequest, Pipeline};

const SPEC_WITH_IMPACT: &str = "<!-- symphony:spec -->\n## 方案\n异步导出\n## 架构影响\n- [ ] docs/architecture.md §5 构建块：新增 exporter\n";

fn final_mr(project: &str, iid: u64, issue: u64, sha: &str) -> MergeRequest {
    MergeRequest {
        project: project.into(),
        iid,
        source_branch: format!("integration/{issue}-export"),
        target_branch: "main".into(),
        state: "opened".into(),
        draft: false,
        has_conflicts: false,
        sha: sha.into(),
        description: format!(
            "Tasks: #{}\n<!-- symphony:verify sha={sha} result=pass -->\nCloses #{issue}",
            issue + 100
        ),
        web_url: format!("https://gitlab.example/{project}/-/merge_requests/{iid}"),
        head_pipeline: Some(Pipeline {
            id: iid + 1000,
            sha: sha.into(),
            status: "success".into(),
        }),
    }
}

fn repo_with(mr: MergeRequest) -> MemoryRepo {
    let mut repo = MemoryRepo {
        default_branch: "main".into(),
        protected: Some(ProtectedBranch {
            push_access_levels: vec![40],
        }),
        ..MemoryRepo::default()
    };
    repo.commits.insert(
        mr.iid,
        vec![
            Commit {
                sha: "t1".into(),
                message: "test: export\n\nSymphony-Test: 201".into(),
                parents: vec!["base".into()],
            },
            Commit {
                sha: "c1".into(),
                message: "feat: export".into(),
                parents: vec!["t1".into()],
            },
        ],
    );
    repo.commit_files
        .insert("t1".into(), vec!["tests/export.rs".into()]);
    repo.commit_files.insert(
        "c1".into(),
        vec!["src/export.rs".into(), "docs/architecture.md".into()],
    );
    repo.mr_files.insert(
        mr.iid,
        vec![
            "docs/architecture.md".into(),
            "src/export.rs".into(),
            "tests/export.rs".into(),
        ],
    );
    repo.merge_requests.push(mr);
    repo
}

/// Issue in Merging with approvals, closed child Task and a final MR.
fn merging_issue(api: &MemoryFlowApi, approvals: &MemoryApprovalSource, iid: u64, repos: &[&str]) {
    api.add_issue(iid, INTENT, &["Merging"]);
    api.post_note(iid, SPEC_WITH_IMPACT);
    api.post_note(iid, TASKS);
    api.post_note(
        iid,
        &format!("## Codex Workpad\n<!-- symphony:integration branch=integration/{iid}-export -->"),
    );
    let child = ChildTask {
        iid: iid + 100,
        title: "导出接口".into(),
        closed: true,
    };
    api.lock().children.insert(iid, vec![child.clone()]);
    approvals.approve(iid, stage::Gate::G1, INTENT);
    approvals.approve(iid, stage::Gate::G2, SPEC_WITH_IMPACT);
    approvals.approve(
        iid,
        stage::Gate::G3,
        &symphony_platform::flow::approvals::g3_anchor(TASKS, &[child]),
    );
    for (n, project) in repos.iter().enumerate() {
        api.add_repo(
            project,
            repo_with(final_mr(
                project,
                3 + n as u64,
                iid,
                &format!("head{iid}{n}abcdef"),
            )),
        );
    }
}

fn merger_opts(approvals: Arc<MemoryApprovalSource>, repos: &[&str]) -> Opts {
    Opts {
        approvals,
        repos: repos.iter().map(|r| r.to_string()).collect(),
        ..Opts::default()
    }
}

fn merged(api: &MemoryFlowApi, project: &str) -> Vec<(u64, String)> {
    api.lock().repos[project].merged.clone()
}

#[tokio::test]
async fn the_merger_merges_at_the_verified_head_and_closes_the_issue() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 300, &["acme/app"]);
    let h = start_opts(api.clone(), merger_opts(approvals, &["acme/app"]));
    h.until("merged", |h| !merged(&h.api, "acme/app").is_empty())
        .await;
    assert_eq!(
        merged(&api, "acme/app"),
        vec![(3, "head3000abcdef".to_string())]
    );
    h.until("closed", |h| h.api.lock().issues[&300].closed)
        .await;
    assert!(api
        .note_bodies(300)
        .iter()
        .any(|n| n.contains("<!-- symphony:merged -->")));
    assert!(h.script.launches().is_empty(), "no harness run for Merging");
}

/// A Task MR merged into the integration branch: GitLab diffs the merge
/// commit against its first parent, so the test file shows up although the
/// merge itself changed nothing (found on a real GitLab run, P3).
fn add_task_merge(api: &MemoryFlowApi, resolved_conflict: bool) {
    let mut s = api.lock();
    let repo = s.repos.get_mut("acme/app").unwrap();
    let commits = repo.commits.get_mut(&3).unwrap();
    commits.insert(
        1,
        Commit {
            sha: "m1".into(),
            message: "Merge branch 'test/201-export' into 'integration/303-export'".into(),
            parents: vec!["base".into(), "t1".into()],
        },
    );
    if let Some(c1) = commits.iter_mut().find(|c| c.sha == "c1") {
        c1.parents = vec!["m1".into()];
    }
    repo.commit_files
        .insert("m1".into(), vec!["tests/export.rs".into()]);
    let changed_in_merge = if resolved_conflict {
        vec!["tests/export.rs".to_string()]
    } else {
        Vec::new()
    };
    repo.compares
        .insert(("t1".into(), "m1".into()), changed_in_merge);
}

#[tokio::test]
async fn merge_commits_do_not_count_as_changing_the_tests() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 303, &["acme/app"]);
    add_task_merge(&api, false);
    let h = start_opts(api.clone(), merger_opts(approvals, &["acme/app"]));
    h.until("merged", |h| !merged(&h.api, "acme/app").is_empty())
        .await;
    assert!(!api.note_bodies(303).iter().any(|n| n.contains("item=6")));
}

#[tokio::test]
async fn a_merge_that_edits_the_tests_still_counts() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 304, &["acme/app"]);
    add_task_merge(&api, true);
    let h = start_opts(api.clone(), merger_opts(approvals, &["acme/app"]));
    h.until("sent back", |h| has(&h.api.labels(304), "In Progress"))
        .await;
    assert!(api.note_bodies(304).iter().any(|n| n
        .contains("<!-- symphony:merge-check item=6 -->")
        && n.contains("tests/export.rs")));
    assert!(merged(&api, "acme/app").is_empty());
}

/// Scenario 14: a later commit changed a file the test commit wrote.
#[tokio::test]
async fn tampered_tests_send_the_issue_back_and_count() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 301, &["acme/app"]);
    {
        let mut s = api.lock();
        let repo = s.repos.get_mut("acme/app").unwrap();
        repo.commits.get_mut(&3).unwrap().push(Commit {
            sha: "c2".into(),
            message: "fix: make the test pass".into(),
            parents: vec!["c1".into()],
        });
        repo.commit_files
            .insert("c2".into(), vec!["tests/export.rs".into()]);
    }
    let h = start_opts(api.clone(), merger_opts(approvals, &["acme/app"]));
    h.until("sent back", |h| has(&h.api.labels(301), "In Progress"))
        .await;
    assert!(merged(&api, "acme/app").is_empty());
    assert!(!has(&api.labels(301), "Merging"));
    assert!(api.note_bodies(301).iter().any(|n| n
        .contains("<!-- symphony:merge-check item=6 -->")
        && n.contains("tests/export.rs")));
    assert_eq!(h.store.load("301").failures(stage::StageGroup::Dev), 1);
}

/// Scenario 15: the final MR changes AGENTS.md.
#[tokio::test]
async fn protected_paths_go_to_merge_review_until_a_person_confirms() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 302, &["acme/app"]);
    api.lock()
        .repos
        .get_mut("acme/app")
        .unwrap()
        .mr_files
        .get_mut(&3)
        .unwrap()
        .push("AGENTS.md".into());
    let h = start_opts(api.clone(), merger_opts(approvals.clone(), &["acme/app"]));
    h.until("merge review", |h| has(&h.api.labels(302), "Merge Review"))
        .await;
    assert!(merged(&api, "acme/app").is_empty());
    assert_eq!(h.store.load("302").failures(stage::StageGroup::Dev), 0);
    // The Maintainer confirms in the inbox: web-platform records the head
    // and moves the issue back to Merging.
    {
        let mut all = approvals.records.lock().unwrap();
        all.get_mut(&302)
            .unwrap()
            .merge_confirmations
            .push("head3020abcdef".into());
    }
    api.act_as("maintainer", |api| {
        api.edit_labels(302, &["Merging"], &["Merge Review"])
    });
    h.tick().await;
    h.until("merged", |h| !merged(&h.api, "acme/app").is_empty())
        .await;
}

/// Scenario 16: the final MR is behind the default branch.
#[tokio::test]
async fn a_final_mr_behind_the_default_branch_is_sent_back() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 303, &["acme/app"]);
    api.lock()
        .repos
        .get_mut("acme/app")
        .unwrap()
        .behind
        .insert(3, 2);
    let h = start_opts(api.clone(), merger_opts(approvals, &["acme/app"]));
    h.until("sent back", |h| has(&h.api.labels(303), "In Progress"))
        .await;
    assert!(api
        .note_bodies(303)
        .iter()
        .any(|n| n.contains("item=3") && n.contains("需要同步默认分支")));
}

#[tokio::test]
async fn the_merger_waits_for_a_running_pipeline() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 304, &["acme/app"]);
    let set_pipeline = |status: &str| {
        let mut s = api.lock();
        s.repos.get_mut("acme/app").unwrap().merge_requests[0]
            .head_pipeline
            .as_mut()
            .unwrap()
            .status = status.into();
    };
    set_pipeline("running");
    let h = start_opts(api.clone(), merger_opts(approvals, &["acme/app"]));
    h.tick().await;
    h.idle().await;
    assert!(merged(&api, "acme/app").is_empty());
    assert!(has(&api.labels(304), "Merging"));
    set_pipeline("success");
    h.tick().await;
    h.until("merged", |h| !merged(&h.api, "acme/app").is_empty())
        .await;
}

#[tokio::test]
async fn a_pipeline_without_a_runner_blocks_the_merge_and_names_the_choices() {
    // Found on real GitLab: with no runner, the job fails as
    // `stuck_pending_no_matching_runners`. The agent cannot fix that.
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 310, &["acme/app"]);
    {
        let mut s = api.lock();
        let repo = s.repos.get_mut("acme/app").unwrap();
        let p = repo.merge_requests[0].head_pipeline.as_mut().unwrap();
        p.id = 77;
        p.status = "failed".into();
        repo.job_failures
            .insert(77, vec!["stuck_pending_no_matching_runners".into()]);
    }
    let h = start_opts(api.clone(), merger_opts(approvals, &["acme/app"]));
    h.until("blocked", |h| has(&h.api.labels(310), LABEL_BLOCKED))
        .await;
    h.idle().await;
    assert!(merged(&api, "acme/app").is_empty());
    assert!(
        has(&api.labels(310), "Merging"),
        "not sent back to development"
    );
    let notes = api.note_bodies(310);
    let note = notes
        .iter()
        .find(|n| n.contains("<!-- symphony:merge-check item=5 -->"))
        .expect("merge-check comment");
    assert!(
        note.contains("runner") && note.contains(".gitlab-ci.yml"),
        "{note}"
    );
    assert_eq!(h.script.launches_of(310), 0);

    // A runner was added and the pipeline ran again; someone answered.
    {
        let mut s = api.lock();
        let p = s.repos.get_mut("acme/app").unwrap().merge_requests[0]
            .head_pipeline
            .as_mut()
            .unwrap();
        p.status = "success".into();
    }
    api.act_as("alice", |api| api.edit_labels(310, &[], &[LABEL_BLOCKED]));
    h.tick().await;
    h.until("merged", |h| !merged(&h.api, "acme/app").is_empty())
        .await;
}

#[tokio::test]
async fn a_head_without_its_own_pipeline_is_merged_after_a_grace_period() {
    // Found on real GitLab: after the CI configuration is deleted, the MR
    // keeps the older commit's pipeline as `head_pipeline`.
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 311, &["acme/app"]);
    {
        let mut s = api.lock();
        let p = s.repos.get_mut("acme/app").unwrap().merge_requests[0]
            .head_pipeline
            .as_mut()
            .unwrap();
        p.sha = "older0commit".into();
        p.status = "failed".into();
    }
    let h = start_opts(api.clone(), merger_opts(approvals.clone(), &["acme/app"]));
    h.tick().await;
    h.idle().await;
    h.tick().await;
    h.idle().await;
    assert!(
        merged(&api, "acme/app").is_empty(),
        "a pipeline may still start"
    );
    assert!(has(&api.labels(311), "Merging"));
    drop(h);

    let mut opts = merger_opts(approvals, &["acme/app"]);
    opts.settings.pipeline_grace = Duration::ZERO;
    let h = start_opts(api.clone(), opts);
    h.idle().await;
    h.tick().await;
    h.until("merged", |h| !merged(&h.api, "acme/app").is_empty())
        .await;
}

#[tokio::test]
async fn the_heads_own_pipeline_counts_when_gitlab_reports_an_older_one() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 312, &["acme/app"]);
    {
        let mut s = api.lock();
        let repo = s.repos.get_mut("acme/app").unwrap();
        let head = repo.merge_requests[0].sha.clone();
        let p = repo.merge_requests[0].head_pipeline.as_mut().unwrap();
        p.sha = "older0commit".into();
        p.status = "failed".into();
        repo.pipelines.insert(
            head.clone(),
            Pipeline {
                id: 90,
                sha: head,
                status: "canceled".into(),
            },
        );
    }
    let h = start_opts(api.clone(), merger_opts(approvals, &["acme/app"]));
    h.until("sent back", |h| has(&h.api.labels(312), "In Progress"))
        .await;
    assert!(merged(&api, "acme/app").is_empty());
}

#[tokio::test]
async fn a_panic_on_one_issue_only_pauses_that_issue() {
    // Found on real GitLab: a panic in the merger took the whole service
    // down, and it crashed again on every restart.
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 320, &["acme/app"]);
    api.add_issue(321, INTENT, &["Todo"]);
    api.lock().panic_on_notes = Some(320);
    // Gate checks have their own tests.
    let open = || {
        let mut o = merger_opts(approvals.clone(), &["acme/app"]);
        o.approvals = Arc::new(OpenApprovalSource);
        o
    };
    let h = start_opts(api.clone(), open());
    h.until("the other issue runs", |h| h.script.launches_of(321) == 1)
        .await;
    h.tick().await;
    h.idle().await;
    h.tick().await;
    h.idle().await;
    assert_eq!(api.lock().panics, 1, "not retried right away");
    assert!(merged(&api, "acme/app").is_empty());
    let alerts = h.state().await.alerts;
    let alert = alerts
        .iter()
        .find(|a| a.issue_id == "320" && a.kind == "internal_error")
        .unwrap_or_else(|| panic!("{alerts:?}"));
    assert!(
        alert.message.contains("injected panic"),
        "{}",
        alert.message
    );
    drop(h);

    // Fixed (and restarted): the issue is handled again, the alert goes.
    api.lock().panic_on_notes = None;
    let h = start_opts(api.clone(), open());
    h.until("merged", |h| !merged(&h.api, "acme/app").is_empty())
        .await;
    assert!(!h
        .state()
        .await
        .alerts
        .iter()
        .any(|a| a.kind == "internal_error"));
}

#[tokio::test]
async fn a_paused_issue_is_retried_after_the_backoff() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 322, &["acme/app"]);
    api.lock().panic_on_notes = Some(322);
    let mut opts = merger_opts(approvals, &["acme/app"]);
    opts.settings.panic_retry_after = Duration::ZERO;
    let h = start_opts(api.clone(), opts);
    h.until("panicked", |h| h.api.lock().panics >= 1).await;
    h.tick().await;
    h.until("retried", |h| h.api.lock().panics >= 2).await;
}

#[tokio::test]
async fn evidence_tasks_and_architecture_impact_are_checked() {
    type Breaker = fn(&MemoryFlowApi, u64, &str);
    let cases: [(u64, &str, &str, Breaker); 3] = [
        // Evidence for an older head.
        (305, "acme/a", "4", |api, iid, repo| {
            api.lock().repos.get_mut(repo).unwrap().merge_requests[0].description =
                format!("<!-- symphony:verify sha=0ldsha1 result=pass -->\nCloses #{iid}");
        }),
        // An open child Task.
        (306, "acme/b", "7", |api, iid, _| {
            api.lock().children.get_mut(&iid).unwrap()[0].closed = false;
        }),
        // The architecture document was not changed.
        (307, "acme/c", "8", |api, _, repo| {
            api.lock()
                .repos
                .get_mut(repo)
                .unwrap()
                .mr_files
                .insert(3, vec!["src/export.rs".into(), "tests/export.rs".into()]);
        }),
    ];
    for (iid, repo, item, breaker) in cases {
        let api = Arc::new(MemoryFlowApi::default());
        let approvals = Arc::new(MemoryApprovalSource::default());
        merging_issue(&api, &approvals, iid, &[repo]);
        breaker(&api, iid, repo);
        let h = start_opts(api.clone(), merger_opts(approvals, &[repo]));
        h.until("sent back", |h| has(&h.api.labels(iid), "In Progress"))
            .await;
        assert!(
            api.note_bodies(iid)
                .iter()
                .any(|n| n.contains(&format!("item={item} -->"))),
            "{iid}: {:?}",
            api.note_bodies(iid)
        );
        assert!(merged(&api, repo).is_empty());
    }
}

#[tokio::test]
async fn a_failed_merge_in_one_repository_keeps_the_merged_ones() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 308, &["acme/be", "acme/fe"]);
    api.lock()
        .repos
        .get_mut("acme/fe")
        .unwrap()
        .fail_merge
        .push(4);
    let h = start_opts(api.clone(), merger_opts(approvals, &["acme/be", "acme/fe"]));
    h.until("sent back", |h| has(&h.api.labels(308), "In Progress"))
        .await;
    assert_eq!(merged(&api, "acme/be").len(), 1);
    assert!(merged(&api, "acme/fe").is_empty());
    assert!(api
        .note_bodies(308)
        .iter()
        .any(|n| n.contains("已经合并、保留不动的") && n.contains("acme/be !3")));
    assert!(!api.lock().issues[&308].closed);
}

#[tokio::test]
async fn approvals_that_changed_block_the_merge() {
    let api = Arc::new(MemoryFlowApi::default());
    let approvals = Arc::new(MemoryApprovalSource::default());
    merging_issue(&api, &approvals, 309, &["acme/app"]);
    api.lock().issues.get_mut(&309).unwrap().description = "changed".into();
    let h = start_opts(api.clone(), merger_opts(approvals, &["acme/app"]));
    h.until("blocked", |h| has(&h.api.labels(309), LABEL_BLOCKED))
        .await;
    assert!(merged(&api, "acme/app").is_empty());
    assert!(has(&api.labels(309), "Merging"));
}

// ---------------------------------------------------------------------------
// Read-only stages (design §5.5)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn discarded_changes_of_a_read_only_run_are_reported_on_the_issue() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(95, "d", &["doc:spec"]);
    let h = start(api.clone(), settings(), 5);
    h.script.push(
        95,
        Step::ends(RunOutcome::Finished)
            .discarding("primary: src/lib.rs")
            .after(|api| api.edit_labels(95, &["doc:spec-review"], &["doc:spec"])),
    );
    h.until("comment", |h| {
        h.api
            .note_bodies(95)
            .iter()
            .any(|n| n.contains("<!-- symphony:discarded -->") && n.contains("src/lib.rs"))
    })
    .await;
    assert_eq!(h.store.load("95").failures(stage::StageGroup::Spec), 0);
}

// ---------------------------------------------------------------------------
// Harness token (design §6.1): the harness acts as its own account
// ---------------------------------------------------------------------------

fn with_harness_user(user: &str) -> FlowSettings {
    FlowSettings {
        harness_user: Some(user.to_string()),
        ..settings()
    }
}

#[tokio::test]
async fn the_harness_account_s_illegal_label_change_is_rolled_back() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(90, "d", &["doc:spec"]);
    let h = start(api.clone(), with_harness_user("kiro-bot"), 5);
    h.script.push(
        90,
        Step::ends(RunOutcome::Finished).after(|api| {
            api.act_as("kiro-bot", |api| {
                api.edit_labels(90, &["Todo"], &["doc:spec"])
            });
        }),
    );
    h.until("rolled back", |h| {
        h.store.load("90").failures(stage::StageGroup::Spec) == 1
    })
    .await;
    assert!(has(&api.labels(90), "doc:spec"), "{:?}", api.labels(90));
}

#[tokio::test]
async fn notes_by_the_harness_account_do_not_answer_questions() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(91, "d", &["doc:spec", LABEL_BLOCKED]);
    api.act_as("kiro-bot", |api| api.post_note(91, "我自己回答"));
    let h = start(api.clone(), with_harness_user("kiro-bot"), 5);
    h.tick().await;
    h.idle().await;
    assert_eq!(h.script.launches_of(91), 0);
    assert!(has(&api.labels(91), LABEL_BLOCKED));
}

#[tokio::test]
async fn development_waits_while_the_harness_account_is_above_developer() {
    let api = Arc::new(MemoryFlowApi::default());
    let mut repo = MemoryRepo {
        default_branch: "main".into(),
        protected: Some(ProtectedBranch {
            push_access_levels: vec![40],
        }),
        ..MemoryRepo::default()
    };
    repo.members.insert("kiro-bot".into(), 40);
    api.add_repo("acme/app", repo);
    api.add_issue(92, "d", &["In Progress"]);
    let mut opts = Opts {
        repos: vec!["acme/app".into()],
        settings: with_harness_user("kiro-bot"),
        ..Opts::default()
    };
    opts.settings.protection_check_ttl = Duration::ZERO;
    let h = start_opts(api.clone(), opts);
    h.tick().await;
    h.idle().await;
    assert_eq!(h.script.launches_of(92), 0);
    let alerts = h.state().await.alerts;
    assert!(
        alerts
            .iter()
            .any(|a| a.kind == "branch_protection" && a.message.contains("kiro-bot")),
        "{alerts:?}"
    );
    api.lock()
        .repos
        .get_mut("acme/app")
        .unwrap()
        .members
        .insert("kiro-bot".into(), 30);
    h.tick().await;
    h.until("development dispatched", |h| h.script.launches_of(92) == 1)
        .await;
}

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
use symphony_platform::flow::{IssueStateStore, MemoryFlowApi};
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
}

impl Step {
    fn ends(outcome: RunOutcome) -> Self {
        Self {
            outcome,
            hold: Duration::ZERO,
            agent: None,
            timed_out: Vec::new(),
        }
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
            stage: req.stage,
            attempt: req.attempt,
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

fn start(api: Arc<MemoryFlowApi>, settings: FlowSettings, max_agents: usize) -> Harness {
    start_with(api, settings, max_agents, 300_000)
}

fn start_with(
    api: Arc<MemoryFlowApi>,
    settings: FlowSettings,
    max_agents: usize,
    stall_timeout_ms: i64,
) -> Harness {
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
        store: store.clone(),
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
async fn blocked_failed_waiting_and_merging_issues_get_no_harness_run() {
    let api = Arc::new(MemoryFlowApi::default());
    api.add_issue(2, "d", &["In Progress", LABEL_BLOCKED]);
    api.add_issue(3, "d", &["doc:spec", LABEL_FAILED]);
    api.add_issue(4, "d", &["doc:spec-review"]);
    api.add_issue(5, "d", &["Merging"]);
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

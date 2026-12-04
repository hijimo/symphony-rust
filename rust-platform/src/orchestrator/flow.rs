//! Requirement-flow policy of the orchestrator (design §3.1–§3.4, §5.6).
//!
//! Active only when a [`FlowContext`] is set (GitLab). Without it the
//! orchestrator keeps its generic tracker behaviour.
//!
//! - Admission before every dispatch: stage, `symphony/blocked` and
//!   `symphony/failed`, `Todo` → `In Progress`.
//! - After every run: failure counting per stage group, transient retries,
//!   login loss, continuation.

use std::any::Any;
use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::FutureExt;
use serde::Serialize;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::retry::{compute_retry_delay, release_claim, schedule_retry, RetrySchedule};
use super::scheduler::{is_active_state, is_terminal_state};
use super::Orchestrator;
use crate::agent::runner::{AgentIssue, RunOutcome, RunReport};
use crate::flow::approvals::{self, ApprovalRecords, ApprovalSource, InvalidGate};
use crate::flow::merger::{self, MergeDecision};
use crate::flow::{fingerprint, FlowApi, FlowIssue, IssueStateStore, LabelAction};
use crate::models::{normalize_state, CancelReason, CodexEventUpdate, Issue, RetryKind};
use crate::stage::{Stage, StageGroup, StageRun, LABEL_BLOCKED, LABEL_FAILED};

/// Alert kind of a panic while handling one issue.
pub const PANIC_ALERT: &str = "internal_error";

/// Comment marker of Symphony's failure notice.
pub const FAILED_MARKER: &str = "<!-- symphony:failed";
/// Comment marker of discarded local changes after a read-only run.
pub const DISCARDED_MARKER: &str = "<!-- symphony:discarded -->";

/// Tunables of the flow (design §5.2, §5.6).
#[derive(Debug, Clone)]
pub struct FlowSettings {
    pub max_consecutive_failures: u32,
    pub max_no_progress_runs: u32,
    /// Continuation delay after 0, 1 and 2+ runs without progress.
    pub continuation_delays_ms: [u64; 3],
    /// Run while dispatch is paused for a lost login.
    pub login_check_command: String,
    pub login_check_interval: Duration,
    /// Environment of the login check (same as the harness).
    pub login_check_env: Vec<(String, String)>,
    /// Labels that put an issue on the fast track when a G3 approver adds
    /// them (design §3.1).
    pub fast_labels: Vec<String>,
    /// How long a branch protection check result is reused.
    pub protection_check_ttl: Duration,
    /// Changed paths that send a final MR to Merge Review (design §6.2).
    pub protected_paths: Vec<String>,
    /// Account of the harness token (`SYMPHONY_HARNESS_USER`), when the
    /// harness does not use the project token (design §6.1). Its label
    /// changes and comments are the agent's, like the token user's.
    pub harness_user: Option<String>,
    /// How long the merger waits for a pipeline of a new head when the
    /// project has had pipelines before (design §6.2 item 5).
    pub pipeline_grace: Duration,
    /// After a panic while handling an issue, how long the issue is left
    /// alone before Symphony tries it again.
    pub panic_retry_after: Duration,
}

impl Default for FlowSettings {
    fn default() -> Self {
        Self {
            max_consecutive_failures: 3,
            max_no_progress_runs: 3,
            continuation_delays_ms: [1_000, 30_000, 120_000],
            login_check_command: "kiro-cli whoami".to_string(),
            login_check_interval: Duration::from_secs(300),
            login_check_env: Vec::new(),
            fast_labels: Vec::new(),
            protection_check_ttl: Duration::from_secs(300),
            protected_paths: merger::DEFAULT_PROTECTED_PATHS
                .iter()
                .map(|p| p.to_string())
                .collect(),
            harness_user: None,
            pipeline_grace: Duration::from_secs(600),
            panic_retry_after: Duration::from_secs(1800),
        }
    }
}

impl FlowContext {
    /// Accounts whose actions are the agent's: the token user and, with a
    /// harness token, its account.
    pub fn agent_users(&self, token_user: &str) -> Vec<String> {
        let mut v = vec![token_user.to_string()];
        if let Some(h) = self
            .settings
            .harness_user
            .as_ref()
            .filter(|h| !h.is_empty())
        {
            if h != token_user {
                v.push(h.clone());
            }
        }
        v
    }
}

/// Everything the flow needs besides the tracker.
pub struct FlowContext {
    pub api: Arc<dyn FlowApi>,
    pub approvals: Arc<dyn ApprovalSource>,
    pub store: Arc<IssueStateStore>,
    /// GitLab project path of the issues.
    pub project: String,
    /// Writable repositories (project paths) whose default branch must be
    /// protected before development starts (design §6.1).
    pub repos: Vec<String>,
    pub settings: FlowSettings,
}

/// One run to start (the harness worker or a test double).
pub struct LaunchRequest {
    pub issue: AgentIssue,
    pub attempt: Option<u32>,
    /// Requirement-flow stage of the run; `None` outside the flow.
    pub run: Option<StageRun>,
    pub cancel: CancellationToken,
    pub events: mpsc::Sender<CodexEventUpdate>,
}

/// Starts runs. Production uses `AgentRunner`; tests script outcomes.
#[async_trait]
pub trait RunLauncher: Send + Sync {
    async fn launch(&self, req: LaunchRequest) -> RunReport;
}

/// Something people should look at (shown in the web inbox).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Alert {
    /// Empty for system-wide alerts.
    pub issue_id: String,
    pub kind: String,
    pub message: String,
    pub since: String,
}

/// Decision taken before a dispatch.
#[derive(Debug)]
pub(super) enum Admission {
    /// Start a harness run for this issue (state updated, e.g. Todo → In Progress).
    Run(Box<Issue>, Option<StageRun>),
    /// Merging: run the merger (design §6), no harness.
    Merge(Box<FlowIssue>),
    /// Not dispatchable now; leave it alone until it changes.
    Skip(String),
    /// Temporarily impossible (GitLab trouble, paused); try again later.
    Hold(String),
}

fn iid_of(issue_id: &str) -> Option<u64> {
    issue_id.trim_start_matches('#').parse().ok()
}

impl Orchestrator {
    /// Enable the requirement flow (GitLab).
    pub fn set_flow(&mut self, flow: Arc<FlowContext>) {
        self.flow = Some(flow);
    }

    /// Replace how runs are started (tests).
    pub fn set_launcher(&mut self, launcher: Arc<dyn RunLauncher>) {
        self.launcher = Some(launcher);
    }

    pub(super) fn set_alert(&mut self, issue_id: &str, kind: &str, message: String) {
        let key = (issue_id.to_string(), kind.to_string());
        let since = self
            .alerts
            .get(&key)
            .map(|a| a.since.clone())
            .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
        self.alerts.insert(
            key,
            Alert {
                issue_id: issue_id.to_string(),
                kind: kind.to_string(),
                message,
                since,
            },
        );
    }

    pub(super) fn clear_alert(&mut self, issue_id: &str, kind: &str) {
        self.alerts
            .remove(&(issue_id.to_string(), kind.to_string()));
    }

    pub(super) fn alert_rows(&self) -> Vec<Alert> {
        self.alerts.values().cloned().collect()
    }

    /// Admission check before a dispatch (design §3.1, §3.4). A panic
    /// pauses only this issue (`internal_error` alert); others continue.
    pub(super) async fn admit(&mut self, issue: &Issue) -> Admission {
        if let Some(at) = self.panicked.get(&issue.id) {
            let retry_after = self
                .flow
                .as_ref()
                .map_or(Duration::ZERO, |f| f.settings.panic_retry_after);
            if at.elapsed() < retry_after {
                return Admission::Skip("paused after a panic".into());
            }
        }
        match AssertUnwindSafe(self.admit_unguarded(issue))
            .catch_unwind()
            .await
        {
            Ok(admission) => {
                if self.panicked.remove(&issue.id).is_some() {
                    self.clear_alert(&issue.id, PANIC_ALERT);
                }
                admission
            }
            Err(payload) => {
                self.on_panic(&issue.id, "派发前核对", payload);
                Admission::Skip("panicked".into())
            }
        }
    }

    /// The merger with the same panic isolation as admission.
    pub(super) async fn run_merger(&mut self, issue: FlowIssue) {
        let issue_id = issue.iid.to_string();
        if let Err(payload) = AssertUnwindSafe(self.run_merger_unguarded(issue))
            .catch_unwind()
            .await
        {
            self.on_panic(&issue_id, "合并器", payload);
        }
    }

    /// End-of-run handling with the same panic isolation as admission.
    pub(super) async fn on_worker_report(&mut self, issue_id: &str, report: RunReport) {
        if let Err(payload) = AssertUnwindSafe(self.on_worker_report_unguarded(issue_id, report))
            .catch_unwind()
            .await
        {
            // The run already left `running`; free the claim so the issue
            // is admitted (and paused) like any other.
            release_claim(&mut self.state, issue_id);
            self.on_panic(issue_id, "运行结束后的处理", payload);
        }
    }

    /// Log, remember and alert a panic while handling one issue.
    fn on_panic(&mut self, issue_id: &str, during: &str, payload: Box<dyn Any + Send>) {
        let what = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".to_string());
        tracing::error!(issue_id, during, panic = %what, "panic while handling an issue; pausing it");
        self.panicked.insert(issue_id.to_string(), Instant::now());
        let minutes = self
            .flow
            .as_ref()
            .map_or(0, |f| f.settings.panic_retry_after.as_secs() / 60);
        self.set_alert(
            issue_id,
            PANIC_ALERT,
            format!(
                "Symphony 在{during}时出错，已暂停处理 #{issue_id}，{minutes} 分钟后或重启后重试，其他需求不受影响：{what}"
            ),
        );
    }

    async fn admit_unguarded(&mut self, issue: &Issue) -> Admission {
        let Some(flow) = self.flow.clone() else {
            return Admission::Run(Box::new(issue.clone()), None);
        };
        if let Some(reason) = &self.dispatch_paused {
            return Admission::Hold(format!("dispatch paused: {reason}"));
        }
        let Some(iid) = iid_of(&issue.id) else {
            return Admission::Skip(format!("not a GitLab issue id: {}", issue.id));
        };
        let fresh = match flow.api.issue(iid).await {
            Ok(i) => i,
            Err(e) => return Admission::Hold(e.to_string()),
        };
        if fresh.closed {
            return Admission::Skip("issue is closed".into());
        }
        let stages = Stage::all_in_labels(&fresh.labels);
        if stages.len() > 1 {
            let labels: Vec<&str> = stages.iter().map(|s| s.label()).collect();
            self.set_alert(
                &issue.id,
                "label_conflict",
                format!(
                    "{} carries several stage labels ({}); handled as {}",
                    issue.identifier,
                    labels.join(", "),
                    stages[0].label()
                ),
            );
        } else {
            self.clear_alert(&issue.id, "label_conflict");
        }
        let Some(stage) = fresh.stage() else {
            return Admission::Skip("no stage label".into());
        };
        if !stage.is_harness() && stage != Stage::Merging {
            return Admission::Skip(format!("{} waits for people", stage.label()));
        }

        // Failure budget (design §5.6).
        let record = flow.store.load(&issue.id);
        if fresh.has_label(LABEL_FAILED) {
            if !record.failed_label_set {
                flow.store.update(&issue.id, |r| r.failed_label_set = true);
            }
            return Admission::Skip("symphony/failed".into());
        }
        if record.failed_label_set {
            tracing::info!(issue_id = %issue.id, "symphony/failed was removed; failure counters reset");
            flow.store.update(&issue.id, |r| r.reset_failures());
        } else if let Some(group) = stage.group() {
            if record.failures(group) >= flow.settings.max_consecutive_failures {
                // Labelling failed earlier; try again.
                self.mark_failed(&flow, iid, &issue.id, group).await;
                return Admission::Skip("failure budget exhausted".into());
            }
        }

        let mut fresh = fresh;
        if fresh.has_label(LABEL_BLOCKED) {
            if !self.try_unblock(&flow, &fresh).await {
                return Admission::Skip("symphony/blocked".into());
            }
            fresh
                .labels
                .retain(|l| !l.eq_ignore_ascii_case(LABEL_BLOCKED));
        }

        if stage == Stage::Merging {
            // The merger handles Merging; never a harness run.
            return Admission::Merge(Box::new(fresh));
        }

        // Approvals (design §3.4): labels alone never authorize a stage.
        if let Err(hold) = self.check_gates(&flow, &fresh, stage).await {
            return hold;
        }

        // Branch protection before development (design §6.1).
        if matches!(stage, Stage::Todo | Stage::InProgress) {
            if let Err(why) = self.check_protection(&flow).await {
                return Admission::Hold(why);
            }
        }

        let mut admitted = issue.clone();
        let mut run_stage = stage;
        if stage == Stage::Todo {
            if let Err(e) = flow.api.set_stage(iid, Stage::InProgress).await {
                return Admission::Hold(format!("Todo -> In Progress failed: {e}"));
            }
            run_stage = Stage::InProgress;
        }
        admitted.state = normalize_state(run_stage.label());
        admitted.labels = fresh.labels.iter().map(|l| l.to_lowercase()).collect();
        // Progress fingerprint before the run (design §5.6).
        let before = fingerprint::compute(flow.api.as_ref(), iid, &flow.repos)
            .await
            .map_err(|e| tracing::warn!(iid, error = %e, "progress fingerprint unavailable"))
            .ok();
        flow.store.update(&issue.id, |r| r.fingerprint = before);
        // Prompt variables of the run (design §5.3).
        let group = run_stage.group().unwrap_or(StageGroup::Dev);
        let rec = flow.store.update(&issue.id, |r| {
            *r.runs.entry(group.as_str().to_string()).or_default() += 1;
        });
        let run = StageRun {
            stage: run_stage,
            run_index: rec.runs.get(group.as_str()).copied().unwrap_or(1),
            failure_count: rec.failures(group),
        };
        Admission::Run(Box::new(admitted), Some(run))
    }

    /// Answering a blocked question in GitLab (design §3.1): a note by
    /// someone other than the token's account after `symphony/blocked` was
    /// added lifts the label. Approval mismatches wait for the inbox.
    async fn try_unblock(&mut self, flow: &FlowContext, issue: &FlowIssue) -> bool {
        let iid = issue.iid;
        let Some(user) = self.token_user(flow).await else {
            return false;
        };
        let (events, notes) = match (flow.api.label_events(iid).await, flow.api.notes(iid).await) {
            (Ok(e), Ok(n)) => (e, n),
            _ => return false,
        };
        let Some(blocked_at) = events
            .iter()
            .rev()
            .find(|e| e.action == LabelAction::Add && e.label.eq_ignore_ascii_case(LABEL_BLOCKED))
            .map(|e| e.created_at)
        else {
            return false;
        };
        let window = blocked_at - chrono::Duration::seconds(60);
        if notes
            .iter()
            .any(|n| n.created_at >= window && n.body.contains(approvals::APPROVAL_BLOCKED_MARKER))
        {
            return false;
        }
        let agents = flow.agent_users(&user);
        let Some(answer) = notes
            .iter()
            .find(|n| !n.system && n.created_at > blocked_at && !agents.contains(&n.author))
        else {
            return false;
        };
        tracing::info!(iid, by = %answer.author, "blocked question answered in GitLab; removing symphony/blocked");
        flow.api.remove_labels(iid, &[LABEL_BLOCKED]).await.is_ok()
    }

    /// Update the no-progress streak after a finished run; `Some(reason)`
    /// when it reached the limit and counts as a failure.
    async fn check_progress(&mut self, flow: &FlowContext, issue_id: &str) -> Option<String> {
        let iid = iid_of(issue_id)?;
        let before = flow.store.load(issue_id).fingerprint?;
        let after = match fingerprint::compute(flow.api.as_ref(), iid, &flow.repos).await {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(issue_id, error = %e, "progress check skipped");
                return None;
            }
        };
        let limit = flow.settings.max_no_progress_runs.max(1);
        let rec = flow.store.update(issue_id, |r| {
            if before == after {
                r.no_progress_streak += 1;
            } else {
                r.no_progress_streak = 0;
            }
        });
        if rec.no_progress_streak < limit {
            return None;
        }
        flow.store.update(issue_id, |r| r.no_progress_streak = 0);
        Some(format!("no progress in {limit} consecutive runs"))
    }

    /// Gate check of one admission. `Err` carries the admission to return.
    async fn check_gates(
        &mut self,
        flow: &FlowContext,
        issue: &FlowIssue,
        stage: Stage,
    ) -> Result<ApprovalRecords, Admission> {
        let issue_id = issue.iid.to_string();
        let Some(user) = self.token_user(flow).await else {
            return Err(Admission::Hold("token user unknown".into()));
        };
        let records = match flow.approvals.records(&flow.project, issue.iid).await {
            Ok(r) => {
                self.clear_alert("", "approvals_unavailable");
                r
            }
            Err(e) => {
                self.set_alert(
                    "",
                    "approvals_unavailable",
                    format!("无法读取审批记录，暂停派发：{e}"),
                );
                return Err(Admission::Hold(e.to_string()));
            }
        };
        // New approvals reset the failure budget (design §5.6).
        let key = records.key();
        flow.store.update(&issue_id, |r| {
            if r.approvals_key.as_deref() != Some(key.as_str()) {
                if r.approvals_key.is_some() {
                    r.reset_failures();
                }
                r.approvals_key = Some(key.clone());
            }
        });
        let invalid = approvals::check(
            flow.api.as_ref(),
            &records,
            issue,
            stage,
            &flow.settings.fast_labels,
            &flow.agent_users(&user),
        )
        .await
        .map_err(|e| Admission::Hold(e.to_string()))?;
        if invalid.is_empty() {
            self.clear_alert(&issue_id, "approval_mismatch");
            return Ok(records);
        }
        self.on_invalid_gates(flow, issue, stage, &invalid).await;
        Err(Admission::Skip(format!("gates do not hold: {invalid:?}")))
    }

    /// Design §3.4: before Spec/Plan the issue goes back to the review of
    /// the first failing gate (later approvals lapse); before development
    /// it gets `symphony/blocked` and waits for the approver.
    async fn on_invalid_gates(
        &mut self,
        flow: &FlowContext,
        issue: &FlowIssue,
        stage: Stage,
        invalid: &[InvalidGate],
    ) {
        let iid = issue.iid;
        let describe = |g: &InvalidGate| {
            let what = match g.gate {
                crate::stage::Gate::G1 => "intent（issue 描述）",
                crate::stage::Gate::G2 => "spec 评论",
                crate::stage::Gate::G3 => "Task 清单和子 Task",
            };
            let why = if g.reason == "missing" {
                "没有有效的审批记录"
            } else {
                "审批后内容被修改"
            };
            format!("- {}：{what}{why}", g.gate.as_str())
        };
        let list: Vec<String> = invalid.iter().map(describe).collect();
        let gates: Vec<&str> = invalid.iter().map(|g| g.gate.as_str()).collect();
        if stage.is_read_only() {
            let first = invalid[0].gate;
            let review = first.review_stage();
            tracing::warn!(iid, gate = first.as_str(), "gate lapsed; back to review");
            if let Err(e) = flow.api.set_stage(iid, review).await {
                tracing::warn!(iid, error = %e, "moving back to review failed");
                return;
            }
            if let Err(e) = flow
                .approvals
                .invalidate(&flow.project, iid, first, "content changed after approval")
                .await
            {
                tracing::warn!(iid, error = %e, "invalidating approvals failed");
            }
            let body = format!(
                "{} gate={} -->\nSymphony 没有派发 {} 阶段：\n{}\n\n已退回 `{}`，{} 及之后的审批一并失效，需要重新审批。",
                approvals::GATE_REVERTED_MARKER,
                first.as_str(),
                stage.label(),
                list.join("\n"),
                review.label(),
                first.as_str(),
            );
            let _ = flow.api.comment(iid, &body).await;
        } else {
            tracing::warn!(iid, gates = ?gates, "approved content changed; blocking development");
            if let Err(e) = flow.api.add_labels(iid, &[LABEL_BLOCKED]).await {
                tracing::warn!(iid, error = %e, "adding symphony/blocked failed");
                return;
            }
            let body = format!(
                "{} gates={} -->\nSymphony 暂停开发阶段：\n{}\n\n审批人在收件箱中选择\"接受变更\"（按新内容重新审批）或\"退回到 Spec / Plan\"。",
                approvals::APPROVAL_BLOCKED_MARKER,
                gates.join(","),
                list.join("\n"),
            );
            let _ = flow.api.comment(iid, &body).await;
            self.set_alert(
                &iid.to_string(),
                "approval_mismatch",
                format!("#{iid} 的审批与当前内容不一致：{}", gates.join(", ")),
            );
        }
    }

    /// Default branches of the writable repositories must be protected
    /// against developer pushes (design §6.1). Results are cached.
    async fn check_protection(&mut self, flow: &FlowContext) -> Result<(), String> {
        let ttl = flow.settings.protection_check_ttl;
        let mut problems = Vec::new();
        for repo in &flow.repos {
            if let Some((at, ok)) = self.protection_cache.get(repo) {
                if at.elapsed() < ttl {
                    if let Err(p) = ok {
                        problems.push(p.clone());
                    }
                    continue;
                }
            }
            let mut result = match flow.api.default_branch(repo).await {
                Ok(branch) => match flow.api.protected_branch(repo, &branch).await {
                    Ok(Some(p)) if p.blocks_developers() => Ok(()),
                    Ok(_) => Err(format!(
                        "{repo} 的默认分支 {branch} 未受保护，或 Developer 可以直接推送"
                    )),
                    Err(e) if e.is_transient() => return Err(e.to_string()),
                    Err(e) => Err(format!("{repo}: {e}")),
                },
                Err(e) if e.is_transient() => return Err(e.to_string()),
                Err(e) => Err(format!("{repo}: {e}")),
            };
            // The harness account must not be able to merge (design §6.1).
            if let (Ok(()), Some(h)) = (&result, flow.settings.harness_user.as_deref()) {
                result = match flow.api.member_access_level(repo, h).await {
                    Ok(Some(level)) if level <= 30 => Ok(()),
                    Ok(Some(level)) => Err(format!(
                        "harness token 账户 {h} 在 {repo} 的角色（{level}）高于 Developer"
                    )),
                    Ok(None) => Err(format!("harness token 账户 {h} 不是 {repo} 的成员")),
                    Err(e) if e.is_transient() => return Err(e.to_string()),
                    Err(e) => Err(format!("{repo}: {e}")),
                };
            }
            if let Err(p) = &result {
                problems.push(p.clone());
            }
            self.protection_cache
                .insert(repo.clone(), (Instant::now(), result));
        }
        if problems.is_empty() {
            self.clear_alert("", "branch_protection");
            Ok(())
        } else {
            let message = format!("开发阶段暂停派发：{}", problems.join("；"));
            self.set_alert("", "branch_protection", message.clone());
            Err(message)
        }
    }

    /// The merger (design §6.2): mechanical checks, then merge at the
    /// verified head SHA. Runs inside the event loop; no slot is used.
    async fn run_merger_unguarded(&mut self, issue: FlowIssue) {
        let Some(flow) = self.flow.clone() else {
            return;
        };
        let iid = issue.iid;
        let issue_id = iid.to_string();
        // 1. Approvals still hold.
        let records = match self.check_gates(&flow, &issue, Stage::Merging).await {
            Ok(r) => r,
            Err(_) => return,
        };
        let grace = flow.settings.pipeline_grace;
        let waived: Vec<String> = self
            .pipeline_absent_since
            .iter()
            .filter(|(_, since)| since.elapsed() >= grace)
            .map(|(sha, _)| sha.clone())
            .collect();
        let decision = match merger::evaluate(
            flow.api.as_ref(),
            &issue,
            &flow.repos,
            &flow.settings.protected_paths,
            &records.merge_confirmations,
            &waived,
        )
        .await
        {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(iid, error = %e, "merge checks failed to run; trying again later");
                return;
            }
        };
        match decision {
            MergeDecision::Wait(why) => tracing::info!(iid, why, "merger waits"),
            MergeDecision::WaitForPipeline { sha, why } => {
                tracing::info!(iid, why, "merger waits for a pipeline of the head");
                self.pipeline_absent_since
                    .entry(sha)
                    .or_insert_with(Instant::now);
            }
            MergeDecision::SendBack { item, reason } => {
                self.merge_send_back(&flow, iid, item, &reason, &[]).await;
            }
            MergeDecision::Block { item, reason } => {
                tracing::warn!(
                    iid,
                    item,
                    reason,
                    "merge check needs people; symphony/blocked"
                );
                let _ = flow
                    .api
                    .comment(
                        iid,
                        &format!("{} item={item} -->\n{reason}", merger::MERGE_CHECK_MARKER),
                    )
                    .await;
                if let Err(e) = flow.api.add_labels(iid, &[LABEL_BLOCKED]).await {
                    tracing::warn!(iid, error = %e, "adding symphony/blocked failed");
                }
            }
            MergeDecision::Review { paths } => {
                tracing::info!(iid, paths = ?paths, "protected paths changed; Merge Review");
                if flow.api.set_stage(iid, Stage::MergeReview).await.is_ok() {
                    let list: Vec<String> = paths.iter().map(|p| format!("- `{p}`")).collect();
                    let _ = flow
                        .api
                        .comment(
                            iid,
                            &format!(
                                "{} item=9 -->\n最终 MR 改动了受保护路径，需要项目 Maintainer 在收件箱确认后才能合并：\n{}",
                                merger::MERGE_CHECK_MARKER,
                                list.join("\n")
                            ),
                        )
                        .await;
                }
            }
            MergeDecision::Merge(mrs) => {
                let mut merged: Vec<String> = Vec::new();
                for m in &mrs {
                    if let Err(e) = flow.api.merge(&m.project, m.iid, &m.sha).await {
                        if merged.is_empty() && e.is_transient() {
                            tracing::warn!(iid, error = %e, "merge failed; trying again later");
                            return;
                        }
                        let reason = format!("合并 {} !{} 失败：{e}", m.project, m.iid);
                        self.merge_send_back(&flow, iid, 10, &reason, &merged).await;
                        return;
                    }
                    merged.push(format!("{} !{} @ {}", m.project, m.iid, m.sha));
                    tracing::info!(iid, project = %m.project, mr = m.iid, sha = %m.sha, "merged final MR");
                }
                let links: Vec<String> = mrs
                    .iter()
                    .map(|m| format!("- {} ({} @ `{}`)", m.web_url, m.project, m.sha))
                    .collect();
                let _ = flow
                    .api
                    .comment(
                        iid,
                        &format!(
                            "<!-- symphony:merged -->\nSymphony 已合并最终 MR：\n{}",
                            links.join("\n")
                        ),
                    )
                    .await;
                match flow.api.issue(iid).await {
                    Ok(i) if !i.closed => {
                        if let Err(e) = flow.api.close_issue(iid).await {
                            tracing::warn!(iid, error = %e, "closing the issue after merge failed");
                        }
                    }
                    _ => {}
                }
                flow.store.update(&issue_id, |r| r.reset_failures());
            }
        }
    }

    /// Merge check failed: back to In Progress, comment, count (design §6.2).
    async fn merge_send_back(
        &mut self,
        flow: &FlowContext,
        iid: u64,
        item: u8,
        reason: &str,
        merged: &[String],
    ) {
        tracing::warn!(iid, item, reason, "merge check failed; back to In Progress");
        if let Err(e) = flow.api.set_stage(iid, Stage::InProgress).await {
            tracing::warn!(iid, error = %e, "moving back to In Progress failed");
            return;
        }
        let merged_note = if merged.is_empty() {
            String::new()
        } else {
            format!("\n\n已经合并、保留不动的：\n- {}", merged.join("\n- "))
        };
        let _ = flow
            .api
            .comment(
                iid,
                &format!(
                    "{} item={item} -->\n合并器没有合并：{reason}{merged_note}\n\n已退回 In Progress，处理后重新提交并改为 Merging。",
                    merger::MERGE_CHECK_MARKER
                ),
            )
            .await;
        self.count_failure(
            flow,
            &iid.to_string(),
            StageGroup::Dev,
            &format!("merge check {item}: {reason}"),
        )
        .await;
    }

    /// Put `symphony/failed` on the issue with a comment (design §3.1, §5.6).
    async fn mark_failed(
        &mut self,
        flow: &FlowContext,
        iid: u64,
        issue_id: &str,
        group: StageGroup,
    ) {
        let record = flow.store.load(issue_id);
        let count = record.failures(group);
        let reason = record.last_reason(group).unwrap_or("unknown").to_string();
        let body = format!(
            "{FAILED_MARKER} group={} count={count} -->\n\
             Symphony 停止派发：{} 阶段组连续失败 {count} 次。最近一次失败：{reason}\n\n\
             在收件箱中重试、退回或取消；去掉 `{LABEL_FAILED}` 也会清零计数并重新派发。",
            group.as_str(),
            group.as_str(),
        );
        match flow.api.add_labels(iid, &[LABEL_FAILED]).await {
            Ok(()) => {
                if let Err(e) = flow.api.comment(iid, &body).await {
                    tracing::warn!(issue_id, error = %e, "failed to post the failure comment");
                }
                flow.store.update(issue_id, |r| r.failed_label_set = true);
                tracing::warn!(
                    issue_id,
                    group = group.as_str(),
                    count,
                    "stage group failed; symphony/failed added"
                );
            }
            Err(e) => {
                tracing::warn!(issue_id, error = %e, "failed to add symphony/failed; retrying on the next poll");
            }
        }
    }

    /// Count a failure; returns true when the budget is now exhausted.
    pub(super) async fn count_failure(
        &mut self,
        flow: &FlowContext,
        issue_id: &str,
        group: StageGroup,
        reason: &str,
    ) -> bool {
        let rec = flow.store.update(issue_id, |r| {
            r.add_failure(group, reason);
        });
        let count = rec.failures(group);
        tracing::warn!(
            issue_id,
            group = group.as_str(),
            count,
            reason,
            "run failed"
        );
        if count >= flow.settings.max_consecutive_failures {
            if let Some(iid) = iid_of(issue_id) {
                self.mark_failed(flow, iid, issue_id, group).await;
            }
            return true;
        }
        false
    }

    /// Stop all dispatch until the login works again (design §5.6).
    pub(super) fn pause_dispatch(&mut self, reason: &str) {
        if self.dispatch_paused.is_none() {
            tracing::error!(reason, "kiro-cli login lost; pausing all dispatch");
        }
        self.dispatch_paused = Some(reason.to_string());
        self.set_alert(
            "",
            "login_lost",
            format!("kiro-cli 登录失效，已停止全部派发：{reason}"),
        );
        for entry in self.state.running.values_mut() {
            if entry.cancel_sent_at.is_none() {
                entry.cancel_token.cancel();
                entry.cancel_sent_at = Some(Instant::now());
                entry.cancel_reason = Some(CancelReason::LoginLost);
            }
        }
        self.last_login_probe = Some(Instant::now());
    }

    pub(super) fn resume_dispatch(&mut self, why: &str) {
        if self.dispatch_paused.take().is_some() {
            tracing::info!(why, "resuming dispatch");
            self.clear_alert("", "login_lost");
            self.tick_timer = Some(super::scheduler::schedule_immediate_tick(&self.event_tx));
        }
    }

    /// Start the periodic login check while paused.
    pub(super) fn maybe_probe_login(&mut self) {
        let Some(flow) = self.flow.clone() else {
            return;
        };
        if self.dispatch_paused.is_none() || self.login_probe_running {
            return;
        }
        if self
            .last_login_probe
            .is_some_and(|t| t.elapsed() < flow.settings.login_check_interval)
        {
            return;
        }
        self.login_probe_running = true;
        self.last_login_probe = Some(Instant::now());
        let tx = self.event_tx.clone();
        let cmd = flow.settings.login_check_command.clone();
        let env = flow.settings.login_check_env.clone();
        tokio::spawn(async move {
            let mut c = if env.is_empty() {
                crate::proxy::proxy_command("bash")
            } else {
                crate::proxy::proxy_command_with_env("bash", &env)
            };
            c.args(["-lc", &cmd])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true);
            let ok = matches!(
                tokio::time::timeout(Duration::from_secs(60), c.status()).await,
                Ok(Ok(s)) if s.success()
            );
            let _ = tx
                .send(crate::models::OrchestratorEvent::LoginProbe { ok })
                .await;
        });
    }

    pub(super) fn on_login_probe(&mut self, ok: bool) {
        self.login_probe_running = false;
        if ok {
            self.resume_dispatch("login check succeeded");
        } else {
            tracing::warn!("login check failed; dispatch stays paused");
        }
    }

    /// Handle the end of a run (design §5.6).
    async fn on_worker_report_unguarded(&mut self, issue_id: &str, report: RunReport) {
        let Some(entry) = self.state.running.remove(issue_id) else {
            return;
        };
        self.state.codex_totals.add_runtime(entry.started_at);
        if let Some(workspace_mgr) = &self.workspace_mgr {
            if let Err(e) = workspace_mgr.delete_lock_sidecar(issue_id).await {
                tracing::warn!(issue_id, error = %e, "failed to delete worker lock sidecar");
            }
        }
        let Some(flow) = self.flow.clone() else {
            match report.outcome {
                RunOutcome::Finished => {
                    self.continue_or_release(issue_id, &entry.identifier, 1_000)
                        .await
                }
                RunOutcome::Failed(e) | RunOutcome::Transient(e) | RunOutcome::LoginLost(e) => self
                    .schedule_failure_retry(issue_id, &entry.identifier, entry.retry_attempt, &e),
                RunOutcome::Cancelled => self.schedule_failure_retry(
                    issue_id,
                    &entry.identifier,
                    entry.retry_attempt,
                    "agent run cancelled",
                ),
            }
            return;
        };
        self.state
            .completed
            .insert(issue_id.to_string(), Instant::now());
        let identifier = entry.identifier.clone();
        let group = entry.stage.and_then(|s| s.group());

        if let RunOutcome::LoginLost(reason) = &report.outcome {
            self.pause_dispatch(reason);
            release_claim(&mut self.state, issue_id);
            return;
        }
        if entry.cancel_reason == Some(CancelReason::LoginLost) {
            release_claim(&mut self.state, issue_id);
            return;
        }

        if !report.discarded_changes.is_empty() {
            if let Some(iid) = iid_of(issue_id) {
                let list: Vec<String> = report
                    .discarded_changes
                    .iter()
                    .map(|c| format!("- `{c}`"))
                    .collect();
                let body = format!(
                    "{DISCARDED_MARKER}\n{} 阶段是只读的，Symphony 丢弃了这次运行留下的本地改动：\n{}",
                    entry.stage.map_or("spec/plan", |s| s.label()),
                    list.join("\n")
                );
                let _ = flow.api.comment(iid, &body).await;
            }
        }

        // Counted failures of this run.
        let mut failures: Vec<String> = Vec::new();
        if let Some(reason) = self.check_transition(&flow, issue_id, &entry).await {
            failures.push(reason);
        }
        for cmd in &report.timed_out_commands {
            let rec = flow.store.load(issue_id);
            if rec.last_timed_out_command.as_deref() == Some(cmd.as_str()) {
                failures.push(format!(
                    "terminal command hit the runtime limit twice: {cmd}"
                ));
                flow.store
                    .update(issue_id, |r| r.last_timed_out_command = None);
            } else {
                let cmd = cmd.clone();
                flow.store
                    .update(issue_id, |r| r.last_timed_out_command = Some(cmd));
            }
        }
        let mut transient = None;
        if report.outcome == RunOutcome::Finished
            && entry.cancel_reason.is_none()
            && failures.is_empty()
        {
            if let Some(reason) = self.check_progress(&flow, issue_id).await {
                failures.push(reason);
            }
        }
        match &report.outcome {
            RunOutcome::Cancelled if entry.cancel_reason == Some(CancelReason::Stall) => {
                failures.push(format!(
                    "no activity for {} ms (stall)",
                    self.stall_timeout_ms
                ));
            }
            RunOutcome::Failed(reason) => failures.push(reason.clone()),
            RunOutcome::Transient(reason) => transient = Some(reason.clone()),
            _ => {}
        }

        let mut exhausted = false;
        if let Some(group) = group {
            for reason in &failures {
                exhausted |= self.count_failure(&flow, issue_id, group, reason).await;
            }
        }
        if exhausted || entry.cancel_reason == Some(CancelReason::StateChanged) {
            release_claim(&mut self.state, issue_id);
            return;
        }
        if let Some(reason) = failures.first().or(transient.as_ref()) {
            let reason = reason.clone();
            self.schedule_failure_retry(issue_id, &identifier, entry.retry_attempt, &reason);
            return;
        }
        if report.outcome != RunOutcome::Finished {
            // Cancelled for another reason (shutdown): nothing to continue.
            release_claim(&mut self.state, issue_id);
            return;
        }
        let streak = flow.store.load(issue_id).no_progress_streak as usize;
        let delays = flow.settings.continuation_delays_ms;
        let delay = delays[streak.min(delays.len() - 1)];
        self.continue_or_release(issue_id, &identifier, delay).await;
    }

    /// Username of the token's account, fetched once.
    async fn token_user(&mut self, flow: &FlowContext) -> Option<String> {
        if self.token_user.is_none() {
            match flow.api.current_user().await {
                Ok(u) => self.token_user = Some(u),
                Err(e) => tracing::warn!(error = %e, "failed to read the token user"),
            }
        }
        self.token_user.clone()
    }

    /// Post-run label check (design §3.2): the harness may only make its
    /// own stage changes. Anything else it did is rolled back and counted.
    /// Changes by people are kept. GitLab errors skip the check.
    async fn check_transition(
        &mut self,
        flow: &FlowContext,
        issue_id: &str,
        entry: &crate::models::RunningEntry,
    ) -> Option<String> {
        let from = entry.stage?;
        let iid = iid_of(issue_id)?;
        let fresh = match flow.api.issue(iid).await {
            Ok(i) => i,
            Err(e) => {
                tracing::warn!(issue_id, error = %e, "post-run label check skipped");
                return None;
            }
        };
        if fresh.closed {
            return None;
        }
        let to = fresh.stage();
        let illegal_markers: Vec<&str> =
            [crate::stage::LABEL_FAILED, crate::stage::LABEL_CANCELLED]
                .into_iter()
                .filter(|l| fresh.has_label(l))
                .collect();
        let stage_ok = to.is_some_and(|t| from.harness_may_move_to(t));
        if stage_ok && illegal_markers.is_empty() {
            return None;
        }
        let user = self.token_user(flow).await?;
        let agents = flow.agent_users(&user);
        // Allow for clock skew between Symphony and GitLab.
        let since = entry.started_at_utc - chrono::Duration::seconds(30);
        // A person acted in Symphony (send back, cancel) during the run:
        // web-platform made the change with the same token (decision 45).
        if let Ok(records) = flow.approvals.records(&flow.project, iid).await {
            if records.human_action_since(since) {
                tracing::info!(
                    issue_id,
                    "label change during the run was made by a person in Symphony"
                );
                return None;
            }
        }
        let events = match flow.api.label_events(iid).await {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!(issue_id, error = %e, "post-run label check skipped");
                return None;
            }
        };
        let by_agent = |label: &str| {
            events
                .iter()
                .rev()
                .filter(|e| e.created_at >= since && e.label.eq_ignore_ascii_case(label))
                .find(|e| e.action == crate::flow::LabelAction::Add)
                .is_some_and(|e| agents.contains(&e.user))
        };
        let mut changes = Vec::new();
        if !stage_ok {
            let to_label = to.map_or("(none)", |t| t.label());
            let agent_moved = match to {
                Some(t) => by_agent(t.label()),
                // The stage label was removed: by whom?
                None => events
                    .iter()
                    .rev()
                    .filter(|e| e.created_at >= since && e.label.eq_ignore_ascii_case(from.label()))
                    .find(|e| e.action == crate::flow::LabelAction::Remove)
                    .is_some_and(|e| agents.contains(&e.user)),
            };
            if agent_moved {
                changes.push(format!("{} -> {to_label}", from.label()));
            }
        }
        let markers: Vec<&str> = illegal_markers
            .into_iter()
            .filter(|l| by_agent(l))
            .collect();
        changes.extend(markers.iter().map(|l| format!("added {l}")));
        if changes.is_empty() {
            return None;
        }
        let summary = changes.join(", ");
        tracing::warn!(issue_id, change = %summary, "illegal label change by the harness; rolling back");
        if let Err(e) = flow.api.set_stage(iid, from).await {
            tracing::warn!(issue_id, error = %e, "rolling back the stage failed");
        }
        if !markers.is_empty() {
            if let Err(e) = flow.api.remove_labels(iid, &markers).await {
                tracing::warn!(issue_id, error = %e, "removing marker labels failed");
            }
        }
        let body = format!(
            "<!-- symphony:illegal-transition from={} -->\n             Symphony 回滚了本次运行中不允许的 label 变更：{summary}。\n\n             {} 阶段的运行只能保持当前阶段，或改为：{}；`symphony/failed`、`symphony/cancelled` 只由 Symphony 设置。这次计一次失败。",
            from.label(),
            from.label(),
            crate::stage::PRIORITY
                .iter()
                .filter(|t| **t != from && from.harness_may_move_to(**t))
                .map(|t| t.label())
                .collect::<Vec<_>>()
                .join("、"),
        );
        if let Err(e) = flow.api.comment(iid, &body).await {
            tracing::warn!(issue_id, error = %e, "failed to post the rollback comment");
        }
        Some(format!("illegal label change: {summary}"))
    }

    pub(super) fn schedule_failure_retry(
        &mut self,
        issue_id: &str,
        identifier: &str,
        previous_attempt: Option<u32>,
        error: &str,
    ) {
        let attempt = previous_attempt.unwrap_or(0) + 1;
        tracing::warn!(
            issue_id,
            identifier,
            error,
            attempt,
            "scheduling failure retry"
        );
        let delay = compute_retry_delay(attempt, &RetryKind::Failure, self.max_retry_backoff_ms);
        schedule_retry(
            &mut self.state,
            RetrySchedule::new(
                issue_id,
                identifier,
                attempt,
                RetryKind::Failure,
                delay,
                Some(error.to_string()),
            ),
            &self.event_tx,
        );
    }

    /// After a normal end: schedule a continuation while the issue stays in
    /// a dispatch state, otherwise release it (design §5.3).
    pub(super) async fn continue_or_release(
        &mut self,
        issue_id: &str,
        identifier: &str,
        delay_ms: u64,
    ) {
        let Some(tracker) = self.tracker.clone() else {
            release_claim(&mut self.state, issue_id);
            return;
        };
        let fresh = match tracker
            .fetch_issue_states_by_ids(&[issue_id.to_string()])
            .await
        {
            Ok(issues) => issues.into_iter().find(|i| i.id == issue_id),
            Err(e) => {
                tracing::warn!(issue_id, error = %e, "revalidation after run failed; not continuing");
                release_claim(&mut self.state, issue_id);
                return;
            }
        };
        let Some(fresh) = fresh else {
            release_claim(&mut self.state, issue_id);
            return;
        };
        if is_terminal_state(&fresh.state, &self.dispatch_config.terminal_states) {
            if let Some(workspace_mgr) = &self.workspace_mgr {
                if let Err(e) = workspace_mgr
                    .write_terminal_marker_at(
                        issue_id,
                        identifier,
                        &fresh.state,
                        chrono::Utc::now(),
                    )
                    .await
                {
                    tracing::warn!(issue_id, error = %e, "failed to mark workspace for GC");
                }
            }
            release_claim(&mut self.state, issue_id);
            return;
        }
        let parked = fresh
            .labels
            .iter()
            .any(|l| l == LABEL_BLOCKED || l == LABEL_FAILED);
        if parked || !is_active_state(&fresh.state, &self.dispatch_config.active_states) {
            release_claim(&mut self.state, issue_id);
            return;
        }
        if self.flow.is_some() && Stage::parse(&fresh.state).is_some_and(|s| !s.is_harness()) {
            // Merging and waiting stages are not harness work.
            release_claim(&mut self.state, issue_id);
            return;
        }
        tracing::info!(issue_id, identifier, delay_ms, "scheduling continuation");
        schedule_retry(
            &mut self.state,
            RetrySchedule::new(
                issue_id,
                identifier,
                1,
                RetryKind::Continuation,
                delay_ms,
                None,
            ),
            &self.event_tx,
        );
    }
}

/// Alerts keyed by (issue id, kind).
pub(super) type AlertMap = BTreeMap<(String, String), Alert>;

/// Mark a running entry as cancelled by Symphony.
pub(super) fn cancel_entry(entry: &mut crate::models::RunningEntry, reason: CancelReason) {
    if entry.cancel_sent_at.is_none() {
        entry.cancel_token.cancel();
        entry.cancel_sent_at = Some(Instant::now());
        entry.cancel_reason = Some(reason);
    }
}

/// Labels that stop a running issue (design §11: closed, non-dispatch, blocked).
pub(super) fn parked(labels: &[String]) -> bool {
    labels
        .iter()
        .any(|l| l == LABEL_BLOCKED || l == LABEL_FAILED)
}

//! Agent Runner — full worker lifecycle for a single issue.
//!
//! Orchestrates workspace preparation, prompt construction and one harness
//! run (a single ACP prompt) for one issue attempt.
//!
//! SPEC reference: Section 10.7, Section 16.5

use std::sync::Arc;

use thiserror::Error;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::config::repos::{RepoRole, RepoSpec};
use crate::config::watcher::ConfigHolder;
use crate::prompt::{BlockerContext, IssueContext, PromptEngine, RepoContext};
use crate::workspace::repo_api::{GitlabRepoApi, RepoApi};
use crate::workspace::repos::{RepoCheckoutContext, RepoState};
use crate::workspace::{
    MultiRepoPrepare, SingleRootPrepare, WorkspaceError, WorkspaceLayout, WorkspaceManager,
    WorkspaceRunLease,
};

use super::acp_client::{AcpClient, AcpError, AcpOptions, StopReason};
use super::run_record::{Redactor, RunRecord, RunStore};
use super::{harness_env, org_rules, post_run, repo_instructions, stage_guard, validation};
use crate::models::CodexEventUpdate;

/// Errors from agent runner operations.
#[derive(Debug, Error)]
pub enum AgentError {
    #[error("workspace error: {0}")]
    Workspace(#[from] WorkspaceError),

    #[error("harness error: {0}")]
    Harness(#[from] AcpError),

    #[error("harness stopped with {0}")]
    Stopped(String),

    #[error("prompt render error: {0}")]
    PromptRender(String),

    #[error("agent run cancelled")]
    Cancelled,

    #[error("read-only repository modified: {0}")]
    ReadOnlyViolation(String),
}

impl AgentError {
    /// How the orchestrator treats this error (design §5.6).
    pub fn outcome(&self) -> RunOutcome {
        match self {
            Self::Cancelled | Self::Harness(AcpError::Cancelled) => RunOutcome::Cancelled,
            Self::Harness(e) if e.is_login_lost() => RunOutcome::LoginLost(e.to_string()),
            Self::Harness(e) if e.is_transient() => RunOutcome::Transient(e.to_string()),
            // Checkout and hook failures are mostly GitLab or network
            // trouble; they must not exhaust the failure budget.
            Self::Workspace(e) => RunOutcome::Transient(e.to_string()),
            other => RunOutcome::Failed(other.to_string()),
        }
    }
}

/// Classified end of one run.
#[derive(Debug, Clone, PartialEq)]
pub enum RunOutcome {
    /// The prompt ended normally (`end_turn`, `max_tokens`, `max_turn_requests`).
    Finished,
    /// Our cancellation token fired.
    Cancelled,
    /// Counts against the stage group's failure budget.
    Failed(String),
    /// Retried with backoff without counting.
    Transient(String),
    /// kiro-cli has no usable login; all dispatch pauses.
    LoginLost(String),
}

/// What a run tells the orchestrator.
#[derive(Debug, Clone, PartialEq)]
pub struct RunReport {
    pub outcome: RunOutcome,
    /// Terminal commands ended by `agent.max_tool_runtime_ms`, in order.
    pub timed_out_commands: Vec<String>,
    pub credit_used: f64,
    /// Local changes a read-only stage left and Symphony discarded.
    pub discarded_changes: Vec<String>,
}

impl RunReport {
    pub fn new(outcome: RunOutcome) -> Self {
        Self {
            outcome,
            timed_out_commands: Vec::new(),
            credit_used: 0.0,
            discarded_changes: Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
struct RunExtras {
    run_id: String,
    timed_out_commands: Vec<String>,
    credit_used: f64,
    context_usage_percent: Option<f64>,
    steering_documents: Vec<String>,
    documents_outside: Vec<String>,
    activity: std::collections::BTreeMap<String, u64>,
    last_message: Option<String>,
    commands: Vec<super::run_record::CommandRecord>,
    discarded_changes: Vec<String>,
    redactor: Redactor,
}

/// Build prompt repo contexts from config + marker state (design §6.1).
fn repo_contexts(
    specs: &[RepoSpec],
    states: &std::collections::BTreeMap<String, RepoState>,
) -> Vec<RepoContext> {
    specs
        .iter()
        .map(|spec| {
            let state = states.get(&spec.alias);
            RepoContext {
                alias: spec.alias.clone(),
                slug: spec.slug.clone(),
                path: state
                    .map(|s| s.path.clone())
                    .unwrap_or_else(|| spec.alias.clone()),
                role: spec.role.as_str().to_string(),
                writable: spec.writable(),
                branch: state.and_then(|s| s.branch.clone()),
                default_branch: spec.default_branch.clone(),
                merge_after: spec.merge_after.clone(),
            }
        })
        .collect()
}

/// Issue data passed to the agent runner.
///
/// This is a simplified issue model for the agent layer, decoupled from
/// the platform-specific Issue type.
#[derive(Debug, Clone)]
pub struct AgentIssue {
    pub id: String,
    pub identifier: String,
    pub title: String,
    pub description: Option<String>,
    pub priority: Option<i32>,
    pub state: String,
    pub labels: Vec<String>,
    pub url: Option<String>,
    pub branch_name: Option<String>,
    pub blocked_by: Vec<AgentBlockerRef>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

/// Blocker reference in the agent layer.
#[derive(Debug, Clone)]
pub struct AgentBlockerRef {
    pub id: Option<String>,
    pub identifier: Option<String>,
    pub state: Option<String>,
}

impl AgentIssue {
    /// Convert to prompt rendering context.
    pub fn to_prompt_context(&self) -> IssueContext {
        IssueContext {
            id: self.id.clone(),
            identifier: self.identifier.clone(),
            title: self.title.clone(),
            description: self.description.clone(),
            priority: self.priority,
            state: self.state.clone(),
            labels: self.labels.clone(),
            url: self.url.clone(),
            branch_name: self.branch_name.clone(),
            blocked_by: self
                .blocked_by
                .iter()
                .map(|b| BlockerContext {
                    id: b.id.clone(),
                    identifier: b.identifier.clone(),
                    state: b.state.clone(),
                })
                .collect(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

/// Callback trait for refreshing issue state from the tracker.
///
/// The agent runner calls this after each turn to check if the issue
/// is still active and should continue processing.
#[async_trait::async_trait]
pub trait IssueStateRefresher: Send + Sync {
    /// Fetch the current state of an issue by ID.
    /// Returns None if the issue cannot be found.
    async fn refresh_issue_state(&self, issue_id: &str) -> Result<Option<AgentIssue>, String>;

    /// Check if a state is terminal.
    fn is_terminal_state(&self, state: &str) -> bool;

    /// Check if a state is active.
    fn is_active_state(&self, state: &str) -> bool;

    /// Move the issue to `state` (used to hand off to humans after a
    /// read-only integrity violation). Default: unsupported.
    async fn set_issue_state(&self, _issue_id: &str, _state: &str) -> Result<(), String> {
        Err("state writes not supported by this refresher".to_string())
    }

    /// Whether the workpad / label operations below are available.
    fn supports_workpad(&self) -> bool {
        false
    }

    /// Read the workpad comment: `(comment_id, body)`.
    async fn fetch_workpad(&self, _issue_id: &str) -> Result<Option<(u64, String)>, String> {
        Err("workpad not supported".to_string())
    }

    /// Replace the workpad comment body.
    async fn update_workpad(&self, _comment_id: u64, _body: &str) -> Result<(), String> {
        Err("workpad not supported".to_string())
    }

    /// Add plain labels.
    async fn add_labels(&self, _issue_id: &str, _labels: &[String]) -> Result<(), String> {
        Err("labels not supported".to_string())
    }

    /// Remove plain labels.
    async fn remove_labels(&self, _issue_id: &str, _labels: &[String]) -> Result<(), String> {
        Err("labels not supported".to_string())
    }

    /// List files in a repository directory (see `Tracker::list_repo_directory`).
    async fn list_repo_directory(
        &self,
        _slug: &str,
        _path: &str,
        _git_ref: &str,
    ) -> Result<Option<Vec<crate::platform::RepoFile>>, String> {
        Err("repository listing not supported".to_string())
    }

    /// Open PR/MR for `branch` in repository `slug`.
    async fn find_open_pull_request(
        &self,
        _slug: &str,
        _branch: &str,
    ) -> Result<Option<crate::platform::PullRequestRef>, String> {
        Err("pull requests not supported".to_string())
    }

    /// User comments on a PR/MR.
    async fn list_pull_request_comments(
        &self,
        _pr: &crate::platform::PullRequestRef,
    ) -> Result<Vec<crate::platform::Comment>, String> {
        Err("pull requests not supported".to_string())
    }

    /// Write a marker-identified PR/MR comment.
    async fn upsert_pull_request_comment(
        &self,
        _pr: &crate::platform::PullRequestRef,
        _marker: &str,
        _body: &str,
        _mode: crate::platform::CommentMode,
    ) -> Result<(), String> {
        Err("pull requests not supported".to_string())
    }
}

/// Agent Runner — manages the full worker lifecycle for one issue.
///
/// Responsibilities:
/// 1. Snapshot config (isolation from hot reload)
/// 2. Ensure workspace exists
/// 3. Run before_run hook
/// 4. Write the organization rules and start the harness (`AcpClient`)
/// 5. Send one prompt; multi-turn work happens inside the harness and
///    continuation across runs is the orchestrator's job
/// 6. Stop the harness, run after_run hook and post-run checks
pub struct AgentRunner {
    /// Multi-repo remote API (Rework label events, MR close). `None` in
    /// single-repo mode or when credentials are unavailable.
    repo_api: Option<Arc<dyn RepoApi>>,
    workspace_mgr: Arc<WorkspaceManager>,
    config_holder: Arc<ConfigHolder>,
    prompt_engine: Arc<PromptEngine>,
    event_tx: mpsc::Sender<CodexEventUpdate>,
    cancel_token: CancellationToken,
    /// Requirement-flow stage of this run (design §5.3).
    stage_run: Option<crate::stage::StageRun>,
}

impl AgentRunner {
    /// Create a new AgentRunner.
    pub fn new(
        workspace_mgr: Arc<WorkspaceManager>,
        config_holder: Arc<ConfigHolder>,
        prompt_engine: Arc<PromptEngine>,
        event_tx: mpsc::Sender<CodexEventUpdate>,
        cancel_token: CancellationToken,
    ) -> Self {
        Self {
            repo_api: None,
            workspace_mgr,
            config_holder,
            prompt_engine,
            event_tx,
            cancel_token,
            stage_run: None,
        }
    }

    /// Inject the multi-repo remote API (tests use a fake).
    pub fn with_repo_api(mut self, api: Arc<dyn RepoApi>) -> Self {
        self.repo_api = Some(api);
        self
    }

    /// Stage, run index and failure count of a requirement-flow run; they
    /// select the stage prompt and fill its variables.
    pub fn with_stage_run(mut self, run: Option<crate::stage::StageRun>) -> Self {
        self.stage_run = run;
        self
    }

    /// Build the checkout context from the process environment
    /// (`GITLAB_HOST` / `GITLAB_TOKEN`, injected by web-platform at spawn).
    fn checkout_context(&self, issue: &AgentIssue) -> RepoCheckoutContext {
        let platform_host = std::env::var("GITLAB_HOST").unwrap_or_else(|_| {
            let endpoint = self.config_holder.load().service.tracker_endpoint.clone();
            endpoint
                .trim_end_matches('/')
                .trim_end_matches("/api/v4")
                .to_string()
        });
        let root = self.workspace_mgr.root().to_path_buf();
        RepoCheckoutContext {
            platform_host,
            token: std::env::var("GITLAB_TOKEN").ok().filter(|t| !t.is_empty()),
            // Outside every issue workspace (design §5.2).
            askpass_dir: root.join(".symphony").join("askpass"),
            issue_number: issue.identifier.trim_start_matches('#').to_string(),
            clone_timeout: std::time::Duration::from_secs(15 * 60),
            fetch_timeout: std::time::Duration::from_secs(3 * 60),
        }
    }

    fn repo_api_for(
        &self,
        ctx: &RepoCheckoutContext,
        primary_slug: &str,
    ) -> Option<Arc<dyn RepoApi>> {
        if let Some(api) = &self.repo_api {
            return Some(api.clone());
        }
        let token = ctx.token.as_deref()?;
        let api_base = format!("{}/api/v4", ctx.platform_host.trim_end_matches('/'));
        GitlabRepoApi::new(&api_base, token, primary_slug)
            .map(|a| Arc::new(a) as Arc<dyn RepoApi>)
            .map_err(|e| tracing::warn!(error = %e, "failed to build multi-repo API client"))
            .ok()
    }

    /// Send a liveness ping so long checkouts are not mistaken for a stall.
    fn activity_ping(&self) -> impl Fn() + Send + Sync + 'static {
        let tx = self.event_tx.clone();
        let last = Arc::new(std::sync::Mutex::new(
            std::time::Instant::now() - std::time::Duration::from_secs(60),
        ));
        move || {
            let mut guard = match last.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            // git_with_progress ticks every 30s; throttle slightly below that
            // so each tick is forwarded (stall timeout defaults to 300s).
            if guard.elapsed() >= std::time::Duration::from_secs(25) {
                *guard = std::time::Instant::now();
                let _ = tx.try_send(CodexEventUpdate {
                    event_type: Some("workspace.checkout".to_string()),
                    message: Some("repository checkout in progress".to_string()),
                    timestamp: Some(chrono::Utc::now()),
                    ..CodexEventUpdate::default()
                });
            }
        }
    }

    /// Prepare a multi-repo workspace, apply a pending Rework, and return the
    /// lease plus the repo contexts for the prompt.
    async fn prepare_multi_repo(
        &self,
        issue: &AgentIssue,
        specs: &[RepoSpec],
        run_id: &str,
        service_instance_id: &str,
    ) -> Result<
        (
            WorkspaceRunLease,
            RepoCheckoutContext,
            Vec<RepoContext>,
            std::collections::BTreeSet<String>,
        ),
        AgentError,
    > {
        let ctx = self.checkout_context(issue);
        let ping = self.activity_ping();
        let (lease, mut state) = self
            .workspace_mgr
            .prepare_multi_repo_workspace(MultiRepoPrepare {
                issue_id: &issue.id,
                issue_identifier: &issue.identifier,
                run_id,
                service_instance_id,
                checkout: &ctx,
                specs,
                on_progress: &ping,
            })
            .await?;

        if issue.state.eq_ignore_ascii_case("rework") {
            let primary = specs
                .iter()
                .find(|s| s.role == RepoRole::Primary)
                .unwrap_or(&specs[0]);
            match self.repo_api_for(&ctx, &primary.slug) {
                Some(api) => match api
                    .latest_label_add_event(&ctx.issue_number, "Rework")
                    .await
                {
                    Ok(Some(event_id)) => {
                        state = self
                            .workspace_mgr
                            .apply_rework(&lease, &ctx, specs, event_id, api.as_ref())
                            .await?;
                    }
                    Ok(None) => {
                        tracing::warn!(issue_id = %issue.id, "Rework state without an add-label event; keeping branches")
                    }
                    Err(e) => {
                        return Err(AgentError::Workspace(WorkspaceError::RepoCheckout {
                            reason: format!("failed to read Rework label events: {e}"),
                        }))
                    }
                },
                None => {
                    tracing::warn!(issue_id = %issue.id, "no GitLab credentials; Rework branch switch skipped")
                }
            }
        }

        let contexts = repo_contexts(specs, &state.repos);
        // Repositories whose refresh failed this run (stale `origin/<base>`).
        let stale = state
            .repos
            .iter()
            .filter(|(_, r)| r.last_error.is_some())
            .map(|(alias, _)| alias.clone())
            .collect();
        Ok((lease, ctx, contexts, stale))
    }

    /// Execute one complete worker attempt (SPEC Section 16.5).
    ///
    /// This is the main entry point for a worker task. It handles the full
    /// lifecycle from workspace preparation through turn execution to cleanup.
    pub async fn run_attempt(
        &self,
        issue: AgentIssue,
        attempt: Option<u32>,
        state_refresher: Arc<dyn IssueStateRefresher>,
    ) -> Result<(), AgentError> {
        let mut usage = RunExtras::default();
        self.run_attempt_inner(issue, attempt, state_refresher, &mut usage)
            .await
    }

    /// [`run_attempt`](Self::run_attempt) with the classified outcome the
    /// orchestrator needs (design §5.6).
    pub async fn run_attempt_report(
        &self,
        issue: AgentIssue,
        attempt: Option<u32>,
        state_refresher: Arc<dyn IssueStateRefresher>,
    ) -> RunReport {
        let mut extras = RunExtras::default();
        let mut record = RunRecord {
            issue_id: issue.id.clone(),
            identifier: issue.identifier.clone(),
            stage: crate::stage::Stage::parse(&issue.state).map(|s| s.label().to_string()),
            attempt,
            started_at: Some(chrono::Utc::now()),
            ..RunRecord::default()
        };
        let result = self
            .run_attempt_inner(issue, attempt, state_refresher, &mut extras)
            .await;
        let outcome = match &result {
            Ok(()) => RunOutcome::Finished,
            Err(e) => e.outcome(),
        };
        let (kind, reason) = match &outcome {
            RunOutcome::Finished => ("finished", None),
            RunOutcome::Cancelled => ("cancelled", None),
            RunOutcome::Failed(r) => ("failed", Some(r.clone())),
            RunOutcome::Transient(r) => ("transient", Some(r.clone())),
            RunOutcome::LoginLost(r) => ("login_lost", Some(r.clone())),
        };
        record.run_id = extras.run_id.clone();
        record.ended_at = Some(chrono::Utc::now());
        record.outcome = kind.to_string();
        record.reason = reason;
        record.credit_used = extras.credit_used;
        record.context_usage_percent = extras.context_usage_percent;
        record.steering_documents = std::mem::take(&mut extras.steering_documents);
        record.documents_outside = std::mem::take(&mut extras.documents_outside);
        record.activity = std::mem::take(&mut extras.activity);
        record.last_message = extras.last_message.take();
        record.commands = std::mem::take(&mut extras.commands);
        record.discarded_changes = extras.discarded_changes.clone();
        if !record.run_id.is_empty() {
            let record = extras.redactor.redact_record(record);
            if let Err(e) = RunStore::new(self.workspace_mgr.root()).write(&record) {
                tracing::warn!(issue_id = %record.issue_id, error = %e, "failed to write the run record");
            }
        }
        RunReport {
            outcome,
            timed_out_commands: extras.timed_out_commands,
            credit_used: extras.credit_used,
            discarded_changes: extras.discarded_changes,
        }
    }

    async fn run_attempt_inner(
        &self,
        issue: AgentIssue,
        attempt: Option<u32>,
        state_refresher: Arc<dyn IssueStateRefresher>,
        extras: &mut RunExtras,
    ) -> Result<(), AgentError> {
        // 0. Snapshot config at start (isolation from hot reload)
        let config_snapshot = self.config_holder.load();
        let service_config = &config_snapshot.service;

        tracing::info!(
            issue_id = %issue.id,
            identifier = %issue.identifier,
            attempt = ?attempt,
            "starting agent run attempt"
        );

        // 1. Prepare an issue-id keyed workspace and hold the issue lock for
        // the whole attempt. Layout: multi-repo, single_root (Symphony checks
        // the repository out at the root) or legacy (agent-cloned).
        let run_id = format!(
            "{}-{}-{}",
            WorkspaceManager::issue_id_path_key(&issue.id),
            attempt.unwrap_or(0),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );
        extras.run_id = run_id.clone();
        let service_instance_id = std::env::var("SYMPHONY_SERVICE_INSTANCE_ID")
            .unwrap_or_else(|_| format!("standalone-{}", std::process::id()));
        let mut specs = service_config.workspace_repos.clone();
        if !specs.is_empty()
            && self
                .workspace_mgr
                .has_legacy_workspace(&issue.id, &issue.identifier)
                .await
        {
            tracing::info!(
                issue_id = %issue.id,
                identifier = %issue.identifier,
                "existing single-repo workspace; continuing in single-repo layout (not migrated)"
            );
            specs.clear();
        }
        let single_spec = service_config.workspace_single_repo.clone();
        let mut stale_repos = std::collections::BTreeSet::new();
        let (lease, multi, layout) = if specs.is_empty() {
            let single_root = match &single_spec {
                Some(spec) => {
                    let ctx = self.checkout_context(&issue);
                    let ping = self.activity_ping();
                    self.workspace_mgr
                        .prepare_single_root_workspace(SingleRootPrepare {
                            issue_id: &issue.id,
                            issue_identifier: &issue.identifier,
                            run_id: &run_id,
                            service_instance_id: &service_instance_id,
                            checkout: &ctx,
                            spec,
                            on_progress: &ping,
                        })
                        .await?
                }
                None => None,
            };
            match single_root {
                Some(lease) => (lease, None, WorkspaceLayout::SingleRoot),
                None => {
                    let lease = self
                        .workspace_mgr
                        .prepare_issue_workspace(
                            &issue.id,
                            &issue.identifier,
                            &run_id,
                            &service_instance_id,
                        )
                        .await?;
                    (lease, None, WorkspaceLayout::Legacy)
                }
            }
        } else {
            let (lease, ctx, repos, stale) = self
                .prepare_multi_repo(&issue, &specs, &run_id, &service_instance_id)
                .await?;
            stale_repos = stale;
            (lease, Some((ctx, repos)), WorkspaceLayout::MultiRepo)
        };
        let repo_contexts: Vec<RepoContext> =
            multi.as_ref().map(|(_, r)| r.clone()).unwrap_or_default();
        let ws = &lease.workspace;
        tracing::info!(
            issue_id = %issue.id,
            identifier = %issue.identifier,
            path = %ws.path.display(),
            workspace_key = %ws.workspace_key,
            issue_id_path_key = %lease.issue_id_path_key,
            created_now = ws.created_now,
            "workspace ready"
        );

        // 2. Run before_run hook (failure is fatal)
        self.workspace_mgr.run_before_run(&ws.path).await?;

        // 2b. Self-verification pre-run (design §3.3–§3.5, §4.3).
        let single_default = single_spec.as_ref().map(|s| s.default_branch.as_str());
        let checked = post_run::writable_repos(&ws.path, layout, &repo_contexts, single_default);
        self.pre_run_cleanup(&issue, &state_refresher).await;
        self.instruction_guard(&issue, layout, &checked, &state_refresher)
            .await;
        let root = self.workspace_mgr.root().to_path_buf();
        validation::cleanup_e2e_for_issue(&root, &lease.issue_id_path_key, &run_id);
        let mut env = vec![("SYMPHONY_RUN_ID".to_string(), run_id.clone())];
        match validation::write_e2e_env(&root, &run_id, issue.description.as_deref()) {
            Ok(Some((path, problems))) if problems.is_empty() => {
                env.push((
                    "SYMPHONY_E2E_ENV_FILE".to_string(),
                    path.to_string_lossy().to_string(),
                ));
            }
            Ok(Some((_, problems))) => {
                tracing::warn!(issue_id = %issue.id, problems = ?problems, "E2E section rejected; no env file");
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(issue_id = %issue.id, error = %e, "failed to write E2E env file")
            }
        }
        let instructions = self
            .repo_instructions(
                &ws.path,
                layout,
                &repo_contexts,
                &issue,
                single_spec.as_ref(),
                &stale_repos,
            )
            .await;

        // 3. Rules, stage guards, then start the harness (design §5.1–§5.5,
        // §7.1): Symphony and organization rules, fallback repository rules
        // while a writable repository has no AGENTS.md, skills, templates.
        let stage = self
            .stage_run
            .map(|r| r.stage)
            .or_else(|| crate::stage::Stage::parse(&issue.state));
        let missing_agents = self
            .repos_without_agents(&ws.path, layout, &checked, &repo_contexts, &stale_repos)
            .await;
        let rules = org_rules::RunRules {
            project: &service_config.tracker_project_slug,
            stage,
            missing_agents: &missing_agents,
            verify_command: service_config.verify_command.as_deref(),
        };
        let org = org_rules::OrgConfig::from_env();
        if let Err(e) = org_rules::write_workspace_rules(&ws.path, &org, &rules).await {
            tracing::warn!(issue_id = %issue.id, error = %e, "failed to write the harness rules");
        }
        if layout == WorkspaceLayout::SingleRoot {
            if let Err(e) = crate::workspace::repos::write_info_exclude(&ws.path).await {
                tracing::warn!(issue_id = %issue.id, error = %e, "failed to update .git/info/exclude");
            }
        }
        let read_only = crate::stage::Stage::parse(&issue.state).is_some_and(|s| s.is_read_only());
        stage_guard::install_hooks(&checked, read_only).await;
        let start_heads = if read_only {
            stage_guard::heads(&checked).await
        } else {
            Vec::new()
        };
        // The harness's own git commands authenticate with its token through
        // Symphony's askpass helper (design §6.1), not personal helpers.
        let askpass = self
            .workspace_mgr
            .root()
            .join(".symphony")
            .join("askpass")
            .join("git-askpass.sh");
        if askpass.exists() {
            if let Some(token) = harness_env::harness_token(std::env::vars()) {
                env.extend(harness_env::git_credentials(&askpass, &token));
            }
        }
        let run_env = harness_env::current_harness_env(&env);
        extras.redactor = Redactor::from_env(&run_env);
        let options = AcpOptions::new(&service_config.harness, &ws.path, run_env);
        let mut client = match AcpClient::start(
            options,
            self.event_tx.clone(),
            self.cancel_token.child_token(),
        )
        .await
        {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(
                    issue_id = %issue.id,
                    error = %e,
                    "failed to start harness"
                );
                self.workspace_mgr.run_after_run(&ws.path).await;
                validation::remove_e2e_run(&root, &run_id);
                return Err(match e {
                    AcpError::Cancelled => AgentError::Cancelled,
                    e => AgentError::Harness(e),
                });
            }
        };

        // Approved change documents on the default branch (P2 design §4 B3).
        let change_docs = match super::change_docs::doc_target(
            &issue.identifier,
            &issue.id,
            &repo_contexts,
            single_spec.as_ref(),
            &service_config.tracker_project_slug,
        ) {
            Some(target) => super::change_docs::lookup(state_refresher.as_ref(), &target).await,
            None => crate::prompt::ChangeDocsLookup::Unknown,
        };

        // 4. One prompt per run.
        let result = self
            .run_prompt(
                &mut client,
                &issue,
                attempt,
                &repo_contexts,
                instructions.as_deref(),
                &run_id,
                &change_docs,
                layout,
            )
            .await;

        // 5. Stop the harness and run after_run hook
        client.shutdown().await;
        let usage = client.usage();
        let outside = usage.documents_outside(&ws.path);
        tracing::info!(
            issue_id = %issue.id,
            credit_used = usage.credit_used,
            context_usage_percent = ?usage.context_usage_percent,
            steering_documents = usage.steering_documents.len(),
            timed_out_commands = ?client.timed_out_commands(),
            "harness run finished"
        );
        if !outside.is_empty() {
            tracing::warn!(issue_id = %issue.id, files = ?outside, "harness loaded steering outside the workspace");
        }
        extras.credit_used = usage.credit_used;
        extras.timed_out_commands = client
            .timed_out_commands()
            .into_iter()
            .map(|c| c.command)
            .collect();
        extras.context_usage_percent = usage.context_usage_percent;
        extras.documents_outside = outside;
        extras.steering_documents = usage.steering_documents;
        extras.commands = client.command_history();
        let (activity, last_message) = client.activity();
        extras.activity = activity;
        extras.last_message = last_message;
        drop(client);
        if read_only {
            extras.discarded_changes = stage_guard::discard_changes(&checked, &start_heads).await;
            if !extras.discarded_changes.is_empty() {
                tracing::warn!(issue_id = %issue.id, changes = ?extras.discarded_changes, "read-only stage left local changes; discarded");
            }
        }
        self.workspace_mgr.run_after_run(&ws.path).await;
        validation::remove_e2e_run(&root, &run_id);

        self.instruction_guard(&issue, layout, &checked, &state_refresher)
            .await;

        // 5b. Blocked-marker recognition and the optional validation gate
        // (design §3.5). Runs for every outcome, including cancelled runs
        // and read-only violations, so a blocked marker is never lost.
        self.post_run_checks(
            &issue,
            &run_id,
            layout,
            &checked,
            service_config.validation_gate,
            &state_refresher,
        )
        .await;

        // 5b'. Plan deviation check (P2 design §4 B2); annotates only.
        // Legacy workspaces are cloned by the agent during the run, so the
        // repository location is only known now.
        let plan_repos = if layout == WorkspaceLayout::Legacy {
            post_run::writable_repos(&ws.path, layout, &repo_contexts, None)
        } else {
            checked.clone()
        };
        // The report itself only fed the AI review, which went with codex.
        let _ = self
            .plan_deviation_check(
                &issue,
                layout,
                &plan_repos,
                &repo_contexts,
                single_spec.as_ref(),
                &service_config.tracker_project_slug,
                &state_refresher,
            )
            .await;

        // 5c. Read-only integrity check *after* the agent ran (design §5.3).
        if let Some((ctx, _)) = &multi {
            let violations = self
                .workspace_mgr
                .readonly_violations(&lease, ctx, &specs)
                .await;
            if !violations.is_empty() {
                tracing::error!(
                    issue_id = %issue.id,
                    identifier = %issue.identifier,
                    violations = ?violations,
                    "read-only repository modified; handing off to Human Review"
                );
                if let Err(e) = state_refresher
                    .set_issue_state(&issue.id, "Human Review")
                    .await
                {
                    tracing::error!(issue_id = %issue.id, error = %e, "failed to move issue to Human Review");
                }
                return Err(AgentError::ReadOnlyViolation(violations.join("; ")));
            }
        }

        match result {
            Ok(()) => {
                tracing::info!(
                    issue_id = %issue.id,
                    identifier = %issue.identifier,
                    "agent run completed successfully"
                );
                Ok(())
            }
            Err(e) => {
                tracing::error!(
                    issue_id = %issue.id,
                    identifier = %issue.identifier,
                    error = %e,
                    "agent run failed"
                );
                Err(e)
            }
        }
    }

    /// Run-start cleanup (design §3.5): for runs starting in Todo / In Progress
    /// / Rework, remove the self-verification labels and rewrite old blocked
    /// markers to `blocked-cleared` before the agent starts.
    async fn pre_run_cleanup(&self, issue: &AgentIssue, refresher: &Arc<dyn IssueStateRefresher>) {
        if !refresher.supports_workpad() || !starts_development(&issue.state) {
            return;
        }
        let labels: Vec<String> = validation::ALL_LABELS
            .iter()
            .map(|l| l.to_string())
            .collect();
        if let Err(e) = refresher.remove_labels(&issue.id, &labels).await {
            tracing::warn!(issue_id = %issue.id, error = %e, "failed to remove self-verification labels");
        }
        // If old blocked markers cannot be cleared they could exempt this
        // run from the gate, so flag the issue instead (design §3.5).
        let flag_missing = || async {
            let _ = refresher
                .add_labels(
                    &issue.id,
                    &[validation::LABEL_VALIDATION_MISSING.to_string()],
                )
                .await;
        };
        match refresher.fetch_workpad(&issue.id).await {
            Ok(Some((comment_id, body))) => {
                if let Some(cleared) = validation::clear_blocked_markers(&body) {
                    if let Err(e) = refresher.update_workpad(comment_id, &cleared).await {
                        tracing::warn!(issue_id = %issue.id, error = %e, "failed to clear blocked markers");
                        flag_missing().await;
                    }
                }
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(issue_id = %issue.id, error = %e, "failed to read workpad at run start");
                flag_missing().await;
            }
        }
    }

    /// Single-repo working-branch guard (design §4.3): in single_root Codex
    /// loads `AGENTS.md` / `.codex/` from the working tree, which the agent
    /// can edit. Changes introduced by this branch are never reverted; they
    /// are flagged in the workpad so reviewers check them.
    async fn instruction_guard(
        &self,
        issue: &AgentIssue,
        layout: WorkspaceLayout,
        repos: &[post_run::CheckedRepo],
        refresher: &Arc<dyn IssueStateRefresher>,
    ) {
        if layout != WorkspaceLayout::SingleRoot || !refresher.supports_workpad() {
            return;
        }
        let Some(repo) = repos.first() else { return };
        let files = match post_run::instruction_changes(&repo.dir, &repo.default_branch).await {
            Ok(f) if f.is_empty() => return,
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(issue_id = %issue.id, error = %e, "instruction-file guard skipped");
                return;
            }
        };
        tracing::warn!(issue_id = %issue.id, files = ?files, "branch changes instruction files");
        match refresher.fetch_workpad(&issue.id).await {
            Ok(Some((comment_id, body))) => {
                if let Some(updated) = post_run::with_instruction_notice(&body, &files) {
                    if let Err(e) = refresher.update_workpad(comment_id, &updated).await {
                        tracing::warn!(issue_id = %issue.id, error = %e, "failed to write instruction-file notice");
                    }
                }
            }
            // No workpad yet: the agent creates it; the next check writes the notice.
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(issue_id = %issue.id, error = %e, "failed to read workpad for instruction-file notice")
            }
        }
    }

    /// Writable repositories whose default branch has no AGENTS.md, as
    /// workspace-relative paths (`.` for single_root). Repositories whose
    /// refresh failed this run are left out: their state is unknown.
    async fn repos_without_agents(
        &self,
        workspace: &std::path::Path,
        layout: WorkspaceLayout,
        checked: &[post_run::CheckedRepo],
        repos: &[RepoContext],
        stale: &std::collections::BTreeSet<String>,
    ) -> Vec<String> {
        let mut missing = Vec::new();
        match layout {
            WorkspaceLayout::SingleRoot => {
                if let Some(repo) = checked.first() {
                    if repo_instructions::agents_md_missing(&repo.dir, &repo.default_branch).await {
                        missing.push(".".to_string());
                    }
                }
            }
            WorkspaceLayout::MultiRepo => {
                for r in repos
                    .iter()
                    .filter(|r| r.writable && !stale.contains(&r.alias))
                {
                    if repo_instructions::agents_md_missing(
                        &workspace.join(&r.path),
                        &r.default_branch,
                    )
                    .await
                    {
                        missing.push(r.path.clone());
                    }
                }
            }
            WorkspaceLayout::Legacy => {}
        }
        missing
    }

    /// AGENTS.md block for layouts where Codex cannot load it by itself
    /// (multi-repo and legacy `repo/`). `None` for single_root.
    async fn repo_instructions(
        &self,
        workspace: &std::path::Path,
        layout: WorkspaceLayout,
        repos: &[RepoContext],
        issue: &AgentIssue,
        single: Option<&crate::config::service_config::SingleRepoSpec>,
        stale: &std::collections::BTreeSet<String>,
    ) -> Option<String> {
        let sources: Vec<repo_instructions::RepoInstructionSource> = match layout {
            WorkspaceLayout::SingleRoot => return None,
            WorkspaceLayout::MultiRepo => repos
                .iter()
                .map(|r| repo_instructions::RepoInstructionSource {
                    path: r.path.clone(),
                    slug: r.slug.clone(),
                    writable: r.writable,
                    default_branch: r.default_branch.clone(),
                    refreshed: !stale.contains(&r.alias),
                })
                .collect(),
            WorkspaceLayout::Legacy => {
                // Agent-cloned at the root: Codex loads it itself.
                if workspace.join(".git").exists() || !workspace.join("repo").join(".git").exists()
                {
                    return None;
                }
                let spec = single?;
                let ctx = self.checkout_context(issue);
                let refreshed = match crate::workspace::repos::refresh_legacy_repo(
                    &ctx,
                    &workspace.join("repo"),
                    &spec.slug,
                    &spec.default_branch,
                )
                .await
                {
                    Ok(_) => true,
                    Err(e) => {
                        tracing::warn!(error = %e, "legacy repo/: refreshing default branch failed");
                        false
                    }
                };
                vec![repo_instructions::RepoInstructionSource {
                    path: "repo".to_string(),
                    slug: spec.slug.clone(),
                    writable: true,
                    default_branch: spec.default_branch.clone(),
                    refreshed,
                }]
            }
        };
        repo_instructions::build(workspace, &sources, &repo_instructions::new_nonce()).await
    }

    /// Blocked-marker recognition (always) and the validation gate (when
    /// enabled), after the agent stopped (design §3.5).
    async fn post_run_checks(
        &self,
        issue: &AgentIssue,
        run_id: &str,
        layout: WorkspaceLayout,
        repos: &[post_run::CheckedRepo],
        gate_enabled: bool,
        refresher: &Arc<dyn IssueStateRefresher>,
    ) {
        if !refresher.supports_workpad() {
            return;
        }
        let state = match refresher.refresh_issue_state(&issue.id).await {
            Ok(Some(i)) => Some(i.state),
            _ => None,
        };
        // Humans re-scheduled the issue meanwhile: leave labels alone.
        if state
            .as_deref()
            .is_some_and(|s| is_state(s, &["todo", "rework"]))
        {
            return;
        }
        let workpad = match refresher.fetch_workpad(&issue.id).await {
            Ok(Some((_, body))) => body,
            Ok(None) => String::new(),
            Err(e) => {
                tracing::warn!(issue_id = %issue.id, error = %e, "failed to read workpad after run; skipping blocked recognition");
                let _ = refresher
                    .add_labels(
                        &issue.id,
                        &[validation::LABEL_VALIDATION_MISSING.to_string()],
                    )
                    .await;
                return;
            }
        };
        let heads = post_run::current_heads(repos).await;
        let markers = validation::blocked_markers(&workpad);
        if let Some(marker) = validation::effective_blocked_marker(&markers, run_id, &heads) {
            tracing::info!(issue_id = %issue.id, reason = %marker.reason, "blocked marker recognized");
            if let Err(e) = refresher
                .add_labels(&issue.id, &[marker.label().to_string()])
                .await
            {
                tracing::warn!(issue_id = %issue.id, error = %e, "failed to add blocked label");
            }
            return; // exempt from the gate
        }
        // A marker that is not effective must not vanish silently: either
        // this run wrote one Symphony cannot verify (HEAD of a writable
        // repository unreadable, heads or run id wrong), or - for runs that
        // started in development, whose old markers were cleared before the
        // agent started - any remaining active marker was written this run.
        let unverifiable = (heads.len() < repos.len() && markers.iter().any(|m| m.run == run_id))
            || (starts_development(&issue.state) && !markers.is_empty());
        if unverifiable {
            tracing::warn!(issue_id = %issue.id, "blocked marker of this run cannot be verified; flagging");
            let _ = refresher
                .add_labels(
                    &issue.id,
                    &[validation::LABEL_VALIDATION_MISSING.to_string()],
                )
                .await;
            return;
        }
        if !gate_enabled || layout == WorkspaceLayout::Legacy {
            return;
        }
        let started_dev = starts_development(&issue.state);
        let ended_review = state
            .as_deref()
            .is_some_and(|s| is_state(s, &["human review", "testing"]));
        if !(started_dev && ended_review) {
            return;
        }
        let ctx = self.checkout_context(issue);
        let outcome = post_run::gate_check(&workpad, repos, |dir, branch| {
            let ctx = ctx.clone();
            async move {
                crate::workspace::repos::refresh_single_root(&ctx, &dir, &branch)
                    .await
                    .is_ok()
            }
        })
        .await;
        if let post_run::GateOutcome::Failed(problems) = outcome {
            tracing::warn!(issue_id = %issue.id, problems = ?problems, "validation gate failed");
            let _ = refresher
                .add_labels(
                    &issue.id,
                    &[validation::LABEL_VALIDATION_MISSING.to_string()],
                )
                .await;
            if let Ok(Some((comment_id, body))) = refresher.fetch_workpad(&issue.id).await {
                let text = problems
                    .iter()
                    .map(|p| format!("- {p}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                if let Some(note) = post_run::with_section(&body, post_run::GATE_HEADING, &text) {
                    let _ = refresher.update_workpad(comment_id, &note).await;
                }
            }
        }
    }

    /// Compare the diff with `plan.md ## Files` when a development run
    /// handed off for review (P2 design §4 B2).
    #[allow(clippy::too_many_arguments)]
    async fn plan_deviation_check(
        &self,
        issue: &AgentIssue,
        layout: WorkspaceLayout,
        checked: &[post_run::CheckedRepo],
        repos: &[RepoContext],
        single: Option<&crate::config::SingleRepoSpec>,
        tracker_slug: &str,
        refresher: &Arc<dyn IssueStateRefresher>,
    ) -> Option<String> {
        if !refresher.supports_workpad() || !starts_development(&issue.state) {
            return None;
        }
        let ended_review = matches!(
            refresher.refresh_issue_state(&issue.id).await,
            Ok(Some(i)) if is_state(&i.state, &["human review", "testing"])
        );
        if !ended_review {
            return None;
        }
        let target = super::change_docs::doc_target(
            &issue.identifier,
            &issue.id,
            repos,
            single,
            tracker_slug,
        )?;
        let number = super::change_docs::issue_number(&issue.identifier, &issue.id)?;
        let multi_repo = layout == WorkspaceLayout::MultiRepo;
        let primary_alias = if multi_repo {
            repos
                .iter()
                .find(|r| r.role == "primary")
                .or_else(|| repos.first())
                .map(|r| r.alias.clone())
        } else {
            checked.first().map(|r| r.alias.clone())
        };
        let primary_alias = primary_alias?;
        let input = super::plan_check::PlanCheckInput {
            issue_id: &issue.id,
            issue_number: number,
            repos: checked,
            multi_repo,
            primary_alias: &primary_alias,
            primary_slug: &target.slug,
        };
        let result = super::plan_check::run(refresher.as_ref(), &input).await?;
        tracing::info!(
            issue_id = %issue.id,
            consistent = result.is_consistent(),
            unplanned = result.unplanned.len(),
            untouched = result.untouched.len(),
            "plan deviation check finished"
        );
        let prefix = if multi_repo {
            format!("{primary_alias}/")
        } else {
            String::new()
        };
        Some(super::plan_check::report(
            &result,
            &format!("{prefix}docs/changes/{number}/plan.md"),
        ))
    }

    /// Render the run's prompt and send it as the single `session/prompt`.
    #[allow(clippy::too_many_arguments)]
    async fn run_prompt(
        &self,
        client: &mut AcpClient,
        issue: &AgentIssue,
        attempt: Option<u32>,
        repos: &[RepoContext],
        repo_instructions: Option<&str>,
        run_id: &str,
        change_docs: &crate::prompt::ChangeDocsLookup,
        layout: WorkspaceLayout,
    ) -> Result<(), AgentError> {
        if self.cancel_token.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        let mut prompt = self
            .prompt_engine
            .render_with_repos_ext(
                &issue.to_prompt_context(),
                attempt,
                1,
                1,
                repos,
                &crate::prompt::RunGlobals {
                    run_id: run_id.to_string(),
                    workspace_layout: layout.as_str().to_string(),
                    change_docs: change_docs.clone(),
                    stage: self
                        .stage_run
                        .and_then(|r| r.prompt_key())
                        .map(str::to_string),
                    run_index: self.stage_run.map_or(1, |r| r.run_index),
                    failure_count: self.stage_run.map_or(0, |r| r.failure_count),
                },
            )
            .map_err(|e| AgentError::PromptRender(e.to_string()))?;
        if let Some(block) = repo_instructions {
            prompt = format!("{block}\n{prompt}");
        }
        tracing::info!(issue_id = %issue.id, "sending prompt to harness");
        match client.prompt(&prompt).await {
            Ok(StopReason::EndTurn | StopReason::MaxTokens | StopReason::MaxTurnRequests) => Ok(()),
            Ok(StopReason::Cancelled) | Err(AcpError::Cancelled) => Err(AgentError::Cancelled),
            Ok(other) => {
                tracing::warn!(issue_id = %issue.id, stop_reason = %other.as_str(), "harness stopped without finishing");
                Err(AgentError::Stopped(other.as_str().to_string()))
            }
            Err(e) => Err(AgentError::Harness(e)),
        }
    }
}

fn is_state(state: &str, names: &[&str]) -> bool {
    let n = state.trim().to_lowercase().replace(['_', '-'], " ");
    names.iter().any(|x| *x == n)
}

/// Runs starting in these states belong to development (not Merging).
fn starts_development(state: &str) -> bool {
    is_state(state, &["todo", "in progress", "rework"])
}

#[cfg(test)]
mod self_verification_tests {
    use super::*;

    #[test]
    fn state_helpers_normalize() {
        assert!(starts_development("In Progress"));
        assert!(starts_development("in_progress"));
        assert!(starts_development("Todo"));
        assert!(!starts_development("Merging"));
        assert!(is_state("Human Review", &["human review"]));
        assert!(is_state("human_review", &["human review"]));
    }

    /// A tracker without platform capabilities (P2 F2/F3 defaults).
    struct Minimal;

    #[async_trait::async_trait]
    impl IssueStateRefresher for Minimal {
        async fn refresh_issue_state(&self, _: &str) -> Result<Option<AgentIssue>, String> {
            Ok(None)
        }
        fn is_terminal_state(&self, _: &str) -> bool {
            false
        }
        fn is_active_state(&self, _: &str) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn default_refresher_reports_unsupported_platform_calls() {
        let r = Minimal;
        let pr = crate::platform::PullRequestRef {
            repo_slug: "acme/app".into(),
            number: 1,
            url: String::new(),
        };
        assert!(r
            .list_repo_directory("acme/app", "docs", "main")
            .await
            .unwrap_err()
            .contains("not supported"));
        assert!(r
            .find_open_pull_request("acme/app", "b")
            .await
            .unwrap_err()
            .contains("not supported"));
        assert!(r
            .list_pull_request_comments(&pr)
            .await
            .unwrap_err()
            .contains("not supported"));
        assert!(r
            .upsert_pull_request_comment(&pr, "m", "b", crate::platform::CommentMode::Append)
            .await
            .unwrap_err()
            .contains("not supported"));
        assert!(!r.supports_workpad());
    }
}

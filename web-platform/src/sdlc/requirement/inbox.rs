//! Inbox (design §4.1) and reminders (§3.6): everything waiting for people,
//! across the user's GitLab projects, plus rust-platform's system alerts.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use rusqlite::params;
use serde::Serialize;

use super::anchor::{
    self, APPROVAL_BLOCKED_MARKER, FAILED_MARKER, MERGED_MARKER, MERGE_CHECK_MARKER,
};
use super::context::Ctx;
use super::gitlab::{Issue, IssueQuery, Note, ProjectGitLab};
use super::{has_label, Gate, Stage, LABEL_BLOCKED, LABEL_CANCELLED, LABEL_FAILED};
use crate::auth::jwt::Claims;
use crate::error::WebPlatformError;
use crate::models::Project;
use crate::notification::{AlertEvent, Severity};
use crate::repository::{ProjectListFilter, ProjectRepository, SystemConfigRepository};
use crate::AppState;

type Result<T> = std::result::Result<T, WebPlatformError>;

pub const KEY_REMINDER_DAYS: &str = "gate.reminder_days";
const DEFAULT_REMINDER_DAYS: i64 = 2;
const REMINDER_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3600);
const NOTIFY_DAYS: i64 = 7;
const MESSAGE_CHARS: usize = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// G1/G2/G3 waiting for a decision.
    Gate,
    /// Approved content changed during development (§3.4).
    ApprovalChanged,
    /// The agent asked a question (`symphony/blocked`).
    Question,
    /// `symphony/failed`.
    Failed,
    MergeReview,
    /// Back at Intent after G1 "要求修改".
    IntentDraft,
    /// Merged by Symphony recently (no action needed).
    Merged,
}

impl ItemKind {
    /// Kinds that are pinned and reminded when they wait too long (§3.6).
    fn waits_for_people(self) -> bool {
        matches!(
            self,
            Self::Gate | Self::ApprovalChanged | Self::Question | Self::MergeReview
        )
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Gate => "gate",
            Self::ApprovalChanged => "approval_changed",
            Self::Question => "question",
            Self::Failed => "failed",
            Self::MergeReview => "merge_review",
            Self::IntentDraft => "intent_draft",
            Self::Merged => "merged",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub project_id: i64,
    pub project_name: String,
    pub iid: u64,
    pub title: String,
    pub web_url: String,
    pub kind: ItemKind,
    pub gate: Option<Gate>,
    pub stage: Option<Stage>,
    pub since: String,
    pub overdue: bool,
    pub can_act: bool,
    pub message: Option<String>,
    pub assignees: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Alert {
    pub project_id: i64,
    pub project_name: String,
    pub iid: Option<u64>,
    pub kind: String,
    pub message: String,
    pub since: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Inbox {
    pub items: Vec<Item>,
    pub alerts: Vec<Alert>,
}

pub async fn reminder_days(app: &AppState) -> i64 {
    app.repo
        .list_system_configs()
        .await
        .ok()
        .and_then(|all| {
            all.into_iter()
                .find(|c| c.key == KEY_REMINDER_DAYS)
                .and_then(|c| c.value.trim().parse::<i64>().ok())
        })
        .filter(|d| *d > 0)
        .unwrap_or(DEFAULT_REMINDER_DAYS)
}

fn clip(text: &str) -> String {
    let t: String = text.chars().take(MESSAGE_CHARS).collect();
    if t.len() < text.len() {
        format!("{t}…")
    } else {
        t
    }
}

fn without_marker_lines(body: &str) -> String {
    body.lines()
        .filter(|l| !l.trim_start().starts_with("<!-- symphony:"))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// The agent's question: the latest note by the token's account since
/// `symphony/blocked` was added that is not a Symphony notice.
fn question(notes: &[Note], since: DateTime<Utc>, token_user: &str) -> Option<String> {
    let window = since - Duration::seconds(600);
    notes
        .iter()
        .rev()
        .filter(|n| !n.system && n.author == token_user && n.created_at >= window)
        .find(|n| !n.body.contains("<!-- symphony:"))
        .map(|n| clip(n.body.trim()))
}

fn latest_with(notes: &[Note], marker: &str) -> Option<String> {
    anchor::latest_note(notes, marker).map(|n| clip(&without_marker_lines(&n.body)))
}

/// One project's raw inbox (no permissions).
async fn collect(project: &Project, gl: &ProjectGitLab, reminder_days: i64) -> Result<Vec<Item>> {
    let now = Utc::now();
    let mut token_user: Option<String> = None;
    let mut items = Vec::new();
    let issues = gl
        .list_issues(&IssueQuery {
            state: Some("opened".into()),
            per_page: 100,
            ..IssueQuery::default()
        })
        .await?;
    for issue in issues.into_iter().filter(|i| i.issue_type == "issue") {
        let Some(stage) = Stage::from_labels(&issue.labels) else {
            continue;
        };
        let blocked = has_label(&issue.labels, LABEL_BLOCKED);
        let failed = has_label(&issue.labels, LABEL_FAILED);
        let (kind, label) = if failed {
            (ItemKind::Failed, LABEL_FAILED)
        } else if blocked {
            (ItemKind::Question, LABEL_BLOCKED)
        } else if let Some(_g) = stage.review_gate() {
            (ItemKind::Gate, stage.label())
        } else if stage == Stage::MergeReview {
            (ItemKind::MergeReview, stage.label())
        } else if stage == Stage::Intent {
            (ItemKind::IntentDraft, stage.label())
        } else {
            continue;
        };
        let since = gl
            .label_added_at(issue.iid, label)
            .await?
            .unwrap_or(issue.updated_at);
        let mut item = base_item(project, &issue, kind, stage, since);
        match kind {
            ItemKind::Failed => {
                let notes = gl.notes(issue.iid).await?;
                item.message = latest_with(&notes, FAILED_MARKER);
            }
            ItemKind::Question => {
                let notes = gl.notes(issue.iid).await?;
                let window = since - Duration::seconds(60);
                if notes
                    .iter()
                    .any(|n| n.created_at >= window && n.body.contains(APPROVAL_BLOCKED_MARKER))
                {
                    item.kind = ItemKind::ApprovalChanged;
                    item.message = latest_with(&notes, APPROVAL_BLOCKED_MARKER);
                } else if stage == Stage::Merging
                    && notes
                        .iter()
                        .any(|n| n.created_at >= window && n.body.contains(MERGE_CHECK_MARKER))
                {
                    // The merger needs people, e.g. no runner for the pipeline.
                    item.message = latest_with(&notes, MERGE_CHECK_MARKER);
                } else {
                    if token_user.is_none() {
                        token_user = Some(gl.current_user().await?);
                    }
                    item.message = question(&notes, since, token_user.as_deref().unwrap_or(""));
                }
            }
            ItemKind::Gate => item.gate = stage.review_gate(),
            _ => {}
        }
        item.overdue = item.kind.waits_for_people() && now - since > Duration::days(reminder_days);
        items.push(item);
    }

    let closed = gl
        .list_issues(&IssueQuery {
            state: Some("closed".into()),
            updated_after: Some(now - Duration::days(NOTIFY_DAYS)),
            per_page: 20,
            ..IssueQuery::default()
        })
        .await?;
    for issue in closed
        .into_iter()
        .filter(|i| i.issue_type == "issue" && !has_label(&i.labels, LABEL_CANCELLED))
    {
        let notes = gl.notes(issue.iid).await?;
        let Some(note) = anchor::latest_note(&notes, MERGED_MARKER) else {
            continue;
        };
        let mut item = base_item(
            project,
            &issue,
            ItemKind::Merged,
            Stage::Merging,
            note.created_at,
        );
        item.stage = None;
        item.message = Some(clip(&without_marker_lines(&note.body)));
        items.push(item);
    }
    Ok(items)
}

fn base_item(
    project: &Project,
    issue: &Issue,
    kind: ItemKind,
    stage: Stage,
    since: DateTime<Utc>,
) -> Item {
    Item {
        project_id: project.id,
        project_name: project.name.clone(),
        iid: issue.iid,
        title: issue.title.clone(),
        web_url: issue.web_url.clone(),
        kind,
        gate: None,
        stage: Some(stage),
        since: since.to_rfc3339(),
        overdue: false,
        can_act: true,
        message: None,
        assignees: issue.assignees.clone(),
    }
}

fn runtime_alerts(app: &AppState, project: &Project) -> Vec<Alert> {
    let (paused, alerts) = app.runtime_state.alerts(project.id);
    let mut out: Vec<Alert> = alerts
        .into_iter()
        .map(|a| Alert {
            project_id: project.id,
            project_name: project.name.clone(),
            iid: a.issue_id.trim_start_matches('#').parse().ok(),
            kind: a.kind,
            message: a.message,
            since: a.since,
        })
        .collect();
    if let Some(reason) = paused {
        out.push(Alert {
            project_id: project.id,
            project_name: project.name.clone(),
            iid: None,
            kind: "dispatch_paused".into(),
            message: format!("派发已暂停：{reason}。登录修好后在收件箱恢复派发。"),
            since: String::new(),
        });
    }
    out
}

/// GitLab projects the user can see (admins: all).
async fn projects_of(app: &AppState, claims: &Claims, only: Option<i64>) -> Result<Vec<Project>> {
    let user_id: i64 = claims
        .sub
        .parse()
        .map_err(|_| WebPlatformError::Unauthorized)?;
    let (projects, _) = app
        .repo
        .list_projects_for_user(ProjectListFilter {
            user_id,
            is_admin: claims.role == "admin",
            page_no: 1,
            page_size: 500,
            platform: Some("gitlab"),
            status: None,
            search: None,
        })
        .await?;
    Ok(projects
        .into_iter()
        .filter(|p| only.is_none_or(|id| p.id == id))
        .collect())
}

/// The user's inbox: overdue first, then oldest first; merged notices last.
pub async fn inbox(app: &AppState, claims: &Claims, only: Option<i64>) -> Result<Inbox> {
    let days = reminder_days(app).await;
    let mut out = Inbox::default();
    for project in projects_of(app, claims, only).await? {
        let ctx = match Ctx::new(app, claims, project.id).await {
            Ok(c) => c,
            Err(e) => {
                out.alerts.push(Alert {
                    project_id: project.id,
                    project_name: project.name.clone(),
                    iid: None,
                    kind: "gitlab_unavailable".into(),
                    message: e.to_string(),
                    since: String::new(),
                });
                continue;
            }
        };
        out.alerts.extend(runtime_alerts(app, &project));
        let items = match collect(&project, &ctx.gl, days).await {
            Ok(i) => i,
            Err(e) => {
                out.alerts.push(Alert {
                    project_id: project.id,
                    project_name: project.name.clone(),
                    iid: None,
                    kind: "gitlab_unavailable".into(),
                    message: format!("读取 GitLab 失败：{e}"),
                    since: String::new(),
                });
                continue;
            }
        };
        let mut maintainer: Option<bool> = None;
        let mut decides: HashMap<Gate, bool> = HashMap::new();
        for mut item in items {
            item.can_act = match item.kind {
                ItemKind::Gate => {
                    let g = item.gate.unwrap_or(Gate::G1);
                    match decides.get(&g) {
                        Some(v) => *v,
                        None => {
                            let v = ctx.may_decide(g).await?;
                            decides.insert(g, v);
                            v
                        }
                    }
                }
                ItemKind::MergeReview => {
                    if maintainer.is_none() {
                        maintainer = Some(ctx.require_maintainer().await.is_ok());
                    }
                    maintainer.unwrap_or(false)
                }
                ItemKind::Merged => false,
                _ => true,
            };
            out.items.push(item);
        }
    }
    out.items.sort_by(|a, b| {
        let rank = |i: &Item| (i.kind == ItemKind::Merged, !i.overdue);
        rank(a).cmp(&rank(b)).then_with(|| a.since.cmp(&b.since))
    });
    Ok(out)
}

fn remind_event(project: &Project, item: &Item, days: i64, who: &str) -> AlertEvent {
    let what = match item.kind {
        ItemKind::Gate => format!("{} 待审批", item.gate.map_or("关卡", |g| g.as_str())),
        ItemKind::ApprovalChanged => "审批内容已变化，待接受变更或退回".to_string(),
        ItemKind::Question => "agent 的提问待回答".to_string(),
        ItemKind::MergeReview => "待确认合并（触及受保护路径）".to_string(),
        _ => "待处理".to_string(),
    };
    let mut context = HashMap::new();
    context.insert("issue_iid".to_string(), item.iid.to_string());
    context.insert("url".to_string(), item.web_url.clone());
    AlertEvent {
        id: uuid::Uuid::new_v4().to_string(),
        rule_id: "requirement_reminder".to_string(),
        severity: Severity::Warning,
        project_id: Some(project.id),
        project_name: Some(project.name.clone()),
        title: format!("[待处理] #{} {}", item.iid, item.title),
        message: format!(
            "{what}，已超过 {days} 天（自 {}）。请 {who} 在 Symphony 收件箱处理：/projects/{}/requirements/{}",
            item.since, project.id, item.iid
        ),
        context,
        fired_at: Utc::now(),
    }
}

async fn recipients(app: &AppState, project: &Project, item: &Item) -> Result<String> {
    let names: Vec<String> = match item.kind {
        ItemKind::Gate => app
            .sdlc
            .store
            .gate_approvers(project.id)
            .await?
            .remove(item.gate.map_or("G1", |g| g.as_str()))
            .unwrap_or_default()
            .into_iter()
            .map(|a| format!("@{}", a.username))
            .collect(),
        ItemKind::MergeReview => vec![],
        _ => item.assignees.iter().map(|a| format!("@{a}")).collect(),
    };
    Ok(if !names.is_empty() {
        names.join(" ")
    } else if item.kind == ItemKind::MergeReview {
        "项目 Maintainer".to_string()
    } else {
        "项目成员".to_string()
    })
}

/// Remind once per (issue, kind, since) for items waiting longer than
/// `gate.reminder_days` (§3.6).
pub async fn remind_project(app: &AppState, project: &Project, days: i64) -> Result<usize> {
    let gl = ProjectGitLab::for_project(app, project).await?;
    let items = collect(project, &gl, days).await?;
    let Some(manager) = &app.alert_manager else {
        return Ok(0);
    };
    let pool = app.repo.pool();
    let mut sent = 0;
    for item in items.iter().filter(|i| i.overdue) {
        let inserted = pool.get()?.execute(
            "INSERT OR IGNORE INTO requirement_reminders (project_id, issue_iid, kind, since) VALUES (?1, ?2, ?3, ?4)",
            params![project.id, item.iid as i64, item.kind.as_str(), item.since],
        )?;
        if inserted == 0 {
            continue;
        }
        let who = recipients(app, project, item).await?;
        manager
            .dispatcher
            .dispatch(&remind_event(project, item, days, &who))
            .await;
        sent += 1;
    }
    Ok(sent)
}

/// Reminders for every GitLab project (errors are logged per project).
pub async fn remind_all(app: &AppState) {
    let days = reminder_days(app).await;
    let ids: Vec<i64> = match app
        .repo
        .pool()
        .get()
        .map_err(WebPlatformError::from)
        .and_then(|c| {
            let mut stmt =
                c.prepare("SELECT id FROM projects WHERE platform = 'gitlab' ORDER BY id")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<std::result::Result<Vec<i64>, _>>()?)
        }) {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!(error = %e, "reminders: cannot list projects");
            return;
        }
    };
    for id in ids {
        let Ok(Some(project)) = app.repo.get_project(id).await else {
            continue;
        };
        if let Err(e) = remind_project(app, &project, days).await {
            tracing::debug!(project_id = id, error = %e, "reminders skipped");
        }
    }
}

/// Hourly reminder loop wired from `main.rs`.
pub async fn run(state: AppState) {
    let mut ticker = tokio::time::interval(REMINDER_INTERVAL);
    loop {
        ticker.tick().await;
        remind_all(&state).await;
    }
}

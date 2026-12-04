//! Requirement list and detail (design §4.1 "需求详情").

use serde::Serialize;
use serde_json::Value;

use super::anchor::{self, MERGE_CHECK_MARKER, SPEC_MARKER, TASKS_MARKER, WORKPAD_MARKER};
use super::context::Ctx;
use super::gitlab::{IssueQuery, MergeRequest, Milestone, TaskNode};
use super::{gates, has_label, internal, runs, store, Kind, Stage, Track};
use super::{LABEL_BLOCKED, LABEL_CANCELLED, LABEL_FAILED};
use crate::error::WebPlatformError;
use crate::services::runtime_state::{Instance, RuntimeStateCache};

type Result<T> = std::result::Result<T, WebPlatformError>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub iid: u64,
    pub title: String,
    pub stage: Option<Stage>,
    pub labels: Vec<String>,
    pub blocked: bool,
    pub failed: bool,
    pub web_url: String,
    pub author: String,
    pub assignees: Vec<String>,
    pub updated_at: String,
}

/// Open parent issues that carry a stage label, most recently updated first.
pub async fn list(ctx: &Ctx, state: Option<&str>) -> Result<Vec<Row>> {
    let issues = ctx
        .gl
        .list_issues(&IssueQuery {
            state: Some(state.unwrap_or("opened").to_string()),
            per_page: 100,
            ..IssueQuery::default()
        })
        .await?;
    let submitters = store::submitters(&ctx.pool(), ctx.project.id)?;
    Ok(issues
        .into_iter()
        .filter(|i| i.issue_type == "issue")
        .filter_map(|i| {
            let stage = Stage::from_labels(&i.labels);
            (stage.is_some() || has_label(&i.labels, LABEL_CANCELLED)).then(|| Row {
                iid: i.iid,
                title: i.title,
                stage,
                blocked: has_label(&i.labels, LABEL_BLOCKED),
                failed: has_label(&i.labels, LABEL_FAILED),
                labels: i.labels,
                web_url: i.web_url,
                author: submitters.get(&i.iid).cloned().unwrap_or(i.author),
                assignees: i.assignees,
                updated_at: i.updated_at.to_rfc3339(),
            })
        })
        .collect())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MrRow {
    #[serde(flatten)]
    pub mr: MergeRequest,
    /// Targets the default branch (final MR, design §6.2).
    #[serde(rename = "final")]
    pub is_final: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Branch {
    pub name: String,
    pub exists: bool,
    /// Commits on the default branch the integration branch lacks (§3.6).
    pub behind_by: Option<usize>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrentRun {
    pub state: String,
    pub started_at: String,
    pub last_event_at: Option<String>,
    pub credit_used: f64,
    pub current_command: Option<String>,
    pub last_message: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueAlert {
    pub kind: String,
    pub message: String,
    pub since: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Detail {
    pub iid: u64,
    pub title: String,
    pub description: String,
    pub web_url: String,
    pub state: String,
    pub stage: Option<Stage>,
    pub labels: Vec<String>,
    pub track: Track,
    pub kind: Kind,
    pub blocked: bool,
    pub failed: bool,
    pub cancelled: bool,
    pub milestone: Option<Milestone>,
    pub author: String,
    pub assignees: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub default_branch: String,
    pub spec: Option<String>,
    pub task_list: Option<String>,
    pub workpad: Option<String>,
    /// Latest merger comment (`<!-- symphony:merge-check item=N -->`); in
    /// Merge Review it lists the protected paths touched (§4.1).
    pub merge_check: Option<String>,
    pub tasks: Vec<TaskNode>,
    pub merge_requests: Vec<MrRow>,
    pub integration_branch: Option<Branch>,
    pub current_run: Option<CurrentRun>,
    pub runs: Vec<Value>,
    pub credit_total: f64,
    pub approvals: Vec<store::Approval>,
    pub merge_confirmations: Vec<store::MergeConfirmation>,
    pub events: Vec<store::Event>,
    pub alerts: Vec<IssueAlert>,
}

pub async fn detail(ctx: &Ctx, iid: u64) -> Result<Detail> {
    let issue = ctx.gl.issue(iid).await?;
    if issue.issue_type != "issue" {
        return Err(WebPlatformError::BadRequest(format!(
            "#{iid} 是子 Task，不是需求"
        )));
    }
    let notes = ctx.gl.notes(iid).await?;
    let tasks = ctx.gl.child_tasks(iid).await?;
    let stage = Stage::from_labels(&issue.labels);
    let default_branch = ctx.project.default_branch.clone();

    let mut mrs: Vec<MergeRequest> = ctx.gl.related_mrs(iid).await?;
    for t in &tasks {
        for mr in ctx.gl.related_mrs(t.iid).await? {
            if !mrs.iter().any(|m| m.iid == mr.iid) {
                mrs.push(mr);
            }
        }
    }
    mrs.sort_by_key(|m| m.iid);
    let merge_requests = mrs
        .into_iter()
        .map(|mr| MrRow {
            is_final: mr.target_branch == default_branch,
            mr,
        })
        .collect();

    let integration_branch = match anchor::integration_branch(&notes) {
        Some(name) => {
            let exists = ctx.gl.branch_exists(&name).await?;
            let behind_by = if exists && !issue.closed() {
                Some(ctx.gl.behind_count(&name, &default_branch).await?)
            } else {
                None
            };
            Some(Branch {
                name,
                exists,
                behind_by,
            })
        }
        None => None,
    };

    let runtime: &RuntimeStateCache = &ctx.app.runtime_state;
    let current_run = runtime
        .get(ctx.project.id, Instance::Dev)
        .and_then(|s| {
            s.running
                .into_iter()
                .find(|r| r.issue_id == iid.to_string())
        })
        .map(|r| CurrentRun {
            state: r.state,
            started_at: r.started_at,
            last_event_at: r.last_event_at,
            credit_used: r.credit_used,
            current_command: r.current_command,
            last_message: r.last_message,
        });
    let pool = ctx.pool();
    if let Some(port) = RuntimeStateCache::dev_port(&ctx.app.process_manager, ctx.project.id) {
        runs::pull(runtime, &pool, ctx.project.id, port, &iid.to_string()).await;
    }
    let (_, alerts) = runtime.alerts(ctx.project.id);
    let alerts = alerts
        .into_iter()
        .filter(|a| a.issue_id == iid.to_string())
        .map(|a| IssueAlert {
            kind: a.kind,
            message: a.message,
            since: a.since,
        })
        .collect();

    Ok(Detail {
        iid,
        track: internal::track_of(&ctx.app, ctx.project.id, iid)?,
        kind: gates::kind_of(&issue),
        blocked: has_label(&issue.labels, LABEL_BLOCKED),
        failed: has_label(&issue.labels, LABEL_FAILED),
        cancelled: has_label(&issue.labels, LABEL_CANCELLED),
        spec: anchor::marked_note(&notes, SPEC_MARKER).map(|n| n.body.clone()),
        task_list: anchor::marked_note(&notes, TASKS_MARKER).map(|n| n.body.clone()),
        workpad: anchor::latest_note(&notes, WORKPAD_MARKER).map(|n| n.body.clone()),
        merge_check: anchor::latest_note(&notes, MERGE_CHECK_MARKER).map(|n| n.body.clone()),
        runs: runs::list(&pool, ctx.project.id, iid, 20)?,
        credit_total: runs::credit_total(&pool, ctx.project.id, iid)?,
        approvals: store::approval_history(&pool, ctx.project.id, iid)?,
        merge_confirmations: store::merge_confirmations(&pool, ctx.project.id, iid)?,
        events: store::events(&pool, ctx.project.id, iid)?,
        title: issue.title,
        description: issue.description,
        web_url: issue.web_url,
        state: issue.state,
        stage,
        labels: issue.labels,
        milestone: issue.milestone,
        author: store::submitters(&pool, ctx.project.id)?
            .remove(&iid)
            .unwrap_or(issue.author),
        assignees: issue.assignees,
        created_at: issue.created_at.to_rfc3339(),
        updated_at: issue.updated_at.to_rfc3339(),
        default_branch,
        tasks,
        merge_requests,
        integration_branch,
        current_run,
        alerts,
    })
}

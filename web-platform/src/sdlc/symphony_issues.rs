//! Issues Symphony opens itself (docs/方案/harness-runner-refactor-design.md
//! §8.3): "项目接入" when a GitLab project is created (or on request), and
//! the monthly architecture audit of running projects.
//!
//! Both start at `Todo` with `track:fast`. The `symphony_issues` record,
//! not the label, is what waives G1–G3 for them (appendix D.2): the label
//! is added with the token of the project owner, the same account the
//! harness uses.

use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension};

use super::model::FAST_TRACK_LABEL;
use super::service::{client, project_path, project_token, todo_label};
use crate::db::DbPool;
use crate::error::WebPlatformError;
use crate::handlers::issues::map_platform_error;
use crate::models::{CreateIssueRequest, Project};
use crate::repository::{ProjectRepository, SystemConfigRepository};
use crate::services::git_platform::{GitPlatformClient, ListIssuesOptions};
use crate::AppState;

pub const ONBOARDING_LABEL: &str = "symphony/onboarding";
pub const ARCH_AUDIT_LABEL: &str = "symphony/arch-audit";
/// `false` turns off the automatic issues (manual onboarding still works).
pub const KEY_ENABLED: &str = "symphony_issues.enabled";
pub const ARCH_DOC: &str = "docs/architecture.md";
const ONBOARDING_PERIOD: &str = "initial";
const AUDIT_INTERVAL: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Onboarding,
    ArchAudit,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Onboarding => "onboarding",
            Self::ArchAudit => "arch_audit",
        }
    }
}

/// Issue recorded for `(project, kind, period)`.
pub fn recorded(
    pool: &DbPool,
    project_id: i64,
    kind: Kind,
    period: &str,
) -> Result<Option<u64>, WebPlatformError> {
    let c = pool.get()?;
    Ok(c.query_row(
        "SELECT issue_iid FROM symphony_issues WHERE project_id = ?1 AND kind = ?2 AND period = ?3",
        params![project_id, kind.as_str(), period],
        |r| r.get::<_, i64>(0),
    )
    .optional()?
    .map(|i| i as u64))
}

/// Whether Symphony opened issue `iid` of the project itself.
pub fn opened_by_symphony(
    pool: &DbPool,
    project_id: i64,
    iid: u64,
) -> Result<bool, WebPlatformError> {
    let c = pool.get()?;
    Ok(c.query_row(
        "SELECT 1 FROM symphony_issues WHERE project_id = ?1 AND issue_iid = ?2",
        params![project_id, iid as i64],
        |_| Ok(()),
    )
    .optional()?
    .is_some())
}

fn record(
    pool: &DbPool,
    project_id: i64,
    kind: Kind,
    period: &str,
    iid: u64,
) -> Result<(), WebPlatformError> {
    let c = pool.get()?;
    c.execute(
        "INSERT OR IGNORE INTO symphony_issues (project_id, kind, period, issue_iid) VALUES (?1, ?2, ?3, ?4)",
        params![project_id, kind.as_str(), period, iid as i64],
    )?;
    Ok(())
}

async fn enabled(app: &AppState) -> bool {
    app.repo
        .list_system_configs()
        .await
        .map(|configs| {
            configs
                .iter()
                .find(|c| c.key == KEY_ENABLED)
                .is_none_or(|c| c.value.trim() != "false")
        })
        .unwrap_or(false)
}

/// "有" / "没有" / "未能读取" of a file on the default branch.
async fn presence(
    c: &dyn GitPlatformClient,
    token: &str,
    path: &str,
    project: &Project,
    file: &str,
) -> &'static str {
    match c
        .file_exists(token, path, &project.default_branch, file)
        .await
    {
        Ok(true) => "有",
        Ok(false) => "没有",
        Err(e) => {
            tracing::warn!(project_id = project.id, file, error = %e, "cannot check repository file");
            "未能读取"
        }
    }
}

fn onboarding_description(project: &Project, agents: &str, arch: &str) -> String {
    let branch = &project.default_branch;
    format!(
        "<!-- symphony:onboarding -->\n\
         Symphony 接入本项目时自动创建。目标是让仓库有一份描述系统现状的架构文档，和一份规定 agent 怎么在本仓库干活的 `AGENTS.md`。之后需求的 intent、spec、plan 以架构文档为依据。\n\n\
         ## 现状\n\n\
         - 默认分支 `{branch}` 上{agents} `AGENTS.md`。在它合入之前，Symphony 用默认规则代替它。\n\
         - 默认分支 `{branch}` 上{arch} `{ARCH_DOC}`。\n\n\
         ## 验收标准\n\n\
         - [ ] `{ARCH_DOC}` 通过项目接入 skill 中的合规检查清单，检查结果贴在最终 MR 描述中\n\
         - [ ] `AGENTS.md` 写明构建、测试命令和一个标准验证入口，并在最终 MR 的最新提交上运行过\n\
         - [ ] 已有 `AGENTS.md` 中与 Symphony 调度规则冲突的条目已经删改，并在 MR 描述中列出\n\
         - [ ] 代码里找不到依据的内容都标了\"待确认\"\n\n\
         ## 不做的事\n\n\
         - 不改业务代码、构建脚本和 CI 配置。\n\n\
         ## 做法\n\n\
         按 `.kiro/skills/symphony-org-project-onboarding/SKILL.md`。最终 MR 改动了 `AGENTS.md`，合并前进入 Merge Review，由项目 Maintainer 确认。\n"
    )
}

fn audit_description(period: &str) -> String {
    format!(
        "<!-- symphony:arch-audit period={period} -->\n\
         Symphony 每月自动创建。对照默认分支上的代码，修正 `{ARCH_DOC}` 及其子文档中与代码不一致的地方。\n\n\
         ## 验收标准\n\n\
         - [ ] 模块、对外接口、横切概念、风险与技术债、术语表与代码一致，能从代码确认的偏差已经修正\n\
         - [ ] 无法从代码确认的内容标了\"待确认\"，并在 MR 描述中列出\n\
         - [ ] 通过项目接入 skill 中的合规检查清单，结果贴在 MR 描述中\n\n\
         ## 不做的事\n\n\
         - 只改架构文档和 ADR 的状态；发现的代码问题另建 issue。\n\n\
         ## 做法\n\n\
         按 `.kiro/skills/symphony-org-architecture-audit/SKILL.md`。\n"
    )
}

async fn create(
    c: &dyn GitPlatformClient,
    token: &str,
    project: &Project,
    title: String,
    description: String,
    label: &str,
) -> Result<u64, WebPlatformError> {
    let issue = c
        .create_issue(
            token,
            &project_path(project),
            &CreateIssueRequest {
                title,
                description: Some(description),
                labels: vec![
                    label.to_string(),
                    FAST_TRACK_LABEL.to_string(),
                    todo_label(project),
                ],
                assignee: None,
                add_default_todo: false,
            },
        )
        .await
        .map_err(map_platform_error)?;
    Ok(issue.iid)
}

/// Open the project's onboarding issue unless it has one. `None` when
/// nothing was opened (not GitLab, already opened).
pub async fn open_onboarding_issue(
    app: &AppState,
    project: &Project,
) -> Result<Option<u64>, WebPlatformError> {
    if project.platform != "gitlab"
        || recorded(
            &app.repo.pool(),
            project.id,
            Kind::Onboarding,
            ONBOARDING_PERIOD,
        )?
        .is_some()
    {
        return Ok(None);
    }
    let token = project_token(app, project).await?;
    let c = client(app, project).await?;
    let path = project_path(project);
    let agents = presence(c.as_ref(), &token, &path, project, "AGENTS.md").await;
    let arch = presence(c.as_ref(), &token, &path, project, ARCH_DOC).await;
    let iid = create(
        c.as_ref(),
        &token,
        project,
        "项目接入：起草架构文档和 AGENTS.md".to_string(),
        onboarding_description(project, agents, arch),
        ONBOARDING_LABEL,
    )
    .await?;
    record(
        &app.repo.pool(),
        project.id,
        Kind::Onboarding,
        ONBOARDING_PERIOD,
        iid,
    )?;
    tracing::info!(project_id = project.id, iid, "opened the onboarding issue");
    Ok(Some(iid))
}

/// Open this month's architecture audit of the project. Skipped when the
/// month already has one, an audit or the onboarding issue is still open,
/// or the repository has no architecture document yet.
pub async fn open_arch_audit_issue(
    app: &AppState,
    project: &Project,
    now: DateTime<Utc>,
) -> Result<Option<u64>, WebPlatformError> {
    let period = now.format("%Y-%m").to_string();
    let pool = app.repo.pool();
    if project.platform != "gitlab"
        || recorded(&pool, project.id, Kind::ArchAudit, &period)?.is_some()
    {
        return Ok(None);
    }
    let token = project_token(app, project).await?;
    let c = client(app, project).await?;
    let path = project_path(project);
    if let Some(iid) = recorded(&pool, project.id, Kind::Onboarding, ONBOARDING_PERIOD)? {
        let onboarding = c
            .get_issue(&token, &path, iid)
            .await
            .map_err(map_platform_error)?;
        if onboarding.state == "opened" {
            return Ok(None);
        }
    }
    let has_doc = c
        .file_exists(&token, &path, &project.default_branch, ARCH_DOC)
        .await
        .map_err(map_platform_error)?;
    if !has_doc {
        return Ok(None);
    }
    let (open, _) = c
        .list_issues(
            &token,
            &path,
            &ListIssuesOptions {
                labels: Some(vec![ARCH_AUDIT_LABEL.to_string()]),
                state: Some("opened".to_string()),
                limit: 20,
                ..ListIssuesOptions::default()
            },
        )
        .await
        .map_err(map_platform_error)?;
    if open
        .iter()
        .any(|i| i.labels.iter().any(|l| l == ARCH_AUDIT_LABEL))
    {
        return Ok(None);
    }
    let iid = create(
        c.as_ref(),
        &token,
        project,
        format!("架构巡检：{period}"),
        audit_description(&period),
        ARCH_AUDIT_LABEL,
    )
    .await?;
    record(&pool, project.id, Kind::ArchAudit, &period, iid)?;
    tracing::info!(
        project_id = project.id,
        iid,
        period,
        "opened the architecture audit issue"
    );
    Ok(Some(iid))
}

/// Audit every running GitLab project once (errors are logged per project).
pub async fn audit_all(app: &AppState, now: DateTime<Utc>) {
    let ids: Vec<i64> = match app.repo.pool().get().map_err(WebPlatformError::from).and_then(|c| {
        let mut stmt = c.prepare(
            "SELECT id FROM projects WHERE platform = 'gitlab' AND service_status = 'running' ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<Vec<i64>, _>>()?)
    }) {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!(error = %e, "architecture audit: cannot list projects");
            return;
        }
    };
    for id in ids {
        let Ok(Some(project)) = app.repo.get_project(id).await else {
            continue;
        };
        if let Err(e) = open_arch_audit_issue(app, &project, now).await {
            tracing::warn!(project_id = id, error = %e, "architecture audit issue not opened");
        }
    }
}

/// Background loop wired from `main.rs`: hourly, so the first hour of a
/// month opens that month's audits.
pub async fn run(state: AppState) {
    let mut ticker = tokio::time::interval(AUDIT_INTERVAL);
    loop {
        ticker.tick().await;
        if enabled(&state).await {
            audit_all(&state, Utc::now()).await;
        }
    }
}

/// After a project was created: open its onboarding issue in the
/// background. Failures are logged; the owner can retry from the project.
pub fn spawn_onboarding(state: AppState, project: Project) {
    if project.platform != "gitlab" {
        return;
    }
    tokio::spawn(async move {
        if !enabled(&state).await {
            return;
        }
        if let Err(e) = open_onboarding_issue(&state, &project).await {
            tracing::warn!(project_id = project.id, error = %e, "onboarding issue not opened");
        }
    });
}

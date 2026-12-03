//! Who acts on which project, and the per-issue lock of the requirement flow.

use std::sync::{Arc, OnceLock};

use dashmap::DashMap;

use super::gitlab::ProjectGitLab;
use super::Gate;
use crate::auth::jwt::Claims;
use crate::error::WebPlatformError;
use crate::middleware::project_access::require_project_member;
use crate::models::Project;
use crate::repository::{ProjectMemberRepository, ProjectRepository, UserRepository};
use crate::AppState;

#[derive(Debug, Clone)]
pub struct Actor {
    pub user_id: i64,
    pub username: String,
    /// Display name, else username.
    pub name: String,
    pub is_admin: bool,
}

impl Actor {
    /// How comments name the person: `@username` matches GitLab users
    /// (members are synced by username).
    pub fn mention(&self) -> String {
        format!("@{}", self.username)
    }
}

/// A project member acting on a GitLab project of the requirement flow.
#[derive(Clone)]
pub struct Ctx {
    pub app: AppState,
    pub project: Project,
    pub actor: Actor,
    pub gl: ProjectGitLab,
}

impl Ctx {
    pub async fn new(
        app: &AppState,
        claims: &Claims,
        project_id: i64,
    ) -> Result<Self, WebPlatformError> {
        require_project_member(claims, project_id, &app.repo).await?;
        let project = app
            .repo
            .get_project(project_id)
            .await?
            .ok_or_else(|| WebPlatformError::NotFound("项目不存在".into()))?;
        let user_id: i64 = claims
            .sub
            .parse()
            .map_err(|_| WebPlatformError::Unauthorized)?;
        let user = app
            .repo
            .find_by_id(user_id)
            .await?
            .ok_or(WebPlatformError::Unauthorized)?;
        let gl = ProjectGitLab::for_project(app, &project).await?;
        Ok(Self {
            app: app.clone(),
            actor: Actor {
                user_id,
                name: user
                    .display_name
                    .clone()
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| user.username.clone()),
                username: user.username,
                is_admin: user.role == "admin",
            },
            project,
            gl,
        })
    }

    pub fn pool(&self) -> crate::db::DbPool {
        self.app.repo.pool()
    }

    /// Usernames allowed to decide `gate`; empty means every member (§3.4).
    pub async fn approvers(&self, gate: Gate) -> Result<Vec<String>, WebPlatformError> {
        Ok(self
            .app
            .sdlc
            .store
            .gate_approvers(self.project.id)
            .await?
            .remove(gate.as_str())
            .unwrap_or_default()
            .into_iter()
            .map(|a| a.username)
            .collect())
    }

    pub async fn may_decide(&self, gate: Gate) -> Result<bool, WebPlatformError> {
        if self.actor.is_admin {
            return Ok(true);
        }
        let list = self.approvers(gate).await?;
        Ok(list.is_empty() || list.contains(&self.actor.username))
    }

    /// Only listed approvers (or admins) decide a gate that has a list.
    pub async fn require_decider(&self, gate: Gate) -> Result<(), WebPlatformError> {
        if self.may_decide(gate).await? {
            return Ok(());
        }
        let list = self.approvers(gate).await?;
        Err(WebPlatformError::ForbiddenWithReason(format!(
            "仅 {} 可以处理 {}",
            list.join("、"),
            gate.as_str()
        )))
    }

    pub async fn is_owner(&self) -> Result<bool, WebPlatformError> {
        if self.actor.is_admin {
            return Ok(true);
        }
        Ok(self
            .app
            .repo
            .get_member_role(self.project.id, self.actor.user_id)
            .await?
            .is_some_and(|r| r == "owner"))
    }

    /// GitLab Maintainer (or higher) of the project (§6.2 Merge Review).
    pub async fn require_maintainer(&self) -> Result<(), WebPlatformError> {
        let level = self.gl.access_level(&self.actor.username).await?;
        if level.is_some_and(|l| l >= 40) {
            return Ok(());
        }
        Err(WebPlatformError::ForbiddenWithReason(
            "只有项目的 GitLab Maintainer 可以确认或退回合并".into(),
        ))
    }
}

fn locks() -> &'static DashMap<(i64, u64), Arc<tokio::sync::Mutex<()>>> {
    static L: OnceLock<DashMap<(i64, u64), Arc<tokio::sync::Mutex<()>>>> = OnceLock::new();
    L.get_or_init(DashMap::new)
}

/// Serializes operations on one requirement.
pub async fn lock(project_id: i64, iid: u64) -> tokio::sync::OwnedMutexGuard<()> {
    let m = locks()
        .entry((project_id, iid))
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    m.lock_owned().await
}

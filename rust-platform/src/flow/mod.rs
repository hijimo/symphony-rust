//! Requirement flow on GitLab (design §3, §5.6, §6).
//!
//! The orchestrator uses [`FlowApi`] for everything the requirement
//! lifecycle needs beyond polling: stage labels, comments, label events,
//! child Tasks, branches and merge requests. The generic `Tracker` /
//! `Platform` traits stay as they are for the other trackers.

pub mod approvals;
pub mod fingerprint;
pub mod gitlab;
pub mod memory;
pub mod merger;
pub mod state_store;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::stage::Stage;

pub use gitlab::GitlabFlowApi;
pub use memory::MemoryFlowApi;
pub use state_store::{IssueRecord, IssueStateStore};

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum FlowError {
    #[error("GitLab {method} {path} -> {status}: {body}")]
    Http {
        method: String,
        path: String,
        status: u16,
        body: String,
    },
    #[error("GitLab request failed: {0}")]
    Transport(String),
    #[error("unexpected GitLab response: {0}")]
    Decode(String),
}

impl FlowError {
    /// Errors worth retrying later without counting a failure (design §11:
    /// GitLab timeouts and 5xx skip the poll).
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Http { status, .. } => *status >= 500 || *status == 429,
            Self::Transport(_) => true,
            Self::Decode(_) => false,
        }
    }

    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Http { status: 404, .. })
    }
}

/// A parent issue as the flow sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowIssue {
    pub iid: u64,
    pub title: String,
    pub description: String,
    /// Label names as on GitLab.
    pub labels: Vec<String>,
    pub closed: bool,
}

impl FlowIssue {
    pub fn has_label(&self, label: &str) -> bool {
        self.labels.iter().any(|l| l.eq_ignore_ascii_case(label))
    }

    pub fn stage(&self) -> Option<Stage> {
        Stage::from_labels(&self.labels)
    }
}

/// A user (non-system) or system note on an issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: u64,
    pub body: String,
    pub author: String,
    pub created_at: DateTime<Utc>,
    pub system: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LabelAction {
    Add,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelEvent {
    pub id: u64,
    pub label: String,
    pub action: LabelAction,
    pub user: String,
    pub created_at: DateTime<Utc>,
}

/// A child Task of a parent issue (GitLab work item hierarchy).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildTask {
    pub iid: u64,
    pub title: String,
    pub closed: bool,
}

/// GitLab access levels: 0 No one, 30 Developer, 40 Maintainer, 60 Admin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedBranch {
    pub push_access_levels: Vec<u32>,
}

impl ProtectedBranch {
    /// Pushing needs Maintainer or nobody may push (design §6.1).
    pub fn blocks_developers(&self) -> bool {
        !self.push_access_levels.is_empty()
            && self.push_access_levels.iter().all(|l| *l == 0 || *l >= 40)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pipeline {
    pub id: u64,
    pub sha: String,
    /// `success`, `failed`, `running`, `pending`, `created`, `canceled`, ...
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeRequest {
    pub project: String,
    pub iid: u64,
    pub source_branch: String,
    pub target_branch: String,
    /// `opened`, `closed`, `merged`, `locked`.
    pub state: String,
    pub draft: bool,
    pub has_conflicts: bool,
    /// Head commit of the source branch.
    pub sha: String,
    pub description: String,
    pub web_url: String,
    pub head_pipeline: Option<Pipeline>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub sha: String,
    pub message: String,
    /// Parent SHAs; more than one for a merge commit.
    pub parents: Vec<String>,
}

/// GitLab operations of the requirement flow. Issue methods act on the
/// tracker project; repository methods take a project path (`group/app`).
#[async_trait]
pub trait FlowApi: Send + Sync {
    /// Username of the token's account (Symphony and the harness share it).
    async fn current_user(&self) -> Result<String, FlowError>;
    async fn issue(&self, iid: u64) -> Result<FlowIssue, FlowError>;
    /// Put `stage`'s label on the issue and remove every other stage label.
    async fn set_stage(&self, iid: u64, stage: Stage) -> Result<(), FlowError>;
    async fn add_labels(&self, iid: u64, labels: &[&str]) -> Result<(), FlowError>;
    async fn remove_labels(&self, iid: u64, labels: &[&str]) -> Result<(), FlowError>;
    async fn comment(&self, iid: u64, body: &str) -> Result<(), FlowError>;
    /// All notes, oldest first, system notes included.
    async fn notes(&self, iid: u64) -> Result<Vec<Note>, FlowError>;
    /// Label events, oldest first.
    async fn label_events(&self, iid: u64) -> Result<Vec<LabelEvent>, FlowError>;
    async fn child_tasks(&self, iid: u64) -> Result<Vec<ChildTask>, FlowError>;
    async fn close_issue(&self, iid: u64) -> Result<(), FlowError>;

    async fn default_branch(&self, project: &str) -> Result<String, FlowError>;
    async fn protected_branch(
        &self,
        project: &str,
        branch: &str,
    ) -> Result<Option<ProtectedBranch>, FlowError>;
    /// Highest access level of `username` in `project` (inherited
    /// included), `None` when not a member (design §6.1 harness token).
    async fn member_access_level(
        &self,
        project: &str,
        username: &str,
    ) -> Result<Option<u32>, FlowError>;
    /// Head SHA of `branch`, `None` when it does not exist.
    async fn branch_sha(&self, project: &str, branch: &str) -> Result<Option<String>, FlowError>;
    /// Branches whose name contains `search`, with their head SHAs.
    async fn branches(
        &self,
        project: &str,
        search: &str,
    ) -> Result<Vec<(String, String)>, FlowError>;
    /// Open merge requests into `target_branch`, optionally from `source_branch`.
    async fn open_merge_requests(
        &self,
        project: &str,
        target_branch: &str,
        source_branch: Option<&str>,
    ) -> Result<Vec<MergeRequest>, FlowError>;
    /// One merge request with its head pipeline.
    async fn merge_request(&self, project: &str, iid: u64) -> Result<MergeRequest, FlowError>;
    /// Latest pipeline that ran for exactly `sha`. GitLab reports an older
    /// commit's pipeline as the MR head pipeline when the head has none.
    async fn pipeline_for_sha(
        &self,
        project: &str,
        sha: &str,
    ) -> Result<Option<Pipeline>, FlowError>;
    /// `failure_reason` of the failed jobs of a pipeline.
    async fn pipeline_failure_reasons(
        &self,
        project: &str,
        pipeline_id: u64,
    ) -> Result<Vec<String>, FlowError>;
    /// Commits of `target` that `sha` does not contain (merge-base compare).
    async fn behind_count(&self, project: &str, sha: &str, target: &str) -> Result<u32, FlowError>;
    /// Commits of a merge request, oldest first.
    async fn merge_request_commits(
        &self,
        project: &str,
        iid: u64,
    ) -> Result<Vec<Commit>, FlowError>;
    /// Paths changed by one commit (old and new paths). For a merge commit
    /// GitLab diffs against the first parent.
    async fn commit_files(&self, project: &str, sha: &str) -> Result<Vec<String>, FlowError>;
    /// Paths that differ between two commits (old and new paths).
    async fn compare_files(
        &self,
        project: &str,
        from: &str,
        to: &str,
    ) -> Result<Vec<String>, FlowError>;
    /// Paths changed by a merge request (old and new paths).
    async fn merge_request_files(&self, project: &str, iid: u64) -> Result<Vec<String>, FlowError>;
    /// Merge exactly `sha`; GitLab refuses when the head moved.
    async fn merge(&self, project: &str, iid: u64, sha: &str) -> Result<(), FlowError>;
}

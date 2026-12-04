//! In-memory [`FlowApi`] for tests: one project of issues plus repositories.
//!
//! Label changes record label events as the current actor (the token user
//! unless [`MemoryFlowApi::act_as`] switches it), so tests can simulate a
//! person editing labels in GitLab.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};

use super::{
    ChildTask, Commit, FlowApi, FlowError, FlowIssue, LabelAction, LabelEvent, MergeRequest, Note,
    Pipeline, ProtectedBranch,
};
use crate::stage::Stage;

#[derive(Debug, Default, Clone)]
pub struct MemoryRepo {
    pub default_branch: String,
    pub protected: Option<ProtectedBranch>,
    /// branch -> head SHA
    pub branches: BTreeMap<String, String>,
    pub merge_requests: Vec<MergeRequest>,
    /// MR iid -> commits, oldest first
    pub commits: HashMap<u64, Vec<Commit>>,
    /// commit SHA -> changed paths
    pub commit_files: HashMap<String, Vec<String>>,
    /// MR iid -> changed paths
    pub mr_files: HashMap<u64, Vec<String>>,
    /// MR iid -> commits of the default branch it lacks
    pub behind: HashMap<u64, u32>,
    /// (from, to) -> paths that differ between the two commits
    pub compares: HashMap<(String, String), Vec<String>>,
    pub merged: Vec<(u64, String)>,
    /// Merge of these MR iids fails.
    pub fail_merge: Vec<u64>,
    /// username -> access level
    pub members: BTreeMap<String, u32>,
    /// commit SHA -> its own latest pipeline
    pub pipelines: BTreeMap<String, Pipeline>,
    /// pipeline id -> `failure_reason` of its failed jobs
    pub job_failures: BTreeMap<u64, Vec<String>>,
}

#[derive(Debug, Default)]
pub struct MemoryState {
    pub user: String,
    pub actor: String,
    pub issues: BTreeMap<u64, FlowIssue>,
    pub notes: BTreeMap<u64, Vec<Note>>,
    pub events: BTreeMap<u64, Vec<LabelEvent>>,
    pub children: BTreeMap<u64, Vec<ChildTask>>,
    pub repos: BTreeMap<String, MemoryRepo>,
    /// Remaining calls that fail with a 503.
    pub fail_next: u32,
    pub next_id: u64,
    /// Monotonic clock for notes and events.
    pub clock: Option<DateTime<Utc>>,
    pub calls: Vec<String>,
    /// Reading the notes of this issue panics (tests of panic isolation).
    pub panic_on_notes: Option<u64>,
    /// How often that panic fired.
    pub panics: u32,
}

pub struct MemoryFlowApi {
    state: Mutex<MemoryState>,
}

impl Default for MemoryFlowApi {
    fn default() -> Self {
        Self::new("symphony-bot")
    }
}

impl MemoryFlowApi {
    pub fn new(user: &str) -> Self {
        Self {
            state: Mutex::new(MemoryState {
                user: user.to_string(),
                actor: user.to_string(),
                next_id: 1,
                ..MemoryState::default()
            }),
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, MemoryState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn add_issue(&self, iid: u64, description: &str, labels: &[&str]) {
        self.lock().issues.insert(
            iid,
            FlowIssue {
                iid,
                title: format!("Issue {iid}"),
                description: description.to_string(),
                labels: labels.iter().map(|l| l.to_string()).collect(),
                closed: false,
            },
        );
    }

    pub fn add_repo(&self, project: &str, repo: MemoryRepo) {
        self.lock().repos.insert(project.to_string(), repo);
    }

    /// Run `f` with label changes and comments attributed to `user`.
    pub fn act_as<T>(&self, user: &str, f: impl FnOnce(&Self) -> T) -> T {
        let previous = std::mem::replace(&mut self.lock().actor, user.to_string());
        let out = f(self);
        self.lock().actor = previous;
        out
    }

    /// Change labels synchronously (test setup / simulated people).
    pub fn edit_labels(&self, iid: u64, add: &[&str], remove: &[&str]) {
        let mut s = self.lock();
        apply_labels(&mut s, iid, add, remove);
    }

    pub fn post_note(&self, iid: u64, body: &str) {
        let mut s = self.lock();
        let author = s.actor.clone();
        push_note(&mut s, iid, body, &author);
    }

    pub fn labels(&self, iid: u64) -> Vec<String> {
        self.lock()
            .issues
            .get(&iid)
            .map(|i| i.labels.clone())
            .unwrap_or_default()
    }

    pub fn note_bodies(&self, iid: u64) -> Vec<String> {
        self.lock()
            .notes
            .get(&iid)
            .map(|n| n.iter().map(|n| n.body.clone()).collect())
            .unwrap_or_default()
    }

    fn call(&self, name: &str) -> Result<MutexGuard<'_, MemoryState>, FlowError> {
        let mut s = self.lock();
        s.calls.push(name.to_string());
        if s.fail_next > 0 {
            s.fail_next -= 1;
            return Err(FlowError::Http {
                method: "GET".into(),
                path: name.into(),
                status: 503,
                body: "unavailable".into(),
            });
        }
        Ok(s)
    }
}

fn tick(s: &mut MemoryState) -> DateTime<Utc> {
    // Strictly increasing, but never ahead of the real clock for long.
    let now = Utc::now();
    let t = match s.clock {
        Some(prev) if prev >= now => prev + Duration::milliseconds(1),
        _ => now,
    };
    s.clock = Some(t);
    t
}

fn push_note(s: &mut MemoryState, iid: u64, body: &str, author: &str) {
    let id = s.next_id;
    s.next_id += 1;
    let created_at = tick(s);
    s.notes.entry(iid).or_default().push(Note {
        id,
        body: body.to_string(),
        author: author.to_string(),
        created_at,
        system: false,
    });
}

fn apply_labels(s: &mut MemoryState, iid: u64, add: &[&str], remove: &[&str]) {
    let actor = s.actor.clone();
    let mut events = Vec::new();
    if let Some(issue) = s.issues.get_mut(&iid) {
        for l in remove {
            if let Some(pos) = issue.labels.iter().position(|x| x.eq_ignore_ascii_case(l)) {
                issue.labels.remove(pos);
                events.push((l.to_string(), LabelAction::Remove));
            }
        }
        for l in add {
            if !issue.labels.iter().any(|x| x.eq_ignore_ascii_case(l)) {
                issue.labels.push(l.to_string());
                events.push((l.to_string(), LabelAction::Add));
            }
        }
    }
    for (label, action) in events {
        let id = s.next_id;
        s.next_id += 1;
        let created_at = tick(s);
        s.events.entry(iid).or_default().push(LabelEvent {
            id,
            label,
            action,
            user: actor.clone(),
            created_at,
        });
    }
}

fn not_found(what: &str) -> FlowError {
    FlowError::Http {
        method: "GET".into(),
        path: what.into(),
        status: 404,
        body: "not found".into(),
    }
}

#[async_trait]
impl FlowApi for MemoryFlowApi {
    async fn current_user(&self) -> Result<String, FlowError> {
        Ok(self.call("current_user")?.user.clone())
    }

    async fn issue(&self, iid: u64) -> Result<FlowIssue, FlowError> {
        self.call("issue")?
            .issues
            .get(&iid)
            .cloned()
            .ok_or_else(|| not_found("issue"))
    }

    async fn set_stage(&self, iid: u64, stage: Stage) -> Result<(), FlowError> {
        let mut s = self.call("set_stage")?;
        let others: Vec<&str> = Stage::all_labels()
            .into_iter()
            .filter(|l| *l != stage.label())
            .collect();
        apply_labels(&mut s, iid, &[stage.label()], &others);
        Ok(())
    }

    async fn add_labels(&self, iid: u64, labels: &[&str]) -> Result<(), FlowError> {
        let mut s = self.call("add_labels")?;
        apply_labels(&mut s, iid, labels, &[]);
        Ok(())
    }

    async fn remove_labels(&self, iid: u64, labels: &[&str]) -> Result<(), FlowError> {
        let mut s = self.call("remove_labels")?;
        apply_labels(&mut s, iid, &[], labels);
        Ok(())
    }

    async fn comment(&self, iid: u64, body: &str) -> Result<(), FlowError> {
        let mut s = self.call("comment")?;
        let author = s.actor.clone();
        push_note(&mut s, iid, body, &author);
        Ok(())
    }

    async fn notes(&self, iid: u64) -> Result<Vec<Note>, FlowError> {
        {
            let mut s = self.lock();
            if s.panic_on_notes == Some(iid) {
                s.panics += 1;
                // Release the lock first: a poisoned mutex would fail every
                // later call, which is not what is being tested.
                drop(s);
                panic!("injected panic reading the notes of #{iid}");
            }
        }
        Ok(self
            .call("notes")?
            .notes
            .get(&iid)
            .cloned()
            .unwrap_or_default())
    }

    async fn label_events(&self, iid: u64) -> Result<Vec<LabelEvent>, FlowError> {
        Ok(self
            .call("label_events")?
            .events
            .get(&iid)
            .cloned()
            .unwrap_or_default())
    }

    async fn child_tasks(&self, iid: u64) -> Result<Vec<ChildTask>, FlowError> {
        Ok(self
            .call("child_tasks")?
            .children
            .get(&iid)
            .cloned()
            .unwrap_or_default())
    }

    async fn close_issue(&self, iid: u64) -> Result<(), FlowError> {
        let mut s = self.call("close_issue")?;
        if let Some(i) = s.issues.get_mut(&iid) {
            i.closed = true;
        }
        Ok(())
    }

    async fn default_branch(&self, project: &str) -> Result<String, FlowError> {
        self.call("default_branch")?
            .repos
            .get(project)
            .map(|r| r.default_branch.clone())
            .ok_or_else(|| not_found(project))
    }

    async fn protected_branch(
        &self,
        project: &str,
        _branch: &str,
    ) -> Result<Option<ProtectedBranch>, FlowError> {
        Ok(self
            .call("protected_branch")?
            .repos
            .get(project)
            .and_then(|r| r.protected.clone()))
    }

    async fn member_access_level(
        &self,
        project: &str,
        username: &str,
    ) -> Result<Option<u32>, FlowError> {
        Ok(self
            .call("member_access_level")?
            .repos
            .get(project)
            .and_then(|r| r.members.get(username).copied()))
    }

    async fn branch_sha(&self, project: &str, branch: &str) -> Result<Option<String>, FlowError> {
        Ok(self
            .call("branch_sha")?
            .repos
            .get(project)
            .and_then(|r| r.branches.get(branch).cloned()))
    }

    async fn branches(
        &self,
        project: &str,
        search: &str,
    ) -> Result<Vec<(String, String)>, FlowError> {
        Ok(self
            .call("branches")?
            .repos
            .get(project)
            .map(|r| {
                r.branches
                    .iter()
                    .filter(|(n, _)| n.contains(search))
                    .map(|(n, s)| (n.clone(), s.clone()))
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn open_merge_requests(
        &self,
        project: &str,
        target_branch: &str,
        source_branch: Option<&str>,
    ) -> Result<Vec<MergeRequest>, FlowError> {
        Ok(self
            .call("open_merge_requests")?
            .repos
            .get(project)
            .map(|r| {
                r.merge_requests
                    .iter()
                    .filter(|m| m.state == "opened" && m.target_branch == target_branch)
                    .filter(|m| source_branch.is_none_or(|s| m.source_branch == s))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn merge_request(&self, project: &str, iid: u64) -> Result<MergeRequest, FlowError> {
        self.call("merge_request")?
            .repos
            .get(project)
            .and_then(|r| r.merge_requests.iter().find(|m| m.iid == iid).cloned())
            .ok_or_else(|| not_found("merge_request"))
    }

    async fn pipeline_for_sha(
        &self,
        project: &str,
        sha: &str,
    ) -> Result<Option<Pipeline>, FlowError> {
        let s = self.call("pipeline_for_sha")?;
        let repo = s.repos.get(project).ok_or_else(|| not_found(project))?;
        let own = repo
            .merge_requests
            .iter()
            .filter_map(|m| m.head_pipeline.as_ref())
            .find(|p| p.sha == sha);
        Ok(repo.pipelines.get(sha).or(own).cloned())
    }

    async fn pipeline_failure_reasons(
        &self,
        project: &str,
        pipeline_id: u64,
    ) -> Result<Vec<String>, FlowError> {
        let s = self.call("pipeline_failure_reasons")?;
        let repo = s.repos.get(project).ok_or_else(|| not_found(project))?;
        Ok(repo
            .job_failures
            .get(&pipeline_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn behind_count(
        &self,
        project: &str,
        sha: &str,
        _target: &str,
    ) -> Result<u32, FlowError> {
        let s = self.call("behind_count")?;
        let repo = s.repos.get(project).ok_or_else(|| not_found(project))?;
        Ok(repo
            .merge_requests
            .iter()
            .find(|m| m.sha == sha)
            .and_then(|m| repo.behind.get(&m.iid).copied())
            .unwrap_or(0))
    }

    async fn merge_request_commits(
        &self,
        project: &str,
        iid: u64,
    ) -> Result<Vec<Commit>, FlowError> {
        Ok(self
            .call("merge_request_commits")?
            .repos
            .get(project)
            .and_then(|r| r.commits.get(&iid).cloned())
            .unwrap_or_default())
    }

    async fn commit_files(&self, project: &str, sha: &str) -> Result<Vec<String>, FlowError> {
        Ok(self
            .call("commit_files")?
            .repos
            .get(project)
            .and_then(|r| r.commit_files.get(sha).cloned())
            .unwrap_or_default())
    }

    async fn compare_files(
        &self,
        project: &str,
        from: &str,
        to: &str,
    ) -> Result<Vec<String>, FlowError> {
        Ok(self
            .call("compare_files")?
            .repos
            .get(project)
            .and_then(|r| r.compares.get(&(from.to_string(), to.to_string())).cloned())
            .unwrap_or_default())
    }

    async fn merge_request_files(&self, project: &str, iid: u64) -> Result<Vec<String>, FlowError> {
        Ok(self
            .call("merge_request_files")?
            .repos
            .get(project)
            .and_then(|r| r.mr_files.get(&iid).cloned())
            .unwrap_or_default())
    }

    async fn merge(&self, project: &str, iid: u64, sha: &str) -> Result<(), FlowError> {
        let mut s = self.call("merge")?;
        let repo = s.repos.get_mut(project).ok_or_else(|| not_found(project))?;
        if repo.fail_merge.contains(&iid) {
            return Err(FlowError::Http {
                method: "PUT".into(),
                path: "merge".into(),
                status: 405,
                body: "Method Not Allowed".into(),
            });
        }
        let Some(m) = repo.merge_requests.iter_mut().find(|m| m.iid == iid) else {
            return Err(not_found("merge_request"));
        };
        if m.sha != sha {
            return Err(FlowError::Http {
                method: "PUT".into(),
                path: "merge".into(),
                status: 409,
                body: "SHA does not match HEAD of source branch".into(),
            });
        }
        m.state = "merged".into();
        repo.merged.push((iid, sha.to_string()));
        Ok(())
    }
}

// --- The same state seen through the polling `Tracker` interface (tests) ---

fn tracker_issue(i: &FlowIssue) -> crate::tracker::TrackerIssue {
    let state = if i.closed {
        "closed".to_string()
    } else {
        i.stage()
            .map(|s| crate::stage::normalize(s.label()))
            .unwrap_or_default()
    };
    crate::tracker::TrackerIssue {
        id: i.iid.to_string(),
        identifier: format!("#{}", i.iid),
        title: i.title.clone(),
        description: Some(i.description.clone()),
        priority: None,
        state,
        branch_name: None,
        url: None,
        labels: i.labels.iter().map(|l| l.to_lowercase()).collect(),
        blocked_by: Vec::new(),
        created_at: None,
        updated_at: None,
    }
}

fn tracker_unavailable() -> crate::tracker::TrackerError {
    crate::tracker::TrackerError::ApiStatus {
        status: 503,
        body: "unavailable".into(),
    }
}

#[async_trait]
impl crate::tracker::Tracker for MemoryFlowApi {
    async fn fetch_candidate_issues(
        &self,
    ) -> Result<Vec<crate::tracker::TrackerIssue>, crate::tracker::TrackerError> {
        let s = self
            .call("fetch_candidates")
            .map_err(|_| tracker_unavailable())?;
        let dispatch = crate::stage::dispatch_labels();
        Ok(s.issues
            .values()
            .filter(|i| !i.closed)
            .filter(|i| {
                i.stage()
                    .is_some_and(|st| dispatch.iter().any(|d| d == st.label()))
            })
            .map(tracker_issue)
            .collect())
    }

    async fn fetch_issues_by_states(
        &self,
        _states: &[String],
    ) -> Result<Vec<crate::tracker::TrackerIssue>, crate::tracker::TrackerError> {
        Ok(Vec::new())
    }

    async fn fetch_issue_states_by_ids(
        &self,
        ids: &[String],
    ) -> Result<Vec<crate::tracker::TrackerIssue>, crate::tracker::TrackerError> {
        let s = self
            .call("fetch_states")
            .map_err(|_| tracker_unavailable())?;
        Ok(ids
            .iter()
            .filter_map(|id| id.parse::<u64>().ok())
            .filter_map(|iid| s.issues.get(&iid))
            .map(tracker_issue)
            .collect())
    }
}

//! Per-issue orchestrator state that must survive restarts (design §5.6):
//! failure counts per stage group, the no-progress streak and the last
//! progress fingerprint.
//!
//! One JSON file per issue under `<workspace_root>/.symphony/state/`. The
//! dev and testing workers of a project share the root; an issue is only
//! handled by one worker at a time, so per-issue files never conflict.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::stage::StageGroup;
use crate::workspace::WorkspaceManager;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupFailures {
    pub count: u32,
    pub last_reason: String,
    pub last_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueRecord {
    /// Keyed by [`StageGroup::as_str`].
    #[serde(default)]
    pub failures: BTreeMap<String, GroupFailures>,
    /// Symphony put `symphony/failed` on the issue; its removal by a person
    /// resets the counters.
    #[serde(default)]
    pub failed_label_set: bool,
    /// Approval records the counters belong to; new approvals reset them.
    #[serde(default)]
    pub approvals_key: Option<String>,
    #[serde(default)]
    pub no_progress_streak: u32,
    /// Progress fingerprint taken before the current run.
    #[serde(default)]
    pub fingerprint: Option<String>,
    /// Command text of the last terminal command ended by the runtime limit.
    #[serde(default)]
    pub last_timed_out_command: Option<String>,
    /// Runs per stage group, for the `run_index` prompt variable.
    #[serde(default)]
    pub runs: BTreeMap<String, u32>,
}

impl IssueRecord {
    pub fn failures(&self, group: StageGroup) -> u32 {
        self.failures.get(group.as_str()).map_or(0, |f| f.count)
    }

    /// Count one failure; returns the new count.
    pub fn add_failure(&mut self, group: StageGroup, reason: &str) -> u32 {
        let f = self.failures.entry(group.as_str().to_string()).or_default();
        f.count += 1;
        f.last_reason = reason.to_string();
        f.last_at = Some(Utc::now());
        f.count
    }

    pub fn last_reason(&self, group: StageGroup) -> Option<&str> {
        self.failures
            .get(group.as_str())
            .map(|f| f.last_reason.as_str())
    }

    pub fn reset_failures(&mut self) {
        self.failures.clear();
        self.failed_label_set = false;
        self.no_progress_streak = 0;
        self.last_timed_out_command = None;
    }
}

/// Where records live. `None` keeps them in memory (tests, no workspace).
pub struct IssueStateStore {
    dir: Option<PathBuf>,
    memory: Mutex<HashMap<String, IssueRecord>>,
}

impl IssueStateStore {
    pub fn new(workspace_root: &Path) -> Self {
        Self {
            dir: Some(workspace_root.join(".symphony").join("state")),
            memory: Mutex::new(HashMap::new()),
        }
    }

    pub fn in_memory() -> Self {
        Self {
            dir: None,
            memory: Mutex::new(HashMap::new()),
        }
    }

    fn path(&self, issue_id: &str) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| {
            d.join(format!(
                "{}.json",
                WorkspaceManager::issue_id_path_key(issue_id)
            ))
        })
    }

    pub fn load(&self, issue_id: &str) -> IssueRecord {
        match self.path(issue_id) {
            Some(p) => std::fs::read_to_string(&p)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            None => self
                .memory
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(issue_id)
                .cloned()
                .unwrap_or_default(),
        }
    }

    pub fn save(&self, issue_id: &str, record: &IssueRecord) {
        let Some(p) = self.path(issue_id) else {
            self.memory
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(issue_id.to_string(), record.clone());
            return;
        };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = p.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(record)?)?;
            std::fs::rename(&tmp, &p)
        };
        if let Err(e) = write() {
            tracing::error!(issue_id, path = %p.display(), error = %e, "failed to persist issue state");
        }
    }

    /// Load, change and save a record; returns the saved record.
    pub fn update(&self, issue_id: &str, f: impl FnOnce(&mut IssueRecord)) -> IssueRecord {
        let mut r = self.load(issue_id);
        f(&mut r);
        self.save(issue_id, &r);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_survive_a_new_store_on_the_same_root() {
        let dir = tempfile::tempdir().unwrap();
        let store = IssueStateStore::new(dir.path());
        store.update("42", |r| {
            assert_eq!(r.add_failure(StageGroup::Dev, "boom"), 1);
            r.no_progress_streak = 2;
        });
        let again = IssueStateStore::new(dir.path()).load("42");
        assert_eq!(again.failures(StageGroup::Dev), 1);
        assert_eq!(again.last_reason(StageGroup::Dev), Some("boom"));
        assert_eq!(again.failures(StageGroup::Spec), 0);
        assert_eq!(again.no_progress_streak, 2);
        assert!(dir.path().join(".symphony/state/i-3432.json").exists());
    }

    #[test]
    fn reset_clears_counters_and_flags() {
        let store = IssueStateStore::in_memory();
        store.update("1", |r| {
            r.add_failure(StageGroup::Spec, "x");
            r.failed_label_set = true;
            r.last_timed_out_command = Some("sleep".into());
        });
        let r = store.update("1", IssueRecord::reset_failures);
        assert_eq!(r.failures(StageGroup::Spec), 0);
        assert!(!r.failed_label_set);
        assert!(r.last_timed_out_command.is_none());
    }
}

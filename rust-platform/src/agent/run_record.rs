//! Run records (design §5.8): one JSON file per harness run under
//! `<workspace_root>/.symphony/runs/<issue_key>/`, kept 30 days and served
//! by `GET /api/v1/runs?issue=<id>`. Everything is redacted before it is
//! written.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::workspace::WorkspaceManager;

/// Output kept per terminal command in the record.
pub const OUTPUT_TAIL_BYTES: usize = 64 * 1024;
/// Records older than this are removed.
pub const RETENTION: Duration = Duration::from_secs(30 * 24 * 3600);
pub const REDACTED: &str = "[已脱敏]";

/// One terminal command the harness ran.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandRecord {
    pub command: String,
    pub cwd: String,
    pub started_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
    /// Ended by `agent.max_tool_runtime_ms`.
    pub timed_out: bool,
    /// Last [`OUTPUT_TAIL_BYTES`] of combined stdout and stderr.
    pub output_tail: String,
}

/// One harness run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub run_id: String,
    pub issue_id: String,
    pub identifier: String,
    pub stage: Option<String>,
    pub attempt: Option<u32>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    /// `finished`, `cancelled`, `failed`, `transient`, `login_lost`.
    pub outcome: String,
    pub reason: Option<String>,
    pub credit_used: f64,
    pub context_usage_percent: Option<f64>,
    /// Steering files kiro loaded (context check, design §5.2).
    pub steering_documents: Vec<String>,
    /// Loaded files outside the workspace (personal configuration).
    pub documents_outside: Vec<String>,
    /// Activity events by kind.
    pub activity: BTreeMap<String, u64>,
    pub last_message: Option<String>,
    pub commands: Vec<CommandRecord>,
    /// Local changes discarded after a read-only stage (design §5.5).
    pub discarded_changes: Vec<String>,
}

fn patterns() -> &'static [(Regex, &'static str)] {
    // Same rules as web-platform's `signals::sanitize`.
    static P: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    P.get_or_init(|| {
        vec![
            (
                Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]+-----.*?(?:-----END [A-Z0-9 ]+-----|\z)")
                    .expect("valid regex"),
                REDACTED,
            ),
            (
                Regex::new(r"(?:glpat-|ghp_|github_pat_|gho_|xoxb-|AKIA)[A-Za-z0-9_\-]*")
                    .expect("valid regex"),
                REDACTED,
            ),
            (
                Regex::new(r#""(refresh_token|access_token|id_token|OPENAI_API_KEY)"\s*:\s*"[^"]*""#)
                    .expect("valid regex"),
                "\"$1\": \"[已脱敏]\"",
            ),
            (
                Regex::new(r#"(?i)\b(password|passwd|secret|api[_-]?key|token|authorization)(\s*[:=]\s*)[^\s,;"']+"#)
                    .expect("valid regex"),
                "$1$2[已脱敏]",
            ),
        ]
    })
}

/// Removes credential patterns and the exact values injected into the run.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    secrets: Vec<String>,
}

const SECRET_NAME_PARTS: [&str; 6] = [
    "TOKEN", "SECRET", "PASSWORD", "PASSWD", "API_KEY", "PRIVATE",
];

impl Redactor {
    /// Values of variables whose name looks like a credential.
    pub fn from_env(env: &[(String, String)]) -> Self {
        let mut secrets: Vec<String> = env
            .iter()
            .filter(|(k, v)| {
                let k = k.to_uppercase();
                v.len() >= 6 && SECRET_NAME_PARTS.iter().any(|p| k.contains(p))
            })
            .map(|(_, v)| v.clone())
            .collect();
        // Longest first, so overlapping values are fully replaced.
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        secrets.dedup();
        Self { secrets }
    }

    pub fn redact(&self, text: &str) -> String {
        let mut out = text.to_string();
        for s in &self.secrets {
            out = out.replace(s.as_str(), REDACTED);
        }
        for (re, rep) in patterns() {
            out = re.replace_all(&out, *rep).into_owned();
        }
        out
    }

    pub fn redact_record(&self, mut r: RunRecord) -> RunRecord {
        let f = |s: &mut String| *s = self.redact(s);
        if let Some(reason) = r.reason.as_mut() {
            f(reason);
        }
        if let Some(m) = r.last_message.as_mut() {
            f(m);
        }
        for c in &mut r.commands {
            f(&mut c.command);
            f(&mut c.output_tail);
        }
        for d in &mut r.discarded_changes {
            f(d);
        }
        r
    }
}

/// Keep the last `max` bytes of `text`, cut at a character boundary.
pub fn tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut cut = text.len() - max;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    text[cut..].to_string()
}

/// Run records of all issues of a workspace root.
#[derive(Debug, Clone)]
pub struct RunStore {
    dir: PathBuf,
}

impl RunStore {
    pub fn new(workspace_root: &Path) -> Self {
        Self {
            dir: workspace_root.join(".symphony").join("runs"),
        }
    }

    fn issue_dir(&self, issue_id: &str) -> PathBuf {
        self.dir.join(WorkspaceManager::issue_id_path_key(issue_id))
    }

    /// Write a record (already redacted) and prune that issue's old ones.
    pub fn write(&self, record: &RunRecord) -> std::io::Result<PathBuf> {
        let dir = self.issue_dir(&record.issue_id);
        std::fs::create_dir_all(&dir)?;
        let started = record.started_at.unwrap_or_else(Utc::now);
        let name = format!(
            "{}-{}.json",
            started.timestamp_millis(),
            record.run_id.replace(['/', '\\'], "_")
        );
        let path = dir.join(name);
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(record)?)?;
        std::fs::rename(&tmp, &path)?;
        prune_dir(&dir, RETENTION);
        Ok(path)
    }

    /// Records of one issue, newest first.
    pub fn list(&self, issue_id: &str, limit: usize) -> Vec<RunRecord> {
        let Ok(entries) = std::fs::read_dir(self.issue_dir(issue_id)) else {
            return Vec::new();
        };
        let mut names: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        names.sort();
        names.reverse();
        names
            .into_iter()
            .take(limit)
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .filter_map(|s| serde_json::from_str(&s).ok())
            .collect()
    }

    /// Remove records older than `age` for every issue.
    pub fn prune(&self, age: Duration) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for e in entries.flatten() {
            if e.path().is_dir() {
                prune_dir(&e.path(), age);
            }
        }
    }
}

fn prune_dir(dir: &Path, age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|el| el > age);
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_removes_injected_values_and_credential_patterns() {
        let r = Redactor::from_env(&[
            ("GITLAB_TOKEN".into(), "s3cr3t-value-123".into()),
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("SHORT_TOKEN".into(), "abc".into()),
        ]);
        let text = "clone https://oauth2:s3cr3t-value-123@gitlab/x.git\n\
                    key glpat-AbC_123 password=hunter2 PATH=/usr/bin:/bin abc\n\
                    {\"access_token\": \"zzz\"}\n-----BEGIN RSA PRIVATE KEY-----\nxx\n-----END RSA PRIVATE KEY-----";
        let out = r.redact(text);
        assert!(!out.contains("s3cr3t-value-123"), "{out}");
        assert!(!out.contains("glpat-AbC_123"));
        assert!(!out.contains("hunter2"));
        assert!(!out.contains("zzz"));
        assert!(!out.contains("BEGIN RSA PRIVATE KEY"));
        assert!(out.contains("/usr/bin:/bin"), "non-secret values stay");
        assert!(out.contains(" abc"), "short values are not exact-replaced");
    }

    #[test]
    fn tail_keeps_the_end_at_a_char_boundary() {
        assert_eq!(tail("abc", 10), "abc");
        assert_eq!(tail("ab中文", 4), "文");
    }

    #[test]
    fn records_are_listed_newest_first_and_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        for (i, run) in ["r1", "r2", "r3"].iter().enumerate() {
            store
                .write(&RunRecord {
                    run_id: run.to_string(),
                    issue_id: "7".into(),
                    started_at: Some(Utc::now() + chrono::Duration::seconds(i as i64)),
                    outcome: "finished".into(),
                    ..RunRecord::default()
                })
                .unwrap();
        }
        let runs: Vec<String> = store.list("7", 2).into_iter().map(|r| r.run_id).collect();
        assert_eq!(runs, vec!["r3", "r2"]);
        assert!(store.list("8", 10).is_empty());
        store.prune(Duration::ZERO);
        std::thread::sleep(Duration::from_millis(10));
        store.prune(Duration::ZERO);
        assert!(store.list("7", 10).is_empty());
    }
}

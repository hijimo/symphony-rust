//! Gate approvals and their anchors (design §3.4).
//!
//! Approvals are recorded by web-platform. Before a dispatch Symphony reads
//! them through [`ApprovalSource`] and compares each approved content hash
//! with the hash of the content on GitLab now. Labels alone never authorize
//! a stage.
//!
//! Anchors (normalized, then `sha256:<hex>`):
//! - G1: the issue description;
//! - G2: the body of the earliest note containing [`SPEC_MARKER`];
//! - G3: the body of the earliest note containing [`TASKS_MARKER`], then a
//!   line `---`, then one line `#<iid> <title>` per child Task by iid.
//!
//! Normalization: CRLF/CR to LF, trailing whitespace removed per line,
//! `[x]`/`[X]` to `[ ]`, leading and trailing blank lines removed.

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::{ChildTask, FlowApi, FlowError, FlowIssue, LabelAction, Note};
use crate::stage::{Gate, Stage};

pub const SPEC_MARKER: &str = "<!-- symphony:spec -->";
pub const TASKS_MARKER: &str = "<!-- symphony:tasks -->";
/// Comment marker when an approved content changed after the gate.
pub const APPROVAL_BLOCKED_MARKER: &str = "<!-- symphony:approval-blocked";
/// Comment marker when an issue was sent back to a review stage.
pub const GATE_REVERTED_MARKER: &str = "<!-- symphony:gate-reverted";

/// Normalize approved content before hashing.
pub fn normalize_anchor(text: &str) -> String {
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<String> = unified
        .split('\n')
        .map(|l| l.trim_end().replace("[x]", "[ ]").replace("[X]", "[ ]"))
        .collect();
    let start = lines
        .iter()
        .position(|l| !l.is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|l| !l.is_empty())
        .map_or(start, |e| e + 1);
    lines[start..end].join("\n")
}

/// `sha256:<hex>` of the normalized content.
pub fn anchor_hash(text: &str) -> String {
    let digest = Sha256::digest(normalize_anchor(text).as_bytes());
    format!("sha256:{}", hex::encode(digest))
}

/// G3 anchor text: Task list comment plus the child Tasks.
pub fn g3_anchor(tasks_body: &str, children: &[ChildTask]) -> String {
    let mut sorted: Vec<&ChildTask> = children.iter().collect();
    sorted.sort_by_key(|t| t.iid);
    let lines: Vec<String> = sorted
        .iter()
        .map(|t| format!("#{} {}", t.iid, t.title.trim()))
        .collect();
    format!(
        "{}\n---\n{}",
        normalize_anchor(tasks_body),
        lines.join("\n")
    )
}

/// Earliest user note carrying `marker`.
pub fn marked_note<'a>(notes: &'a [Note], marker: &str) -> Option<&'a Note> {
    notes
        .iter()
        .filter(|n| !n.system && n.body.contains(marker))
        .min_by_key(|n| (n.created_at, n.id))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateApproval {
    pub gate: String,
    pub content_hash: String,
    #[serde(default)]
    pub approved_by: String,
    #[serde(default)]
    pub approved_at: String,
}

/// Response of `GET /internal/v1/approvals?project=<path>&iid=<iid>`.
/// Only approvals that are still valid are listed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRecords {
    /// `full`, `plan` or `fast`.
    #[serde(default = "default_track")]
    pub track: String,
    /// Gates waived by the track, recorded by Symphony.
    #[serde(default)]
    pub exempt: Vec<String>,
    #[serde(default)]
    pub gates: Vec<GateApproval>,
    /// Gate approvers by gate (`G3` → usernames); missing or empty means any
    /// project member.
    #[serde(default)]
    pub approvers: BTreeMap<String, Vec<String>>,
    /// Head SHAs a person confirmed in Merge Review (design §6.2 item 9).
    #[serde(default)]
    pub merge_confirmations: Vec<String>,
    /// What people did in Symphony recently, newest first. web-platform
    /// uses the project token too, so its label changes look like the
    /// agent's in GitLab (decision 45).
    #[serde(default)]
    pub human_actions: Vec<HumanAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanAction {
    pub kind: String,
    /// RFC 3339.
    pub at: String,
}

fn default_track() -> String {
    "full".to_string()
}

impl ApprovalRecords {
    pub fn approval(&self, gate: Gate) -> Option<&GateApproval> {
        self.gates.iter().find(|g| g.gate == gate.as_str())
    }

    pub fn is_exempt(&self, gate: Gate) -> bool {
        self.exempt.iter().any(|g| g == gate.as_str())
    }

    /// Identity of the current approvals; a change resets failure counters.
    pub fn key(&self) -> String {
        let mut parts: Vec<String> = self
            .gates
            .iter()
            .map(|g| format!("{}={}", g.gate, g.content_hash))
            .collect();
        parts.extend(self.exempt.iter().map(|g| format!("{g}=exempt")));
        parts.sort();
        parts.join(",")
    }

    /// Whether a person acted on the issue in Symphony at or after `since`.
    pub fn human_action_since(&self, since: chrono::DateTime<chrono::Utc>) -> bool {
        self.human_actions.iter().any(|a| {
            chrono::DateTime::parse_from_rfc3339(&a.at)
                .or_else(|_| {
                    chrono::NaiveDateTime::parse_from_str(&a.at, "%Y-%m-%d %H:%M:%S")
                        .map(|t| t.and_utc().fixed_offset())
                })
                .is_ok_and(|t| t >= since)
        })
    }

    /// Whether `user` may approve `gate`.
    pub fn may_approve(&self, gate: Gate, user: &str) -> bool {
        self.approvers
            .get(gate.as_str())
            .is_none_or(|list| list.is_empty() || list.iter().any(|u| u == user))
    }
}

#[derive(Debug, Error)]
pub enum ApprovalError {
    #[error("approval records unavailable: {0}")]
    Unavailable(String),
}

/// Where approval records come from (web-platform in production).
#[async_trait]
pub trait ApprovalSource: Send + Sync {
    async fn records(&self, project: &str, iid: u64) -> Result<ApprovalRecords, ApprovalError>;
    /// Invalidate `from` and every later gate (an issue went back to review).
    async fn invalidate(
        &self,
        project: &str,
        iid: u64,
        from: Gate,
        reason: &str,
    ) -> Result<(), ApprovalError>;
}

/// web-platform's internal API. `base_url` is `SYMPHONY_WEB_URL`, `token` is
/// `SYMPHONY_INTERNAL_TOKEN` (never passed to the harness).
pub struct HttpApprovalSource {
    client: reqwest::Client,
    base_url: String,
    token: String,
}

impl HttpApprovalSource {
    pub fn new(base_url: &str, token: &str) -> Result<Self, ApprovalError> {
        let client = crate::proxy::proxy_aware_client_builder()
            .map_err(|e| ApprovalError::Unavailable(e.to_string()))?
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|e| ApprovalError::Unavailable(e.to_string()))?;
        Ok(Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.to_string(),
        })
    }
}

#[async_trait]
impl ApprovalSource for HttpApprovalSource {
    async fn records(&self, project: &str, iid: u64) -> Result<ApprovalRecords, ApprovalError> {
        let resp = self
            .client
            .get(format!("{}/internal/v1/approvals", self.base_url))
            .bearer_auth(&self.token)
            .query(&[("project", project), ("iid", &iid.to_string())])
            .send()
            .await
            .map_err(|e| ApprovalError::Unavailable(e.to_string()))?;
        match resp.status().as_u16() {
            404 => Ok(ApprovalRecords {
                track: default_track(),
                ..ApprovalRecords::default()
            }),
            s if (200..300).contains(&s) => resp
                .json()
                .await
                .map_err(|e| ApprovalError::Unavailable(format!("bad response: {e}"))),
            s => Err(ApprovalError::Unavailable(format!("status {s}"))),
        }
    }

    async fn invalidate(
        &self,
        project: &str,
        iid: u64,
        from: Gate,
        reason: &str,
    ) -> Result<(), ApprovalError> {
        let resp = self
            .client
            .post(format!(
                "{}/internal/v1/approvals/invalidate",
                self.base_url
            ))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({
                "project": project, "iid": iid, "from_gate": from.as_str(), "reason": reason
            }))
            .send()
            .await
            .map_err(|e| ApprovalError::Unavailable(e.to_string()))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(ApprovalError::Unavailable(format!(
                "status {}",
                resp.status()
            )))
        }
    }
}

/// `gate.enforce: false`: every gate counts as waived (development only).
pub struct OpenApprovalSource;

#[async_trait]
impl ApprovalSource for OpenApprovalSource {
    async fn records(&self, _project: &str, _iid: u64) -> Result<ApprovalRecords, ApprovalError> {
        Ok(ApprovalRecords {
            track: "fast".into(),
            exempt: vec!["G1".into(), "G2".into(), "G3".into()],
            ..ApprovalRecords::default()
        })
    }

    async fn invalidate(&self, _: &str, _: u64, _: Gate, _: &str) -> Result<(), ApprovalError> {
        Ok(())
    }
}

/// No source configured while gates are enforced: nothing is dispatched.
pub struct MissingApprovalSource;

#[async_trait]
impl ApprovalSource for MissingApprovalSource {
    async fn records(&self, _project: &str, _iid: u64) -> Result<ApprovalRecords, ApprovalError> {
        Err(ApprovalError::Unavailable(
            "SYMPHONY_WEB_URL / SYMPHONY_INTERNAL_TOKEN not set".into(),
        ))
    }

    async fn invalidate(&self, _: &str, _: u64, _: Gate, _: &str) -> Result<(), ApprovalError> {
        Err(ApprovalError::Unavailable("not configured".into()))
    }
}

/// In-memory approvals for tests.
#[derive(Default)]
pub struct MemoryApprovalSource {
    pub records: Mutex<BTreeMap<u64, ApprovalRecords>>,
    pub invalidations: Mutex<Vec<(u64, Gate)>>,
}

impl MemoryApprovalSource {
    /// Record an approval of `gate` for the given anchor text.
    pub fn approve(&self, iid: u64, gate: Gate, anchor_text: &str) {
        let mut all = self.records.lock().unwrap_or_else(|p| p.into_inner());
        let r = all.entry(iid).or_insert_with(|| ApprovalRecords {
            track: default_track(),
            ..ApprovalRecords::default()
        });
        r.gates.retain(|g| g.gate != gate.as_str());
        r.gates.push(GateApproval {
            gate: gate.as_str().to_string(),
            content_hash: anchor_hash(anchor_text),
            approved_by: "approver".into(),
            approved_at: chrono::Utc::now().to_rfc3339(),
        });
    }

    /// A person's action in Symphony, now.
    pub fn human_action(&self, iid: u64, kind: &str) {
        let mut all = self.records.lock().unwrap_or_else(|p| p.into_inner());
        let r = all.entry(iid).or_insert_with(|| ApprovalRecords {
            track: default_track(),
            ..ApprovalRecords::default()
        });
        r.human_actions.insert(
            0,
            HumanAction {
                kind: kind.to_string(),
                at: chrono::Utc::now().to_rfc3339(),
            },
        );
    }

    pub fn set(&self, iid: u64, records: ApprovalRecords) {
        self.records
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(iid, records);
    }
}

#[async_trait]
impl ApprovalSource for MemoryApprovalSource {
    async fn records(&self, _project: &str, iid: u64) -> Result<ApprovalRecords, ApprovalError> {
        Ok(self
            .records
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&iid)
            .cloned()
            .unwrap_or_else(|| ApprovalRecords {
                track: default_track(),
                ..ApprovalRecords::default()
            }))
    }

    async fn invalidate(
        &self,
        _project: &str,
        iid: u64,
        from: Gate,
        _reason: &str,
    ) -> Result<(), ApprovalError> {
        self.invalidations
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((iid, from));
        if let Some(r) = self
            .records
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_mut(&iid)
        {
            r.gates
                .retain(|g| Gate::parse(&g.gate).is_some_and(|gate| gate < from));
        }
        Ok(())
    }
}

/// Why a gate does not hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidGate {
    pub gate: Gate,
    /// `missing` (never approved) or `changed` (content differs now).
    pub reason: &'static str,
}

/// Current anchor text of `gate`; `None` when the anchored content is gone.
pub async fn current_anchor(
    api: &dyn FlowApi,
    issue: &FlowIssue,
    gate: Gate,
) -> Result<Option<String>, FlowError> {
    match gate {
        Gate::G1 => Ok(Some(issue.description.clone())),
        Gate::G2 => {
            let notes = api.notes(issue.iid).await?;
            Ok(marked_note(&notes, SPEC_MARKER).map(|n| n.body.clone()))
        }
        Gate::G3 => {
            let notes = api.notes(issue.iid).await?;
            let Some(tasks) = marked_note(&notes, TASKS_MARKER) else {
                return Ok(None);
            };
            let children = api.child_tasks(issue.iid).await?;
            Ok(Some(g3_anchor(&tasks.body, &children)))
        }
    }
}

/// A whitelisted fast-track label added by a G3 approver (design §3.1):
/// the person is not an agent account (token user, harness account) and
/// may approve G3.
pub async fn fast_track_by_label(
    api: &dyn FlowApi,
    issue: &FlowIssue,
    records: &ApprovalRecords,
    fast_labels: &[String],
    agent_users: &[String],
) -> Result<bool, FlowError> {
    let present: Vec<&String> = fast_labels.iter().filter(|l| issue.has_label(l)).collect();
    if present.is_empty() {
        return Ok(false);
    }
    let events = api.label_events(issue.iid).await?;
    Ok(present.iter().any(|label| {
        events
            .iter()
            .rev()
            .find(|e| e.action == LabelAction::Add && e.label.eq_ignore_ascii_case(label))
            .is_some_and(|e| {
                !agent_users.contains(&e.user) && records.may_approve(Gate::G3, &e.user)
            })
    }))
}

/// Gates required for `stage` that do not hold now.
pub async fn check(
    api: &dyn FlowApi,
    records: &ApprovalRecords,
    issue: &FlowIssue,
    stage: Stage,
    fast_labels: &[String],
    agent_users: &[String],
) -> Result<Vec<InvalidGate>, FlowError> {
    let required = stage.required_gates();
    if required.is_empty()
        || fast_track_by_label(api, issue, records, fast_labels, agent_users).await?
    {
        return Ok(Vec::new());
    }
    let mut invalid = Vec::new();
    for &gate in required {
        if records.is_exempt(gate) {
            continue;
        }
        let Some(approval) = records.approval(gate) else {
            invalid.push(InvalidGate {
                gate,
                reason: "missing",
            });
            continue;
        };
        let now = current_anchor(api, issue, gate).await?;
        if now.as_deref().map(anchor_hash).as_deref() != Some(approval.content_hash.as_str()) {
            invalid.push(InvalidGate {
                gate,
                reason: "changed",
            });
        }
    }
    Ok(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_ignores_line_endings_trailing_space_and_ticks() {
        let a = "## 验收标准\r\n- [x] one  \r\n- [ ] two\r\n\r\n";
        let b = "\n## 验收标准\n- [ ] one\n- [X] two";
        assert_eq!(anchor_hash(a), anchor_hash(b));
        assert_ne!(
            anchor_hash(a),
            anchor_hash("## 验收标准\n- [ ] one\n- [ ] three")
        );
        assert!(anchor_hash("x").starts_with("sha256:"));
        assert_eq!(anchor_hash("x").len(), "sha256:".len() + 64);
    }

    #[test]
    fn g3_anchor_lists_tasks_by_iid() {
        let tasks = vec![
            ChildTask {
                iid: 9,
                title: "B ".into(),
                closed: true,
            },
            ChildTask {
                iid: 7,
                title: "A".into(),
                closed: false,
            },
        ];
        assert_eq!(
            g3_anchor("<!-- symphony:tasks -->\nplan  \n", &tasks),
            "<!-- symphony:tasks -->\nplan\n---\n#7 A\n#9 B"
        );
    }

    /// web-platform (`sdlc::requirement::anchor`) asserts the same vectors.
    #[test]
    fn hashes_match_web_platform_vectors() {
        assert_eq!(
            anchor_hash("## 验收标准\r\n- [x] one  \r\n- [ ] two\r\n\r\n"),
            "sha256:6440d5938a5ce35427fe445538bbd66a5c4403e069c5cd57ca8531bf24583abc"
        );
        assert_eq!(
            anchor_hash("<!-- symphony:tasks -->\nplan\n---\n#7 A\n#9 B"),
            "sha256:3a2c48d47787790aa1f8c6c69bf288549bf0364dda36338c48ff7f8ba5e7ba46"
        );
    }

    #[test]
    fn records_parse_with_defaults_and_answer_questions() {
        let r: ApprovalRecords = serde_json::from_str(
            r#"{"gates":[{"gate":"G1","content_hash":"sha256:ab"}],"approvers":{"G3":["alice"]}}"#,
        )
        .unwrap();
        assert_eq!(r.track, "full");
        assert!(r.approval(Gate::G1).is_some() && r.approval(Gate::G2).is_none());
        assert!(r.may_approve(Gate::G3, "alice") && !r.may_approve(Gate::G3, "bob"));
        assert!(r.may_approve(Gate::G1, "bob"));
        assert_eq!(r.key(), "G1=sha256:ab");
    }
}

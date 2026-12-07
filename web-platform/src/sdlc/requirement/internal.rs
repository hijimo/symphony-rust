//! Internal API for rust-platform (appendix D.2): approval records before
//! every dispatch, and invalidation when an issue goes back to review.
//!
//! Each project has its own bearer token, derived from the encryption key
//! and the project id, so it survives web-platform restarts without being
//! stored, and a rust-platform process can only read its own project.
//! web-platform passes it as `SYMPHONY_INTERNAL_TOKEN`; rust-platform never
//! passes it to the harness.

use std::collections::BTreeMap;

use hmac::{Hmac, KeyInit, Mac};
use rusqlite::params;
use serde::Serialize;
use sha2::Sha256;

use super::{store, Gate, Track, GATES};
use crate::error::WebPlatformError;
use crate::AppState;

/// Bearer token of `project_id`'s rust-platform process.
pub fn token(encryption_key: &[u8; 32], project_id: i64) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(encryption_key).expect("hmac accepts any key");
    mac.update(format!("symphony-internal-api:v1:{project_id}").as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

fn eq_ct(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `SYMPHONY_WEB_URL` for rust-platform: `SYMPHONY_WEB_URL` of this process
/// when set, else the loopback address of `SERVER_PORT`.
pub fn web_url() -> String {
    std::env::var("SYMPHONY_WEB_URL")
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            let port = std::env::var("SERVER_PORT").unwrap_or_else(|_| "3000".into());
            format!("http://127.0.0.1:{}", port.trim())
        })
}

/// GitLab project of Symphony with path `path` whose token is `bearer`.
pub fn authorize(
    app: &AppState,
    path: &str,
    bearer: Option<&str>,
) -> Result<i64, WebPlatformError> {
    let bearer = bearer.ok_or(WebPlatformError::Unauthorized)?;
    let c = app.repo.pool().get()?;
    let mut stmt = c.prepare(
        "SELECT id FROM projects WHERE platform = 'gitlab'
         AND lower(namespace || '/' || repo_name) = lower(?1)",
    )?;
    let ids: Vec<i64> = stmt
        .query_map(params![path.trim()], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    ids.into_iter()
        .find(|id| {
            eq_ct(
                token(&app.encryption_key, *id).as_bytes(),
                bearer.trim().as_bytes(),
            )
        })
        .ok_or(WebPlatformError::Unauthorized)
}

#[derive(Debug, Serialize)]
pub struct GateRecord {
    pub gate: String,
    pub content_hash: String,
    pub approved_by: String,
    pub approved_at: String,
}

/// Response of `GET /internal/v1/approvals` (field names as rust-platform
/// `flow::approvals::ApprovalRecords`).
#[derive(Debug, Serialize)]
pub struct ApprovalRecords {
    pub track: String,
    pub exempt: Vec<String>,
    pub gates: Vec<GateRecord>,
    pub approvers: BTreeMap<String, Vec<String>>,
    pub merge_confirmations: Vec<String>,
    /// Recent actions people took in Symphony, newest first. rust-platform
    /// uses them to tell a person's label change from the agent's: both
    /// use the project token (decision 45).
    pub human_actions: Vec<HumanAction>,
}

#[derive(Debug, Serialize)]
pub struct HumanAction {
    pub kind: String,
    pub at: String,
}

/// Track of a requirement: Symphony's own issues are fast (decision 53),
/// otherwise the recorded track, `full` without a record.
pub fn track_of(app: &AppState, project_id: i64, iid: u64) -> Result<Track, WebPlatformError> {
    let pool = app.repo.pool();
    if crate::sdlc::symphony_issues::opened_by_symphony(&pool, project_id, iid)? {
        return Ok(Track::Fast);
    }
    Ok(store::get(&pool, project_id, iid)?.map_or(Track::Full, |r| r.track))
}

pub async fn records(
    app: &AppState,
    project_id: i64,
    iid: u64,
) -> Result<ApprovalRecords, WebPlatformError> {
    let pool = app.repo.pool();
    let track = track_of(app, project_id, iid)?;
    let gates = store::valid_approvals(&pool, project_id, iid)?
        .into_iter()
        .map(|a| GateRecord {
            gate: a.gate.as_str().to_string(),
            content_hash: a.content_hash,
            approved_by: a.approver_name,
            approved_at: a.approved_at,
        })
        .collect();
    let approvers = app
        .sdlc
        .store
        .gate_approvers(project_id)
        .await?
        .into_iter()
        .filter(|(_, list)| !list.is_empty())
        .map(|(gate, list)| (gate, list.into_iter().map(|a| a.username).collect()))
        .collect();
    let merge_confirmations = store::merge_confirmations(&pool, project_id, iid)?
        .into_iter()
        .map(|c| c.head_sha)
        .collect();
    let mut human_actions: Vec<HumanAction> = store::events(&pool, project_id, iid)?
        .into_iter()
        .filter(|e| e.actor.is_some())
        .map(|e| HumanAction {
            kind: e.kind,
            at: e.created_at,
        })
        .collect();
    human_actions.reverse();
    human_actions.truncate(20);
    Ok(ApprovalRecords {
        track: track.as_str().to_string(),
        exempt: track
            .exempt()
            .iter()
            .map(|g| g.as_str().to_string())
            .collect(),
        gates,
        approvers,
        merge_confirmations,
        human_actions,
    })
}

/// rust-platform found approved content changed before a spec/plan run and
/// moved the issue back to review (design §3.4).
pub fn invalidate(
    app: &AppState,
    project_id: i64,
    iid: u64,
    from: Gate,
    reason: &str,
) -> Result<usize, WebPlatformError> {
    let pool = app.repo.pool();
    let n = store::invalidate_from(&pool, project_id, iid, from, reason)?;
    store::add_event(
        &pool,
        project_id,
        iid,
        "invalidated",
        Some(from),
        None,
        Some(reason),
    )?;
    Ok(n)
}

/// Gates `from` and later.
pub fn gates_from(from: Gate) -> Vec<Gate> {
    GATES.into_iter().filter(|g| *g >= from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_stable_per_project_and_differ_between_projects() {
        let k = [7u8; 32];
        assert_eq!(token(&k, 1), token(&k, 1));
        assert_ne!(token(&k, 1), token(&k, 2));
        assert_ne!(token(&k, 1), token(&[8u8; 32], 1));
        assert_eq!(token(&k, 1).len(), 64);
    }
}

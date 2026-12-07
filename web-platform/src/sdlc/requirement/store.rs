//! Requirement records, gate approvals, Merge Review confirmations and
//! requirement events (V031, design §3.4, §9.5).

use std::collections::HashMap;

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use super::{Gate, Kind, Track};
use crate::db::DbPool;
use crate::error::WebPlatformError;

type Result<T> = std::result::Result<T, WebPlatformError>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Requirement {
    pub project_id: i64,
    pub issue_iid: u64,
    pub track: Track,
    pub kind: Kind,
    pub created_by: Option<i64>,
    pub signal_id: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    pub id: i64,
    pub gate: Gate,
    pub content_hash: String,
    pub snapshot_note_id: Option<u64>,
    pub approved_by: Option<i64>,
    pub approver_name: String,
    pub approved_at: String,
    pub invalidated_at: Option<String>,
    pub invalidated_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeConfirmation {
    pub head_sha: String,
    pub confirmer_name: String,
    pub confirmed_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub kind: String,
    pub gate: Option<String>,
    pub actor: Option<i64>,
    pub detail: Option<String>,
    pub created_at: String,
}

/// New requirement record; an existing record keeps its values.
pub struct NewRequirement {
    pub project_id: i64,
    pub issue_iid: u64,
    pub track: Track,
    pub kind: Kind,
    pub created_by: Option<i64>,
    pub signal_id: Option<i64>,
}

pub fn insert(pool: &DbPool, r: &NewRequirement) -> Result<()> {
    pool.get()?.execute(
        "INSERT OR IGNORE INTO requirements (project_id, issue_iid, track, kind, created_by, signal_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            r.project_id,
            r.issue_iid as i64,
            r.track.as_str(),
            r.kind.as_str(),
            r.created_by,
            r.signal_id
        ],
    )?;
    Ok(())
}

pub fn get(pool: &DbPool, project_id: i64, iid: u64) -> Result<Option<Requirement>> {
    let c = pool.get()?;
    Ok(c.query_row(
        "SELECT project_id, issue_iid, track, kind, created_by, signal_id, created_at
         FROM requirements WHERE project_id = ?1 AND issue_iid = ?2",
        params![project_id, iid as i64],
        |r| {
            Ok(Requirement {
                project_id: r.get(0)?,
                issue_iid: r.get::<_, i64>(1)? as u64,
                track: Track::parse(&r.get::<_, String>(2)?).unwrap_or(Track::Full),
                kind: Kind::parse(&r.get::<_, String>(3)?).unwrap_or(Kind::Feature),
                created_by: r.get(4)?,
                signal_id: r.get(5)?,
                created_at: r.get(6)?,
            })
        },
    )
    .optional()?)
}

/// Requirement records of a project, newest first.
pub fn list(pool: &DbPool, project_id: i64) -> Result<Vec<Requirement>> {
    let c = pool.get()?;
    let mut stmt = c.prepare(
        "SELECT project_id, issue_iid, track, kind, created_by, signal_id, created_at
         FROM requirements WHERE project_id = ?1 ORDER BY id DESC",
    )?;
    let rows = stmt.query_map(params![project_id], |r| {
        Ok(Requirement {
            project_id: r.get(0)?,
            issue_iid: r.get::<_, i64>(1)? as u64,
            track: Track::parse(&r.get::<_, String>(2)?).unwrap_or(Track::Full),
            kind: Kind::parse(&r.get::<_, String>(3)?).unwrap_or(Kind::Feature),
            created_by: r.get(4)?,
            signal_id: r.get(5)?,
            created_at: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Symphony usernames of the people who submitted the project's
/// requirements, by issue. GitLab names the token account as author.
pub fn submitters(pool: &DbPool, project_id: i64) -> Result<HashMap<u64, String>> {
    let c = pool.get()?;
    let mut stmt = c.prepare(
        "SELECT r.issue_iid, u.username FROM requirements r
         JOIN users u ON u.id = r.created_by WHERE r.project_id = ?1",
    )?;
    let rows = stmt.query_map(params![project_id], |r| {
        Ok((r.get::<_, i64>(0)? as u64, r.get::<_, String>(1)?))
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

fn approval_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Approval> {
    Ok(Approval {
        id: r.get(0)?,
        gate: Gate::parse(&r.get::<_, String>(1)?).unwrap_or(Gate::G1),
        content_hash: r.get(2)?,
        snapshot_note_id: r.get::<_, Option<i64>>(3)?.map(|v| v as u64),
        approved_by: r.get(4)?,
        approver_name: r.get(5)?,
        approved_at: r.get(6)?,
        invalidated_at: r.get(7)?,
        invalidated_reason: r.get(8)?,
    })
}

const APPROVAL_COLS: &str = "id, gate, content_hash, snapshot_note_id, approved_by, approver_name, approved_at, invalidated_at, invalidated_reason";

/// Approvals that still hold, by gate.
pub fn valid_approvals(pool: &DbPool, project_id: i64, iid: u64) -> Result<Vec<Approval>> {
    let c = pool.get()?;
    let mut stmt = c.prepare(&format!(
        "SELECT {APPROVAL_COLS} FROM gate_approvals
         WHERE project_id = ?1 AND issue_iid = ?2 AND invalidated_at IS NULL
         ORDER BY gate"
    ))?;
    let rows = stmt.query_map(params![project_id, iid as i64], approval_row)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Every approval ever recorded, oldest first.
pub fn approval_history(pool: &DbPool, project_id: i64, iid: u64) -> Result<Vec<Approval>> {
    let c = pool.get()?;
    let mut stmt = c.prepare(&format!(
        "SELECT {APPROVAL_COLS} FROM gate_approvals
         WHERE project_id = ?1 AND issue_iid = ?2 ORDER BY id"
    ))?;
    let rows = stmt.query_map(params![project_id, iid as i64], approval_row)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub struct NewApproval<'a> {
    pub project_id: i64,
    pub issue_iid: u64,
    pub gate: Gate,
    pub content_hash: &'a str,
    pub snapshot_note_id: Option<u64>,
    pub approved_by: Option<i64>,
    pub approver_name: &'a str,
}

/// Record an approval; an earlier valid approval of the gate is replaced.
pub fn record_approval(pool: &DbPool, a: &NewApproval<'_>) -> Result<()> {
    let mut c = pool.get()?;
    let tx = c.transaction()?;
    tx.execute(
        "UPDATE gate_approvals SET invalidated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
             invalidated_reason = '重新批准'
         WHERE project_id = ?1 AND issue_iid = ?2 AND gate = ?3 AND invalidated_at IS NULL",
        params![a.project_id, a.issue_iid as i64, a.gate.as_str()],
    )?;
    tx.execute(
        "INSERT INTO gate_approvals (project_id, issue_iid, gate, content_hash, snapshot_note_id, approved_by, approver_name)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            a.project_id,
            a.issue_iid as i64,
            a.gate.as_str(),
            a.content_hash,
            a.snapshot_note_id.map(|v| v as i64),
            a.approved_by,
            a.approver_name
        ],
    )?;
    tx.commit()?;
    Ok(())
}

/// Invalidate `from` and every later gate; returns how many approvals ended.
pub fn invalidate_from(
    pool: &DbPool,
    project_id: i64,
    iid: u64,
    from: Gate,
    reason: &str,
) -> Result<usize> {
    let gates: Vec<&str> = super::GATES
        .iter()
        .filter(|g| **g >= from)
        .map(|g| g.as_str())
        .collect();
    let c = pool.get()?;
    let mut n = 0;
    for g in gates {
        n += c.execute(
            "UPDATE gate_approvals SET invalidated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                 invalidated_reason = ?4
             WHERE project_id = ?1 AND issue_iid = ?2 AND gate = ?3 AND invalidated_at IS NULL",
            params![project_id, iid as i64, g, reason],
        )?;
    }
    Ok(n)
}

pub fn add_merge_confirmation(
    pool: &DbPool,
    project_id: i64,
    iid: u64,
    head_sha: &str,
    user_id: Option<i64>,
    name: &str,
) -> Result<()> {
    pool.get()?.execute(
        "INSERT OR IGNORE INTO merge_confirmations (project_id, issue_iid, head_sha, confirmed_by, confirmer_name)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![project_id, iid as i64, head_sha, user_id, name],
    )?;
    Ok(())
}

pub fn merge_confirmations(
    pool: &DbPool,
    project_id: i64,
    iid: u64,
) -> Result<Vec<MergeConfirmation>> {
    let c = pool.get()?;
    let mut stmt = c.prepare(
        "SELECT head_sha, confirmer_name, confirmed_at FROM merge_confirmations
         WHERE project_id = ?1 AND issue_iid = ?2 ORDER BY id",
    )?;
    let rows = stmt.query_map(params![project_id, iid as i64], |r| {
        Ok(MergeConfirmation {
            head_sha: r.get(0)?,
            confirmer_name: r.get(1)?,
            confirmed_at: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub fn add_event(
    pool: &DbPool,
    project_id: i64,
    iid: u64,
    kind: &str,
    gate: Option<Gate>,
    actor: Option<i64>,
    detail: Option<&str>,
) -> Result<()> {
    pool.get()?.execute(
        "INSERT INTO requirement_events (project_id, issue_iid, kind, gate, actor, detail)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            project_id,
            iid as i64,
            kind,
            gate.map(|g| g.as_str()),
            actor,
            detail
        ],
    )?;
    Ok(())
}

pub fn events(pool: &DbPool, project_id: i64, iid: u64) -> Result<Vec<Event>> {
    let c = pool.get()?;
    let mut stmt = c.prepare(
        "SELECT kind, gate, actor, detail, created_at FROM requirement_events
         WHERE project_id = ?1 AND issue_iid = ?2 ORDER BY id",
    )?;
    let rows = stmt.query_map(params![project_id, iid as i64], |r| {
        Ok(Event {
            kind: r.get(0)?,
            gate: r.get(1)?,
            actor: r.get(2)?,
            detail: r.get(3)?,
            created_at: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool() -> (tempfile::TempDir, DbPool) {
        let dir = tempfile::tempdir().unwrap();
        let pool = crate::db::init_pool(dir.path().join("t.db").to_str().unwrap());
        pool.get()
            .unwrap()
            .execute(
                "INSERT INTO projects (id, name, git_url, platform, namespace, repo_name)
                 VALUES (1, 'p', 'http://g/x/y', 'gitlab', 'x', 'y')",
                [],
            )
            .unwrap();
        (dir, pool)
    }

    fn approve(pool: &DbPool, gate: Gate, hash: &str) {
        record_approval(
            pool,
            &NewApproval {
                project_id: 1,
                issue_iid: 5,
                gate,
                content_hash: hash,
                snapshot_note_id: Some(9),
                approved_by: None,
                approver_name: "alice",
            },
        )
        .unwrap();
    }

    #[test]
    fn reapproval_replaces_and_invalidation_cascades_downstream() {
        let (_d, pool) = pool();
        approve(&pool, Gate::G1, "sha256:a");
        approve(&pool, Gate::G1, "sha256:b");
        approve(&pool, Gate::G2, "sha256:c");
        approve(&pool, Gate::G3, "sha256:d");
        let valid = valid_approvals(&pool, 1, 5).unwrap();
        assert_eq!(
            valid
                .iter()
                .map(|a| (a.gate, a.content_hash.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Gate::G1, "sha256:b"),
                (Gate::G2, "sha256:c"),
                (Gate::G3, "sha256:d")
            ]
        );
        assert_eq!(
            invalidate_from(&pool, 1, 5, Gate::G2, "退回 Spec").unwrap(),
            2
        );
        let valid = valid_approvals(&pool, 1, 5).unwrap();
        assert_eq!(valid.len(), 1);
        assert_eq!(valid[0].gate, Gate::G1);
        let history = approval_history(&pool, 1, 5).unwrap();
        assert_eq!(history.len(), 4);
        assert_eq!(history[0].invalidated_reason.as_deref(), Some("重新批准"));
        assert_eq!(history[3].invalidated_reason.as_deref(), Some("退回 Spec"));
    }

    #[test]
    fn requirement_record_keeps_its_first_track() {
        let (_d, pool) = pool();
        let new = |track| NewRequirement {
            project_id: 1,
            issue_iid: 5,
            track,
            kind: Kind::Bug,
            created_by: None,
            signal_id: Some(3),
        };
        insert(&pool, &new(Track::Plan)).unwrap();
        insert(&pool, &new(Track::Full)).unwrap();
        let r = get(&pool, 1, 5).unwrap().unwrap();
        assert_eq!(
            (r.track, r.kind, r.signal_id),
            (Track::Plan, Kind::Bug, Some(3))
        );
        assert!(get(&pool, 1, 6).unwrap().is_none());
        add_merge_confirmation(&pool, 1, 5, "abc", None, "bob").unwrap();
        add_merge_confirmation(&pool, 1, 5, "abc", None, "bob").unwrap();
        assert_eq!(merge_confirmations(&pool, 1, 5).unwrap().len(), 1);
        add_event(&pool, 1, 5, "approved", Some(Gate::G1), None, Some("x")).unwrap();
        assert_eq!(events(&pool, 1, 5).unwrap()[0].gate.as_deref(), Some("G1"));
    }
}

//! Harness run records (design §5.8): pulled from rust-platform when a run
//! ends and when someone opens the requirement, kept in `run_records`.

use rusqlite::params;
use serde_json::Value;

use crate::db::DbPool;
use crate::error::WebPlatformError;
use crate::services::runtime_state::RuntimeStateCache;

/// Store records (newest first or any order); existing run ids are updated.
pub fn upsert(
    pool: &DbPool,
    project_id: i64,
    records: &[Value],
) -> Result<usize, WebPlatformError> {
    let c = pool.get()?;
    let mut n = 0;
    for r in records {
        let Some(run_id) = r["run_id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(iid) = r["issue_id"]
            .as_str()
            .map(|s| s.trim_start_matches('#'))
            .and_then(|s| s.parse::<i64>().ok())
        else {
            continue;
        };
        n += c.execute(
            "INSERT INTO run_records (project_id, issue_iid, run_id, stage, outcome, reason, credit_used, started_at, ended_at, record)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT (project_id, run_id) DO UPDATE SET
               stage = excluded.stage, outcome = excluded.outcome, reason = excluded.reason,
               credit_used = excluded.credit_used, started_at = excluded.started_at,
               ended_at = excluded.ended_at, record = excluded.record,
               fetched_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
            params![
                project_id,
                iid,
                run_id,
                r["stage"].as_str(),
                r["outcome"].as_str().unwrap_or("unknown"),
                r["reason"].as_str(),
                r["credit_used"].as_f64().unwrap_or(0.0),
                r["started_at"].as_str(),
                r["ended_at"].as_str(),
                r.to_string(),
            ],
        )?;
    }
    Ok(n)
}

/// Run records of an issue, newest first.
pub fn list(
    pool: &DbPool,
    project_id: i64,
    iid: u64,
    limit: usize,
) -> Result<Vec<Value>, WebPlatformError> {
    let c = pool.get()?;
    let mut stmt = c.prepare(
        "SELECT record FROM run_records WHERE project_id = ?1 AND issue_iid = ?2
         ORDER BY COALESCE(started_at, fetched_at) DESC, id DESC LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![project_id, iid as i64, limit as i64], |r| {
        r.get::<_, String>(0)
    })?;
    let mut out = Vec::new();
    for row in rows {
        if let Ok(v) = serde_json::from_str(&row?) {
            out.push(v);
        }
    }
    Ok(out)
}

/// Total credits of an issue's recorded runs.
pub fn credit_total(pool: &DbPool, project_id: i64, iid: u64) -> Result<f64, WebPlatformError> {
    let c = pool.get()?;
    Ok(c.query_row(
        "SELECT COALESCE(SUM(credit_used), 0) FROM run_records WHERE project_id = ?1 AND issue_iid = ?2",
        params![project_id, iid as i64],
        |r| r.get(0),
    )?)
}

/// Pull an issue's records from a running instance into the database.
/// Failures are logged; the stored records stay as they are.
pub async fn pull(
    cache: &RuntimeStateCache,
    pool: &DbPool,
    project_id: i64,
    port: u16,
    issue_id: &str,
) {
    match cache.fetch_runs(port, issue_id, 50).await {
        Ok(records) => {
            if let Err(e) = upsert(pool, project_id, &records) {
                tracing::warn!(project_id, issue_id, error = %e, "failed to store run records");
            }
        }
        Err(e) => tracing::debug!(project_id, issue_id, error = %e, "run records unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn records_are_upserted_by_run_id_and_listed_newest_first() {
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
        let r1 = json!({"run_id": "r1", "issue_id": "5", "outcome": "failed", "credit_used": 0.5,
                        "started_at": "2026-11-13T07:00:00Z"});
        let r2 = json!({"run_id": "r2", "issue_id": "#5", "outcome": "finished", "credit_used": 2.0,
                        "started_at": "2026-11-13T08:00:00Z"});
        assert_eq!(
            upsert(&pool, 1, &[r1.clone(), r2, json!({"run_id": ""})]).unwrap(),
            2
        );
        let mut r1b = r1;
        r1b["reason"] = json!("boom");
        upsert(&pool, 1, &[r1b]).unwrap();
        let list = list(&pool, 1, 5, 10).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["run_id"], "r2");
        assert_eq!(list[1]["reason"], "boom");
        assert_eq!(credit_total(&pool, 1, 5).unwrap(), 2.5);
    }
}

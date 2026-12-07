-- Harness run records pulled from rust-platform `GET /api/v1/runs`
-- (docs/方案/harness-runner-refactor-design.md §5.8, §9.2, §9.5).
-- `record` is the redacted run record as rust-platform returned it.
CREATE TABLE IF NOT EXISTS run_records (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    issue_iid INTEGER NOT NULL,
    run_id TEXT NOT NULL,
    stage TEXT,
    outcome TEXT NOT NULL,
    reason TEXT,
    credit_used REAL NOT NULL DEFAULT 0,
    started_at TEXT,
    ended_at TEXT,
    record TEXT NOT NULL,
    fetched_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    UNIQUE (project_id, run_id)
);
CREATE INDEX IF NOT EXISTS idx_run_records_issue
    ON run_records (project_id, issue_iid, started_at);

-- Reminders sent for requirements waiting on people (design §3.6): one per
-- (issue, what it waits for, since when).
CREATE TABLE IF NOT EXISTS requirement_reminders (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    issue_iid INTEGER NOT NULL,
    kind TEXT NOT NULL,
    since TEXT NOT NULL,
    reminded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    UNIQUE (project_id, issue_iid, kind, since)
);
INSERT OR IGNORE INTO system_configs (key, value, description) VALUES
  ('gate.reminder_days', '2', '需求在人工状态（各 Review、Merge Review）或 symphony/blocked 停留超过这么多天后，在收件箱置顶并提醒审批人或负责人');

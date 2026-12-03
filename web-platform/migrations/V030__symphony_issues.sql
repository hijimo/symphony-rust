-- Issues Symphony opens itself (docs/方案/harness-runner-refactor-design.md §8.3):
-- project onboarding and the monthly architecture audit. They start at
-- track:fast; this record, not the label, waives G1–G3 (appendix D.2).
-- `period` is `initial` for onboarding and `YYYY-MM` for the audit.
CREATE TABLE IF NOT EXISTS symphony_issues (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('onboarding', 'arch_audit')),
    period TEXT NOT NULL,
    issue_iid INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (project_id, kind, period)
);
INSERT OR IGNORE INTO system_configs (key, value, description) VALUES
  ('symphony_issues.enabled', 'true', '创建 GitLab 项目时自动建项目接入 issue，并为运行中的项目每月建架构巡检 issue（true / false）');

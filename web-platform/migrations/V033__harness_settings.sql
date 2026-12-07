-- Project settings of the kiro-cli harness and the merger
-- (docs/方案/harness-runner-refactor-design.md §5.1, §6.1, §6.2, §9.2).
-- Rendered into the generated GitLab WORKFLOW (agent.mcp_servers,
-- agent.max_tool_runtime_ms, verify.command, gate.protected_paths).
-- `harness_token` is encrypted with the encryption key; `harness_user` is
-- its GitLab account, checked to be a Developer when the token is saved.
CREATE TABLE IF NOT EXISTS project_harness_settings (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    mcp_servers TEXT NOT NULL DEFAULT '[]',
    verify_command TEXT,
    protected_paths TEXT NOT NULL DEFAULT '[]',
    max_tool_runtime_ms INTEGER,
    harness_token TEXT,
    harness_user TEXT,
    harness_checked_at TEXT,
    updated_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

-- Requirement flow carried by GitLab issues
-- (docs/方案/harness-runner-refactor-design.md §3.4, §3.5, §9.5).
-- The issue description, the `symphony:spec` note and the `symphony:tasks`
-- note on GitLab hold the content; these tables hold who approved which
-- content. GitLab labels and snapshot notes never authorize anything.

-- One row per parent issue Symphony knows about. Issues created in GitLab
-- directly get a row when someone first acts on them in Symphony.
CREATE TABLE IF NOT EXISTS requirements (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    issue_iid INTEGER NOT NULL,
    -- full: starts at Intent; plan: G1 and G2 waived; fast: G1 to G3 waived.
    track TEXT NOT NULL DEFAULT 'full' CHECK (track IN ('full', 'plan', 'fast')),
    kind TEXT NOT NULL DEFAULT 'feature' CHECK (kind IN ('feature', 'bug')),
    created_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    -- Alert signal the requirement was generated from (design §4.1).
    signal_id INTEGER,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (project_id, issue_iid)
);

-- Gate approvals. An approval is valid while `invalidated_at` is NULL;
-- approving a gate again invalidates the previous row of that gate.
CREATE TABLE IF NOT EXISTS gate_approvals (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    issue_iid INTEGER NOT NULL,
    gate TEXT NOT NULL CHECK (gate IN ('G1', 'G2', 'G3')),
    -- sha256:<hex> of the normalized anchor (design §3.4, appendix D.2).
    content_hash TEXT NOT NULL,
    -- GitLab note id of the snapshot comment.
    snapshot_note_id INTEGER,
    approved_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    approver_name TEXT NOT NULL,
    approved_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    invalidated_at TEXT,
    invalidated_reason TEXT
);
CREATE INDEX IF NOT EXISTS idx_gate_approvals_issue
    ON gate_approvals (project_id, issue_iid, gate);

-- Merge Review confirmations by MR head sha (design §6.2 item 9).
CREATE TABLE IF NOT EXISTS merge_confirmations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    issue_iid INTEGER NOT NULL,
    head_sha TEXT NOT NULL,
    confirmed_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    confirmer_name TEXT NOT NULL,
    confirmed_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    UNIQUE (project_id, issue_iid, head_sha)
);

-- What people (and the internal API) did to a requirement: approvals,
-- change requests, send-backs, cancellations, answers, retries.
CREATE TABLE IF NOT EXISTS requirement_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    issue_iid INTEGER NOT NULL,
    kind TEXT NOT NULL,
    gate TEXT,
    actor INTEGER REFERENCES users(id) ON DELETE SET NULL,
    detail TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);
CREATE INDEX IF NOT EXISTS idx_requirement_events_issue
    ON requirement_events (project_id, issue_iid, created_at);

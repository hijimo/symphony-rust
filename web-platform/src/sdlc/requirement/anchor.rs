//! Approval anchors (design §3.4, appendix D.2). rust-platform computes the
//! same hashes before every dispatch (`rust-platform/src/flow/approvals.rs`);
//! both sides must follow the same rules:
//!
//! - G1: the issue description;
//! - G2: the body of the earliest user note containing [`SPEC_MARKER`];
//! - G3: the body of the earliest user note containing [`TASKS_MARKER`],
//!   normalized, then a line `---`, then one line `#<iid> <title>` per child
//!   Task by iid.
//!
//! Normalization before hashing: CRLF/CR to LF, trailing whitespace removed
//! per line, `[x]`/`[X]` to `[ ]`, leading and trailing blank lines removed.
//! The hash is written `sha256:<hex>`.

use sha2::{Digest, Sha256};

use super::gitlab::{ChildTask, Note};

pub const SPEC_MARKER: &str = "<!-- symphony:spec -->";
pub const TASKS_MARKER: &str = "<!-- symphony:tasks -->";
pub const ADMISSION_MARKER: &str = "<!-- symphony:admission -->";
pub const WORKPAD_MARKER: &str = "<!-- symphony:workpad -->";
/// Prefix of the comment rust-platform posts when approved content changed
/// during development (`<!-- symphony:approval-blocked gates=G1,G3 -->`).
pub const APPROVAL_BLOCKED_MARKER: &str = "<!-- symphony:approval-blocked";
/// Prefix of the integration branch registration in the workpad.
pub const INTEGRATION_MARKER: &str = "<!-- symphony:integration branch=";
/// Prefix of the comment rust-platform posts when it adds `symphony/failed`.
pub const FAILED_MARKER: &str = "<!-- symphony:failed";
pub const MERGE_CHECK_MARKER: &str = "<!-- symphony:merge-check";
pub const MERGED_MARKER: &str = "<!-- symphony:merged -->";
/// Snapshot comments Symphony posts when a gate is approved.
pub const SNAPSHOT_MARKER: &str = "<!-- symphony:approved";

/// Normalize approved content before hashing.
pub fn normalize(text: &str) -> String {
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
pub fn hash(text: &str) -> String {
    let digest = Sha256::digest(normalize(text).as_bytes());
    format!("sha256:{}", hex::encode(digest))
}

/// G3 anchor text: the Task list comment plus the child Tasks.
pub fn g3_text(tasks_body: &str, children: &[ChildTask]) -> String {
    let mut sorted: Vec<&ChildTask> = children.iter().collect();
    sorted.sort_by_key(|t| t.iid);
    let lines: Vec<String> = sorted
        .iter()
        .map(|t| format!("#{} {}", t.iid, t.title.trim()))
        .collect();
    format!("{}\n---\n{}", normalize(tasks_body), lines.join("\n"))
}

/// Earliest user (non-system) note carrying `marker`.
pub fn marked_note<'a>(notes: &'a [Note], marker: &str) -> Option<&'a Note> {
    notes
        .iter()
        .filter(|n| !n.system && n.body.contains(marker))
        .min_by_key(|n| (n.created_at, n.id))
}

/// Latest user note carrying `marker` (admission check, workpad).
pub fn latest_note<'a>(notes: &'a [Note], marker: &str) -> Option<&'a Note> {
    notes
        .iter()
        .filter(|n| !n.system && n.body.contains(marker))
        .max_by_key(|n| (n.created_at, n.id))
}

/// Last integration branch registered in any note (appendix D.1).
pub fn integration_branch(notes: &[Note]) -> Option<String> {
    let mut ordered: Vec<&Note> = notes.iter().filter(|n| !n.system).collect();
    ordered.sort_by_key(|n| (n.created_at, n.id));
    ordered.iter().rev().find_map(|n| {
        let start = n.body.rfind(INTEGRATION_MARKER)? + INTEGRATION_MARKER.len();
        let rest = &n.body[start..];
        let end = rest.find("-->")?;
        let branch = rest[..end].trim();
        (!branch.is_empty()).then(|| branch.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn note(id: u64, minute: u32, body: &str) -> Note {
        Note {
            id,
            body: body.into(),
            author: "alice".into(),
            system: false,
            created_at: Utc.with_ymd_and_hms(2026, 11, 1, 0, minute, 0).unwrap(),
        }
    }

    #[test]
    fn normalization_ignores_line_endings_trailing_space_and_ticks() {
        let a = "## 验收标准\r\n- [x] one  \r\n- [ ] two\r\n\r\n";
        let b = "\n## 验收标准\n- [ ] one\n- [X] two";
        assert_eq!(hash(a), hash(b));
        assert_ne!(hash(a), hash("## 验收标准\n- [ ] one\n- [ ] three"));
    }

    /// Same vectors as rust-platform `flow::approvals` tests: the two sides
    /// must produce identical hashes.
    #[test]
    fn hashes_match_rust_platform_vectors() {
        assert_eq!(
            hash("## 验收标准\r\n- [x] one  \r\n- [ ] two\r\n\r\n"),
            "sha256:6440d5938a5ce35427fe445538bbd66a5c4403e069c5cd57ca8531bf24583abc"
        );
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
        let text = g3_text("<!-- symphony:tasks -->\nplan  \n", &tasks);
        assert_eq!(text, "<!-- symphony:tasks -->\nplan\n---\n#7 A\n#9 B");
        assert_eq!(
            hash(&text),
            "sha256:3a2c48d47787790aa1f8c6c69bf288549bf0364dda36338c48ff7f8ba5e7ba46"
        );
    }

    #[test]
    fn earliest_marked_user_note_is_the_anchor() {
        let mut system = note(1, 0, "added <!-- symphony:spec --> label");
        system.system = true;
        let notes = vec![
            note(4, 3, "<!-- symphony:spec -->\nlater copy"),
            system,
            note(3, 2, "<!-- symphony:spec -->\nfirst"),
        ];
        assert_eq!(marked_note(&notes, SPEC_MARKER).unwrap().id, 3);
        assert_eq!(latest_note(&notes, SPEC_MARKER).unwrap().id, 4);
        assert!(marked_note(&notes, TASKS_MARKER).is_none());
    }

    #[test]
    fn last_registered_integration_branch_wins() {
        let notes = vec![
            note(
                1,
                0,
                "<!-- symphony:workpad -->\n<!-- symphony:integration branch=integration/5-a -->",
            ),
            note(
                2,
                1,
                "<!-- symphony:workpad -->\n<!-- symphony:integration branch=integration/5-b -->",
            ),
            note(3, 2, "unrelated"),
        ];
        assert_eq!(
            integration_branch(&notes).as_deref(),
            Some("integration/5-b")
        );
        assert_eq!(integration_branch(&notes[2..]), None);
    }
}

//! Progress fingerprint of a requirement (design §5.6).
//!
//! Taken before and after every run. Equal fingerprints mean the run
//! changed nothing that matters: labels, comments, child Task states, the
//! integration branch and the Task branches.

use sha2::{Digest, Sha256};

use super::{FlowApi, FlowError};

/// Workpad marker that registers the integration branch (design §7.3).
pub const INTEGRATION_MARKER: &str = "<!-- symphony:integration branch=";

/// Symphony's own notices; they are not progress of the agent. The last
/// group is written by web-platform for people's actions (design §3.4,
/// §3.5) and the inbox answers (§3.1).
const SYMPHONY_NOTICES: [&str; 17] = [
    "<!-- symphony:failed",
    "<!-- symphony:illegal-transition",
    "<!-- symphony:discarded",
    "<!-- symphony:merge-check",
    super::approvals::APPROVAL_BLOCKED_MARKER,
    super::approvals::GATE_REVERTED_MARKER,
    "<!-- symphony:approved",
    "<!-- symphony:changes-requested",
    "<!-- symphony:rejected",
    "<!-- symphony:sent-back",
    "<!-- symphony:cancelled",
    "<!-- symphony:merge-confirmed",
    "<!-- symphony:merge-sent-back",
    "<!-- symphony:retry",
    "<!-- symphony:answer",
    "<!-- symphony:admission",
    "<!-- symphony:branch-deleted",
];

pub fn is_symphony_notice(body: &str) -> bool {
    SYMPHONY_NOTICES.iter().any(|m| body.contains(m))
}

/// Branch registered by the latest integration marker.
pub fn integration_branch<'a, I: IntoIterator<Item = &'a str>>(bodies: I) -> Option<String> {
    let mut found = None;
    for body in bodies {
        for (i, _) in body.match_indices(INTEGRATION_MARKER) {
            let rest = &body[i + INTEGRATION_MARKER.len()..];
            if let Some(end) = rest.find("-->") {
                let name = rest[..end].trim();
                if !name.is_empty() {
                    found = Some(name.to_string());
                }
            }
        }
    }
    found
}

/// `<type>/<task-iid>-<description>` (design §7.3).
fn is_task_branch(name: &str, iid: u64) -> bool {
    name.split_once('/')
        .is_some_and(|(_, rest)| rest.starts_with(&format!("{iid}-")))
}

/// Fingerprint of issue `iid` over the writable repositories `repos`.
pub async fn compute(api: &dyn FlowApi, iid: u64, repos: &[String]) -> Result<String, FlowError> {
    let issue = api.issue(iid).await?;
    let notes = api.notes(iid).await?;
    let children = api.child_tasks(iid).await?;

    let mut parts: Vec<String> = Vec::new();
    let mut labels: Vec<String> = issue.labels.iter().map(|l| l.to_lowercase()).collect();
    labels.sort();
    parts.push(format!("labels={}", labels.join(",")));
    parts.push(format!("closed={}", issue.closed));
    let agent_notes: Vec<_> = notes
        .iter()
        .filter(|n| !n.system && !is_symphony_notice(&n.body))
        .collect();
    parts.push(format!(
        "notes={} last={}",
        agent_notes.len(),
        agent_notes
            .iter()
            .map(|n| n.created_at)
            .max()
            .map(|t| t.to_rfc3339())
            .unwrap_or_default()
    ));
    // Edited workpads count too.
    let bodies = Sha256::digest(
        agent_notes
            .iter()
            .map(|n| n.body.as_str())
            .collect::<Vec<_>>()
            .join("\u{0}")
            .as_bytes(),
    );
    parts.push(format!("bodies={}", hex::encode(bodies)));
    for t in &children {
        parts.push(format!("task #{} closed={}", t.iid, t.closed));
    }
    let integration = integration_branch(notes.iter().map(|n| n.body.as_str()));
    for repo in repos {
        if let Some(branch) = &integration {
            let sha = api.branch_sha(repo, branch).await?.unwrap_or_default();
            parts.push(format!("{repo} {branch}={sha}"));
        }
        for t in &children {
            let mut found: Vec<(String, String)> = api
                .branches(repo, &format!("/{}-", t.iid))
                .await?
                .into_iter()
                .filter(|(name, _)| is_task_branch(name, t.iid))
                .collect();
            found.sort();
            for (name, sha) in found {
                parts.push(format!("{repo} {name}={sha}"));
            }
        }
    }
    Ok(hex::encode(Sha256::digest(parts.join("\n").as_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integration_marker_takes_the_latest_registration() {
        let notes = [
            "## Codex Workpad\n<!-- symphony:integration branch=integration/9-a -->",
            "moved: <!-- symphony:integration branch= integration/9-b -->",
        ];
        assert_eq!(
            integration_branch(notes.iter().copied()).as_deref(),
            Some("integration/9-b")
        );
        assert_eq!(integration_branch(["nothing"].iter().copied()), None);
    }

    #[test]
    fn task_branches_follow_the_naming_rule() {
        assert!(is_task_branch("feat/115-registry", 115));
        assert!(!is_task_branch("feat/1150-x", 115));
        assert!(!is_task_branch("115-x", 115));
    }
}

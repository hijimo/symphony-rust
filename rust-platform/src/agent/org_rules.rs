//! Organization rules handed to the harness (design §5.1, §7.1).
//!
//! kiro-cli loads `<cwd>/.kiro/steering/*.md` as always-included steering.
//! Symphony writes its rules there before every run instead of touching the
//! account's `~/.kiro/steering`. In `single_root` the file is listed in
//! `.git/info/exclude`, so it is never committed.

use std::path::Path;

use super::post_run::SAFETY_RULES;

/// Location of the rules file inside a workspace.
pub const ORG_RULES_PATH: &str = ".kiro/steering/symphony-org.md";

/// Content of the rules file.
pub fn org_rules_text() -> String {
    format!("# Symphony organization rules\n\n{SAFETY_RULES}\n")
}

/// Write the rules file into `workspace`, replacing an older version.
pub async fn write_org_rules(workspace: &Path) -> std::io::Result<()> {
    let path = workspace.join(ORG_RULES_PATH);
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    tokio::fs::write(&path, org_rules_text()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn writes_safety_rules_as_workspace_steering() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".kiro/steering")).unwrap();
        std::fs::write(dir.path().join(ORG_RULES_PATH), "old").unwrap();
        write_org_rules(dir.path()).await.unwrap();
        let text = std::fs::read_to_string(dir.path().join(ORG_RULES_PATH)).unwrap();
        assert!(text.contains(SAFETY_RULES));
        assert!(!text.contains("old"));
    }
}

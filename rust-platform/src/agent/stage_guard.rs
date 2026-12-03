//! Repository guards per stage (design §5.5, §6.3).
//!
//! - Development: the pre-push hook refuses pushes to the default branch.
//! - Spec and Plan (read-only): it refuses every push, and local changes
//!   are discarded after the run.
//!
//! The hook is only an early stop; default-branch protection is the real
//! constraint.

use std::path::Path;

use super::post_run::{git_out, CheckedRepo};

/// pre-push hook for one repository.
pub fn pre_push_script(read_only: bool, default_branch: &str) -> String {
    if read_only {
        return "#!/bin/sh\n# Installed by Symphony for a read-only stage (spec/plan).\n\
                echo 'symphony: this stage is read-only; push refused.' >&2\nexit 1\n"
            .to_string();
    }
    format!(
        "#!/bin/sh\n# Installed by Symphony: the default branch only changes through the merger.\n\
         while read local_ref local_sha remote_ref remote_sha; do\n\
         \x20 if [ \"$remote_ref\" = 'refs/heads/{default_branch}' ]; then\n\
         \x20   echo 'symphony: refusing to push {default_branch}; open a merge request instead' >&2\n\
         \x20   exit 1\n\
         \x20 fi\n\
         done\n\
         exit 0\n"
    )
}

async fn write_hook(dir: &Path, script: &str) -> std::io::Result<()> {
    let hooks = dir.join(".git").join("hooks");
    tokio::fs::create_dir_all(&hooks).await?;
    let path = hooks.join("pre-push");
    tokio::fs::write(&path, script).await?;
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).await
}

/// Install the stage's pre-push hook in every writable repository.
pub async fn install_hooks(repos: &[CheckedRepo], read_only: bool) {
    for r in repos {
        if let Err(e) = write_hook(&r.dir, &pre_push_script(read_only, &r.default_branch)).await {
            tracing::warn!(repo = %r.alias, error = %e, "failed to install the pre-push hook");
        }
    }
}

/// HEAD of each repository (`None` when unreadable).
pub async fn heads(repos: &[CheckedRepo]) -> Vec<Option<String>> {
    let mut v = Vec::new();
    for r in repos {
        v.push(git_out(&r.dir, &["rev-parse", "HEAD"]).await);
    }
    v
}

/// After a read-only run: reset every repository to its HEAD at run start
/// and remove untracked files (ignored files, such as Symphony's own,
/// stay). Returns what was discarded, as `alias: path` lines.
pub async fn discard_changes(repos: &[CheckedRepo], start_heads: &[Option<String>]) -> Vec<String> {
    let mut discarded = Vec::new();
    for (r, start) in repos.iter().zip(start_heads) {
        let Some(start) = start else { continue };
        let now = git_out(&r.dir, &["rev-parse", "HEAD"]).await;
        let status = git_out(&r.dir, &["status", "--porcelain", "--untracked-files=all"])
            .await
            .unwrap_or_default();
        let moved = now.as_deref() != Some(start.as_str());
        if !moved && status.trim().is_empty() {
            continue;
        }
        if moved {
            discarded.push(format!(
                "{}: commits after {}",
                r.alias,
                &start[..start.len().min(12)]
            ));
        }
        for line in status.lines() {
            let path = line.get(3..).unwrap_or(line).trim();
            if !path.is_empty() {
                discarded.push(format!("{}: {path}", r.alias));
            }
        }
        let reset = git_out(&r.dir, &["reset", "--hard", "-q", start]).await;
        let clean = git_out(&r.dir, &["clean", "-fdq"]).await;
        if reset.is_none() || clean.is_none() {
            tracing::warn!(repo = %r.alias, "discarding local changes failed");
        }
    }
    discarded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let mut cmd = crate::proxy::proxy_command("git");
        let out = cmd
            .as_std_mut()
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@e")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@e")
            .output()
            .unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    fn repo_pair() -> (tempfile::TempDir, CheckedRepo) {
        let tmp = tempfile::tempdir().unwrap();
        let bare = tmp.path().join("remote.git");
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        git(
            tmp.path(),
            &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
        );
        git(&work, &["init", "-q", "-b", "main"]);
        std::fs::write(work.join("a.txt"), "a").unwrap();
        std::fs::write(work.join(".git/info/exclude"), "/.symphony/\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-qm", "init"]);
        git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        git(&work, &["push", "-q", "origin", "main"]);
        let repo = CheckedRepo {
            alias: "primary".into(),
            dir: work,
            default_branch: "main".into(),
        };
        (tmp, repo)
    }

    #[tokio::test]
    async fn development_hook_refuses_only_the_default_branch() {
        let (_tmp, repo) = repo_pair();
        install_hooks(std::slice::from_ref(&repo), false).await;
        git(&repo.dir, &["checkout", "-q", "-b", "integration/5-x"]);
        std::fs::write(repo.dir.join("b.txt"), "b").unwrap();
        git(&repo.dir, &["add", "."]);
        git(&repo.dir, &["commit", "-qm", "b"]);
        let ok = git(&repo.dir, &["push", "origin", "integration/5-x"]);
        assert!(!ok.contains("refusing"), "{ok}");
        let refused = git(&repo.dir, &["push", "origin", "integration/5-x:main"]);
        assert!(refused.contains("refusing to push main"), "{refused}");
    }

    #[tokio::test]
    async fn read_only_hook_refuses_everything_and_changes_are_discarded() {
        let (_tmp, repo) = repo_pair();
        let repos = vec![repo.clone()];
        install_hooks(&repos, true).await;
        let start = heads(&repos).await;
        git(&repo.dir, &["checkout", "-q", "-b", "spec-scratch"]);
        std::fs::write(repo.dir.join("a.txt"), "changed").unwrap();
        git(&repo.dir, &["commit", "-qam", "edit"]);
        let refused = git(&repo.dir, &["push", "origin", "spec-scratch"]);
        assert!(refused.contains("read-only"), "{refused}");
        std::fs::write(repo.dir.join("new.txt"), "x").unwrap();
        std::fs::create_dir_all(repo.dir.join(".symphony")).unwrap();
        std::fs::write(repo.dir.join(".symphony/run.json"), "{}").unwrap();

        let discarded = discard_changes(&repos, &start).await;
        assert!(
            discarded
                .iter()
                .any(|d| d.starts_with("primary: commits after")),
            "{discarded:?}"
        );
        assert!(
            discarded.contains(&"primary: new.txt".to_string()),
            "{discarded:?}"
        );
        assert_eq!(
            std::fs::read_to_string(repo.dir.join("a.txt")).unwrap(),
            "a"
        );
        assert!(!repo.dir.join("new.txt").exists());
        assert!(
            repo.dir.join(".symphony/run.json").exists(),
            "ignored files stay"
        );
        assert!(discard_changes(&repos, &start).await.is_empty());
    }
}

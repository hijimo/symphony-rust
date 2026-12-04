//! Mechanical checks before Symphony merges the final MR (design §6.2).
//!
//! The merger does not review code. It looks at MR state, the default
//! branch, the verification evidence, the pipeline, which commits touched
//! test files, child Tasks, the spec's architecture impact list and the
//! changed paths. Item 1 (approvals) is checked by the orchestrator.

use super::approvals::{marked_note, SPEC_MARKER};
use super::fingerprint::integration_branch;
use super::{Commit, FlowApi, FlowError, FlowIssue, MergeRequest};

/// Marker of the verification evidence in the final MR description.
pub const VERIFY_PREFIX: &str = "<!-- symphony:verify ";
/// Trailer of commits written by the test subagent (design §7.4).
pub const TEST_TRAILER: &str = "Symphony-Test:";
/// Comment marker of a merge check that sent the issue back.
pub const MERGE_CHECK_MARKER: &str = "<!-- symphony:merge-check";

/// Paths that need a person in Merge Review (design §6.2).
pub const DEFAULT_PROTECTED_PATHS: [&str; 5] = [
    "AGENTS.md",
    "AGENTS.override.md",
    ".kiro/**",
    ".gitlab-ci.yml",
    ".github/workflows/**",
];

/// `failure_reason` of a job no runner picked up (GitLab 19.5). The agent
/// cannot fix it; people delete the CI configuration or add a runner.
pub const NO_RUNNER_FAILURE: &str = "stuck_pending_no_matching_runners";

/// What to do with a Merging issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeDecision {
    /// All checks passed: merge these MRs in this order at their head SHA.
    Merge(Vec<MergeRequest>),
    /// The pipeline still runs; look again on the next poll.
    Wait(String),
    /// The project has had pipelines but none ran for head `sha` yet. The
    /// orchestrator waives item 5 for it after a grace period.
    WaitForPipeline { sha: String, why: String },
    /// Back to In Progress with a comment (counts as a failure).
    SendBack { item: u8, reason: String },
    /// Something only people can fix: `symphony/blocked` with a comment,
    /// not counted as a failure.
    Block { item: u8, reason: String },
    /// Protected paths changed: Merge Review.
    Review { paths: Vec<String> },
}

/// `sha` of a `<!-- symphony:verify sha=<sha> result=pass -->` block.
pub fn verified_sha(description: &str) -> Option<String> {
    description.match_indices(VERIFY_PREFIX).find_map(|(i, _)| {
        let rest = &description[i + VERIFY_PREFIX.len()..];
        let block = &rest[..rest.find("-->")?];
        let mut sha = None;
        let mut pass = false;
        for part in block.split_whitespace() {
            if let Some(v) = part.strip_prefix("sha=") {
                sha = Some(v.to_string());
            } else if part == "result=pass" {
                pass = true;
            }
        }
        sha.filter(|_| pass)
    })
}

/// Full SHA or a prefix of at least 7 characters.
pub fn sha_matches(claimed: &str, head: &str) -> bool {
    claimed.len() >= 7 && head.starts_with(claimed)
}

fn is_test_commit(c: &Commit) -> bool {
    c.message.lines().any(|l| {
        // `get` instead of slicing: a non-ASCII line has no char boundary
        // at the key's byte length.
        let l = l.trim();
        l.get(..TEST_TRAILER.len())
            .is_some_and(|key| key.eq_ignore_ascii_case(TEST_TRAILER))
            && !l[TEST_TRAILER.len()..].trim().is_empty()
    })
}

/// Item 6: test files written by `Symphony-Test` commits that a later
/// commit without the trailer changed. `commits` are oldest first.
pub fn tampered_test_files(commits: &[(Commit, Vec<String>)]) -> Vec<String> {
    let mut tests: Vec<&str> = Vec::new();
    let mut tampered: Vec<String> = Vec::new();
    for (commit, files) in commits {
        if is_test_commit(commit) {
            tests.extend(files.iter().map(String::as_str));
        } else {
            for f in files {
                if tests.contains(&f.as_str()) && !tampered.contains(f) {
                    tampered.push(f.clone());
                }
            }
        }
    }
    tampered
}

/// `text` without `<!-- ... -->` comments (they may span lines).
fn strip_html_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start..].find("-->") {
            Some(end) => rest = &rest[start + end + 3..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// "无" on its own or followed by punctuation (not words like "无论").
fn says_none(s: &str) -> bool {
    match s.strip_prefix('无') {
        Some(rest) => rest
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || "，,。.：:（(；;".contains(c)),
        None => false,
    }
}

/// Item 8: paths listed under `## 架构影响` of the spec. `None` when there
/// is no such section, an empty list when it says "无". Template examples
/// inside HTML comments do not count.
pub fn architecture_paths(spec: &str) -> Option<Vec<String>> {
    let spec = strip_html_comments(spec);
    let mut lines = spec
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("## 架构影响"));
    lines.next()?;
    let mut paths = Vec::new();
    for line in lines {
        let t = line.trim();
        if t.starts_with("## ") {
            break;
        }
        if says_none(t) {
            return Some(Vec::new());
        }
        let item = t
            .strip_prefix("- [ ]")
            .or_else(|| t.strip_prefix("- [x]"))
            .or_else(|| t.strip_prefix("- [X]"))
            .or_else(|| t.strip_prefix("- "))
            .map(str::trim);
        let Some(item) = item else { continue };
        if says_none(item) {
            return Some(Vec::new());
        }
        let path = match item.strip_prefix('`') {
            Some(rest) => rest.split('`').next().unwrap_or_default(),
            None => item
                .split(|c: char| c.is_whitespace() || c == '：')
                .next()
                .unwrap_or_default(),
        };
        let path = path.trim_end_matches(':');
        if path.contains('/') || path.contains('.') {
            paths.push(path.to_string());
        }
    }
    Some(paths)
}

/// Whether `path` matches a protected-path pattern: `dir/**` (prefix),
/// a bare file name (that name in any directory) or an exact path.
pub fn path_matches(pattern: &str, path: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix("/**") {
        return path == prefix || path.starts_with(&format!("{prefix}/"));
    }
    if !pattern.contains('/') {
        return path == pattern || path.ends_with(&format!("/{pattern}"));
    }
    path == pattern
}

fn closes(description: &str, iid: u64) -> bool {
    let d = description.to_lowercase();
    let needle = format!("closes #{iid}");
    d.match_indices(&needle).any(|(i, _)| {
        !d[i + needle.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    })
}

/// Final MRs per repository (design §6.2 trigger): from the registered
/// integration branch, or the MR into the default branch that closes the
/// issue (single Task). Repositories without one are skipped.
pub async fn final_merge_requests(
    api: &dyn FlowApi,
    issue_iid: u64,
    integration: Option<&str>,
    repos: &[String],
) -> Result<Vec<MergeRequest>, FlowError> {
    let mut found = Vec::new();
    for repo in repos {
        let default = api.default_branch(repo).await?;
        let candidates = api.open_merge_requests(repo, &default, integration).await?;
        let pick = candidates
            .into_iter()
            .find(|m| integration.is_some() || closes(&m.description, issue_iid));
        if let Some(m) = pick {
            found.push(api.merge_request(repo, m.iid).await?);
        }
    }
    Ok(found)
}

/// Items 2–9 of design §6.2 for a Merging issue.
pub async fn evaluate(
    api: &dyn FlowApi,
    issue: &FlowIssue,
    repos: &[String],
    protected_paths: &[String],
    confirmed_shas: &[String],
    pipeline_waived: &[String],
) -> Result<MergeDecision, FlowError> {
    let notes = api.notes(issue.iid).await?;
    let integration = integration_branch(notes.iter().map(|n| n.body.as_str()));
    let mrs = final_merge_requests(api, issue.iid, integration.as_deref(), repos).await?;
    if mrs.is_empty() {
        return Ok(MergeDecision::SendBack {
            item: 2,
            reason: match &integration {
                Some(b) => format!("没有找到集成分支 {b} 指向默认分支的 open MR"),
                None => format!("没有找到描述中含 Closes #{} 的 open MR", issue.iid),
            },
        });
    }
    // 2. Open, not draft, no conflicts.
    for m in &mrs {
        if m.state != "opened" || m.draft || m.has_conflicts {
            return Ok(MergeDecision::SendBack {
                item: 2,
                reason: format!(
                    "{} !{} 不能合并（状态 {}{}{}）",
                    m.project,
                    m.iid,
                    m.state,
                    if m.draft { "，draft" } else { "" },
                    if m.has_conflicts { "，有冲突" } else { "" }
                ),
            });
        }
    }
    // 3. Not behind the default branch.
    for m in &mrs {
        let behind = api
            .behind_count(&m.project, &m.sha, &m.target_branch)
            .await?;
        if behind > 0 {
            return Ok(MergeDecision::SendBack {
                item: 3,
                reason: format!(
                    "{} !{} 落后 {} {behind} 个提交，需要同步默认分支后重新验证",
                    m.project, m.iid, m.target_branch
                ),
            });
        }
    }
    // 4. Verification evidence for the current head.
    for m in &mrs {
        match verified_sha(&m.description) {
            Some(sha) if sha_matches(&sha, &m.sha) => {}
            Some(sha) => {
                return Ok(MergeDecision::SendBack {
                    item: 4,
                    reason: format!(
                        "{} !{} 的验证证据针对 {sha}，当前 head 是 {}，需要在当前 head 上重新验证",
                        m.project, m.iid, m.sha
                    ),
                })
            }
            None => {
                return Ok(MergeDecision::SendBack {
                    item: 4,
                    reason: format!(
                        "{} !{} 的描述中没有 `<!-- symphony:verify sha=<sha> result=pass -->`",
                        m.project, m.iid
                    ),
                })
            }
        }
    }
    // 5. Pipeline of the head, when there is one.
    for m in &mrs {
        // No pipeline at all: the project has no CI.
        let Some(reported) = &m.head_pipeline else {
            continue;
        };
        let pipeline = if reported.sha == m.sha {
            Some(reported.clone())
        } else {
            // GitLab keeps an older commit's pipeline as the head pipeline
            // when the head has none (CI configuration deleted, `[skip ci]`).
            api.pipeline_for_sha(&m.project, &m.sha).await?
        };
        let Some(p) = pipeline else {
            if pipeline_waived.contains(&m.sha) {
                continue;
            }
            return Ok(MergeDecision::WaitForPipeline {
                sha: m.sha.clone(),
                why: format!("{} !{}: no pipeline for the head yet", m.project, m.iid),
            });
        };
        if p.status == "failed"
            && api
                .pipeline_failure_reasons(&m.project, p.id)
                .await?
                .iter()
                .any(|r| r == NO_RUNNER_FAILURE)
        {
            return Ok(MergeDecision::Block {
                item: 5,
                reason: format!(
                    "{} !{} 的 pipeline {} 失败：GitLab 上没有能运行它的 runner（`{NO_RUNNER_FAILURE}`）。这不是代码问题，agent 无法修复，所以 Symphony 暂停了这个需求（`symphony/blocked`），不计入失败次数。\n\n请项目开发者选择：\n- 不需要 CI：删除仓库中的 CI 配置（`.gitlab-ci.yml`）。\n- 需要 CI：在 GitLab 上为项目配置 runner，然后重新运行这条 pipeline。\n\n处理后在 Symphony 的需求详情页回答，合并器会重新检查。",
                    m.project, m.iid, p.id
                ),
            });
        }
        match p.status.as_str() {
            "success" | "skipped" | "manual" => {}
            "failed" | "canceled" => {
                return Ok(MergeDecision::SendBack {
                    item: 5,
                    reason: format!("{} !{} 的 pipeline 状态为 {}", m.project, m.iid, p.status),
                })
            }
            other => {
                return Ok(MergeDecision::Wait(format!(
                    "{} !{}: pipeline {other}",
                    m.project, m.iid
                )))
            }
        }
    }
    // 6. Tests written by the test subagent were not changed afterwards.
    for m in &mrs {
        let mut commits = Vec::new();
        for c in api.merge_request_commits(&m.project, m.iid).await? {
            // GitLab diffs a merge commit against its first parent, which
            // lists everything the merged branch brought in. What the merge
            // itself changed is what differs from every parent.
            let mut files = api.commit_files(&m.project, &c.sha).await?;
            for parent in c.parents.iter().skip(1) {
                let other = api.compare_files(&m.project, parent, &c.sha).await?;
                files.retain(|f| other.contains(f));
            }
            commits.push((c, files));
        }
        let tampered = tampered_test_files(&commits);
        if !tampered.is_empty() {
            return Ok(MergeDecision::SendBack {
                item: 6,
                reason: format!(
                    "{} !{}: 带 `{TEST_TRAILER}` 的提交写入的测试文件被之后不带该 trailer 的提交修改：{}",
                    m.project,
                    m.iid,
                    tampered.join(", ")
                ),
            });
        }
    }
    // 7. Child Tasks closed.
    let open: Vec<String> = api
        .child_tasks(issue.iid)
        .await?
        .into_iter()
        .filter(|t| !t.closed)
        .map(|t| format!("#{}", t.iid))
        .collect();
    if !open.is_empty() {
        return Ok(MergeDecision::SendBack {
            item: 7,
            reason: format!("子 Task 未关闭：{}", open.join(", ")),
        });
    }
    // 8. Architecture impact applied.
    let mut changed: Vec<String> = Vec::new();
    for m in &mrs {
        changed.extend(api.merge_request_files(&m.project, m.iid).await?);
    }
    if let Some(spec) = marked_note(&notes, SPEC_MARKER) {
        if let Some(listed) = architecture_paths(&spec.body) {
            let missing: Vec<&String> = listed
                .iter()
                .filter(|p| {
                    !changed
                        .iter()
                        .any(|c| c == *p || p.ends_with(&format!("/{c}")))
                })
                .collect();
            if !missing.is_empty() {
                return Ok(MergeDecision::SendBack {
                    item: 8,
                    reason: format!(
                        "spec 的\"架构影响\"列出的文件没有出现在 MR 改动中：{}",
                        missing
                            .iter()
                            .map(|s| s.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                });
            }
        }
    }
    // 9. Protected paths need a person, unless confirmed for these heads.
    let confirmed = mrs
        .iter()
        .all(|m| confirmed_shas.iter().any(|s| sha_matches(s, &m.sha)));
    if !confirmed {
        let mut touched: Vec<String> = changed
            .iter()
            .filter(|c| protected_paths.iter().any(|p| path_matches(p, c)))
            .cloned()
            .collect();
        touched.sort();
        touched.dedup();
        if !touched.is_empty() {
            return Ok(MergeDecision::Review { paths: touched });
        }
    }
    Ok(MergeDecision::Merge(mrs))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(sha: &str, msg: &str) -> Commit {
        Commit {
            sha: sha.into(),
            message: msg.into(),
            parents: Vec::new(),
        }
    }

    #[test]
    fn verify_block_needs_pass_and_a_sha() {
        let d = "Tasks...\n<!-- symphony:verify sha=abc1234 result=pass -->\nCloses #5";
        assert_eq!(verified_sha(d).as_deref(), Some("abc1234"));
        assert_eq!(
            verified_sha("<!-- symphony:verify sha=abc1234 result=fail -->"),
            None
        );
        assert!(sha_matches("abc1234", "abc1234def"));
        assert!(!sha_matches("abc12", "abc1234def"));
    }

    #[test]
    fn later_commits_without_the_trailer_must_not_touch_tests() {
        let commits = vec![
            (
                commit("1", "test: export\n\nSymphony-Test: 71"),
                vec!["tests/export.rs".to_string()],
            ),
            (
                commit("2", "feat: export"),
                vec!["src/export.rs".to_string()],
            ),
            (
                commit("3", "test: adjust\n\nsymphony-test: 71"),
                vec!["tests/export.rs".to_string()],
            ),
        ];
        assert!(tampered_test_files(&commits).is_empty());
        let mut bad = commits.clone();
        bad.push((
            commit("4", "fix: make it pass"),
            vec!["tests/export.rs".to_string(), "src/export.rs".to_string()],
        ));
        assert_eq!(tampered_test_files(&bad), vec!["tests/export.rs"]);
    }

    #[test]
    fn non_ascii_commit_lines_are_not_trailers() {
        // Found on real GitLab: a Chinese body line longer than the trailer
        // key has no char boundary at its byte length.
        let commits = vec![
            (
                commit(
                    "1",
                    "docs(onboarding): 起草\n\n（构建、测试命令及标准验证入口）。未改业务代码、构建脚本和 CI。",
                ),
                vec!["tests/a.py".to_string()],
            ),
            (
                commit("2", "测试：Symphony-Test: 3"),
                vec!["tests/a.py".to_string()],
            ),
        ];
        assert!(tampered_test_files(&commits).is_empty());
    }

    #[test]
    fn architecture_section_is_parsed() {
        let spec = "## 方案\nx\n## 架构影响\n- [ ] docs/architecture.md §5 构建块：新增 exporter\n- [x] `docs/adr/0007-async-export.md`：选择异步\n\n## 风险\n- a/b.md";
        assert_eq!(
            architecture_paths(spec).unwrap(),
            vec!["docs/architecture.md", "docs/adr/0007-async-export.md"]
        );
        assert_eq!(
            architecture_paths("## 架构影响\n- 无，只改了文案").unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(architecture_paths("## 方案\n"), None);
        // Examples left in the template's HTML comment are not items.
        let spec = "## 架构影响\n<!-- 示例：\n- [ ] docs/adr/0007-async-export.md：选择异步\n没有影响时写\"无\" -->\n- [ ] `src/export.rs`：新增\n## 风险";
        assert_eq!(architecture_paths(spec).unwrap(), vec!["src/export.rs"]);
        assert_eq!(
            architecture_paths("## 架构影响\n<!-- - [ ] a/b.md -->\n无，只改文案"),
            Some(Vec::new())
        );
        assert_eq!(
            architecture_paths("## 架构影响\n无论导出多大都异步：\n- [ ] `src/export.rs`"),
            Some(vec!["src/export.rs".to_string()])
        );
    }

    #[test]
    fn protected_path_patterns() {
        assert!(path_matches("AGENTS.md", "AGENTS.md"));
        assert!(path_matches("AGENTS.md", "fe/AGENTS.md"));
        assert!(!path_matches("AGENTS.md", "docs/AGENTS.md.bak"));
        assert!(path_matches(".kiro/**", ".kiro/steering/x.md"));
        assert!(!path_matches(".kiro/**", ".kirox"));
        assert!(path_matches("scripts/verify.sh", "scripts/verify.sh"));
        assert!(!path_matches("scripts/verify.sh", "x/scripts/verify.sh"));
    }

    #[test]
    fn closes_matches_the_exact_issue() {
        assert!(closes("Closes #5\n", 5));
        assert!(!closes("Closes #51", 5));
        assert!(closes("closes #5, closes #6", 6));
    }
}

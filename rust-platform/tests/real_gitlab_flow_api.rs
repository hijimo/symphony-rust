//! `GitlabFlowApi` against a real GitLab (design §5.6, §6).
//!
//! Read-only. Uses fixtures that already exist on the internal GitLab:
//! `zimei10525/jst-adk` (closed parent issue #114 with Tasks #115–#119,
//! merged MRs !40–!42, protected `main`) and
//! `zimei10525/symphony_e2e_test_repo` (open MR !4).
//!
//! Run with:
//! `cargo test -p symphony-platform --test real_gitlab_flow_api -- --ignored --nocapture`
//!
//! Needs `GITLAB_TOKEN`; `GITLAB_BASE_URL` defaults to the internal host.
//!
//! `real_write_path_and_merge` writes: it creates an issue, a branch and an
//! MR in `SYMPHONY_FLOW_WRITE_PROJECT`, merges the MR into the default
//! branch and closes the issue. It refuses to run without that variable.

use std::time::Duration;

use reqwest::Method;
use serde_json::{json, Value};

use symphony_platform::flow::merger::{evaluate, MergeDecision, DEFAULT_PROTECTED_PATHS};
use symphony_platform::flow::{FlowApi, FlowError, GitlabFlowApi, LabelAction};
use symphony_platform::stage::{Stage, LABEL_BLOCKED};

const DEFAULT_BASE: &str = "http://gitlab.jushuitan-inc.com:8081";
const ADK: &str = "zimei10525/jst-adk";
const E2E: &str = "zimei10525/symphony_e2e_test_repo";

fn base() -> String {
    dotenvy::dotenv().ok();
    std::env::var("GITLAB_BASE_URL")
        .unwrap_or_else(|_| DEFAULT_BASE.to_string())
        .trim_end_matches('/')
        .to_string()
}

fn token() -> String {
    dotenvy::dotenv().ok();
    std::env::var("GITLAB_TOKEN").expect("GITLAB_TOKEN must be set")
}

fn api(project: &str) -> GitlabFlowApi {
    GitlabFlowApi::new(&format!("{}/api/v4", base()), &token(), project).unwrap()
}

/// Raw REST call used as an independent oracle and to build fixtures.
async fn rest(method: Method, path: &str, body: Option<Value>) -> Value {
    let mut req = reqwest::Client::new()
        .request(method.clone(), format!("{}/api/v4{path}", base()))
        .header("PRIVATE-TOKEN", token());
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req.send().await.unwrap();
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert!(status.is_success(), "{method} {path} -> {status}: {text}");
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

async fn raw(path: &str) -> Value {
    rest(Method::GET, path, None).await
}

#[tokio::test]
#[ignore = "needs GITLAB_TOKEN and the internal GitLab"]
async fn real_issue_children_notes_and_label_events() {
    let api = api(ADK);
    let me = api.current_user().await.unwrap();
    assert!(!me.is_empty());

    let parent = api.issue(114).await.unwrap();
    assert!(parent.closed, "#114 is closed");
    assert!(parent.has_label("type/feature"));
    assert_eq!(parent.stage(), None);

    let tasks = api.child_tasks(114).await.unwrap();
    let iids: Vec<u64> = tasks.iter().map(|t| t.iid).collect();
    assert_eq!(iids, vec![115, 116, 117, 118, 119]);
    assert!(tasks.iter().all(|t| t.closed && !t.title.is_empty()));
    assert!(api.child_tasks(999_999).await.unwrap().is_empty());

    let notes = api.notes(114).await.unwrap();
    assert!(!notes.is_empty());
    assert!(notes.windows(2).all(|w| w[0].created_at <= w[1].created_at));
    assert!(notes.iter().any(|n| n.system));

    let events = api.label_events(114).await.unwrap();
    assert!(events
        .iter()
        .any(|e| e.label == "type/feature" && e.user == me));
    assert!(events
        .windows(2)
        .all(|w| (w[0].created_at, w[0].id) <= (w[1].created_at, w[1].id)));

    assert!(api.issue(999_999).await.unwrap_err().is_not_found());
}

#[tokio::test]
#[ignore = "needs GITLAB_TOKEN and the internal GitLab"]
async fn real_branches_and_protection() {
    let api = api(ADK);
    assert_eq!(api.default_branch(ADK).await.unwrap(), "main");

    let main = api.protected_branch(ADK, "main").await.unwrap().unwrap();
    assert!(main.blocks_developers(), "{main:?}");
    assert_eq!(
        api.protected_branch(ADK, "no-such-branch").await.unwrap(),
        None
    );

    let sha = api.branch_sha(ADK, "main").await.unwrap().unwrap();
    assert_eq!(sha.len(), 40);
    assert_eq!(api.branch_sha(ADK, "no-such-branch").await.unwrap(), None);

    // Search with a slash, the way task branches `<type>/<iid>-*` are found.
    let found = api.branches(E2E, "/musical").await.unwrap();
    let names: Vec<&str> = found.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, vec!["feature/musical-notes-5819"]);
    assert_eq!(found[0].1.len(), 40);
    assert!(api.branches(E2E, "/no-such-").await.unwrap().is_empty());
}

#[tokio::test]
#[ignore = "needs GITLAB_TOKEN and the internal GitLab"]
async fn real_merge_request_commits_files_and_behind_count() {
    let api = api(ADK);

    let mr = api.merge_request(ADK, 41).await.unwrap();
    assert_eq!(mr.state, "merged");
    assert_eq!(mr.source_branch, "feat/120-model-select");
    assert_eq!(mr.target_branch, "main");
    assert!(mr.sha.starts_with("d587c4b628"), "{}", mr.sha);
    assert!(!mr.draft);
    assert!(mr.head_pipeline.is_none(), "jst-adk has no CI");

    let commits = api.merge_request_commits(ADK, 41).await.unwrap();
    assert_eq!(commits.len(), 6);
    assert_eq!(commits.last().unwrap().sha, mr.sha, "oldest first");
    assert!(commits[0].message.starts_with("feat(vue-ui)"));

    let last_files = api.commit_files(ADK, &mr.sha).await.unwrap();
    assert_eq!(last_files, vec!["tooling/i18n-check.ts"]);

    let mr_files = api.merge_request_files(ADK, 41).await.unwrap();
    assert!(mr_files.len() >= 42, "{}", mr_files.len());
    assert!(mr_files.contains(&"tooling/i18n-check.ts".to_string()));
    assert!(mr_files.contains(&"apps/demo-vue/src/App.vue".to_string()));

    // Each later merge leaves the earlier MR head further behind main.
    let main = api.branch_sha(ADK, "main").await.unwrap().unwrap();
    assert_eq!(api.behind_count(ADK, &main, "main").await.unwrap(), 0);
    let mut behind = Vec::new();
    for iid in [40, 41, 42] {
        let head = api.merge_request(ADK, iid).await.unwrap().sha;
        behind.push(api.behind_count(ADK, &head, "main").await.unwrap());
    }
    assert!(
        behind[0] > behind[1] && behind[1] > behind[2] && behind[2] >= 2,
        "{behind:?}"
    );
}

#[tokio::test]
#[ignore = "needs GITLAB_TOKEN and the internal GitLab"]
async fn real_open_merge_request_with_pipeline() {
    let api = api(E2E);

    let open = api.open_merge_requests(E2E, "main", None).await.unwrap();
    assert!(open.iter().any(|m| m.iid == 4), "{open:?}");
    let by_source = api
        .open_merge_requests(E2E, "main", Some("issue-19-happy-notes"))
        .await
        .unwrap();
    assert_eq!(by_source.len(), 1);
    assert!(api
        .open_merge_requests(E2E, "main", Some("no-such-branch"))
        .await
        .unwrap()
        .is_empty());

    let mr = api.merge_request(E2E, 4).await.unwrap();
    assert_eq!(mr.state, "opened");
    let pipeline = mr.head_pipeline.clone().expect("MR !4 has a pipeline");
    assert_eq!(pipeline.sha, mr.sha);

    let oracle = raw(&format!(
        "/projects/{}/merge_requests/4?include_diverged_commits_count=true",
        urlencoding::encode(E2E)
    ))
    .await;
    assert_eq!(oracle["sha"].as_str().unwrap(), mr.sha);
    assert_eq!(
        oracle["head_pipeline"]["status"].as_str().unwrap(),
        pipeline.status
    );
    assert_eq!(oracle["has_conflicts"].as_bool().unwrap(), mr.has_conflicts);
    assert_eq!(
        oracle["diverged_commits_count"].as_u64().unwrap(),
        u64::from(api.behind_count(E2E, &mr.sha, "main").await.unwrap())
    );

    let commits = api.merge_request_commits(E2E, 4).await.unwrap();
    assert_eq!(commits.last().unwrap().sha, mr.sha);
}

/// The P3 end-to-end run produced MR !12 (integration branch -> main) whose
/// Task MRs were merged with merge commits. GitLab's commit diff of such a
/// merge lists the test file the merged branch brought in; only what the
/// merge changed relative to every parent counts for item 6.
#[tokio::test]
#[ignore = "needs GITLAB_TOKEN and the internal GitLab"]
async fn real_task_merges_into_the_integration_branch_are_not_test_edits() {
    use symphony_platform::flow::merger::tampered_test_files;
    let api = api(E2E);
    let commits = api.merge_request_commits(E2E, 12).await.unwrap();
    assert!(commits.iter().any(|c| c.parents.len() == 2), "{commits:?}");
    let mut naive = Vec::new();
    let mut exact = Vec::new();
    for c in commits {
        let files = api.commit_files(E2E, &c.sha).await.unwrap();
        let mut own = files.clone();
        for p in c.parents.iter().skip(1) {
            let other = api.compare_files(E2E, p, &c.sha).await.unwrap();
            own.retain(|f| other.contains(f));
        }
        naive.push((c.clone(), files));
        exact.push((c, own));
    }
    assert_eq!(
        tampered_test_files(&naive),
        vec!["tests/test_music_text.py"],
        "first-parent diffs alone blame the merge"
    );
    assert!(tampered_test_files(&exact).is_empty());
}

/// Items 7–9 for the same end-to-end requirement (#50): child Tasks closed,
/// every path of the spec's architecture impact list in the final MR, no
/// protected path touched.
#[tokio::test]
#[ignore = "needs GITLAB_TOKEN and the internal GitLab"]
async fn real_e2e_requirement_passes_the_remaining_merge_checks() {
    use symphony_platform::flow::merger::{architecture_paths, path_matches};
    let api = api(E2E);
    let tasks = api.child_tasks(50).await.unwrap();
    assert_eq!(tasks.len(), 2);
    assert!(tasks.iter().all(|t| t.closed), "{tasks:?}");
    let notes = api.notes(50).await.unwrap();
    let spec = notes
        .iter()
        .find(|n| n.body.starts_with("<!-- symphony:spec -->"))
        .unwrap();
    let listed = architecture_paths(&spec.body).unwrap();
    assert_eq!(listed, vec!["tests/test_music_text.py", "lullaby.txt"]);
    let changed = api.merge_request_files(E2E, 12).await.unwrap();
    assert!(listed.iter().all(|p| changed.contains(p)), "{changed:?}");
    assert!(!changed
        .iter()
        .any(|c| DEFAULT_PROTECTED_PATHS.iter().any(|p| path_matches(p, c))));
}

fn write_project() -> String {
    dotenvy::dotenv().ok();
    std::env::var("SYMPHONY_FLOW_WRITE_PROJECT")
        .expect("set SYMPHONY_FLOW_WRITE_PROJECT to a project this test may write to")
}

#[tokio::test]
#[ignore = "writes to SYMPHONY_FLOW_WRITE_PROJECT"]
async fn real_write_path_and_merge() {
    let project = write_project();
    let pid = urlencoding::encode(&project).into_owned();
    let api = api(&project);
    let me = api.current_user().await.unwrap();
    let default = api.default_branch(&project).await.unwrap();
    let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S").to_string();

    // Issue at Todo.
    let created = rest(
        Method::POST,
        &format!("/projects/{pid}/issues"),
        Some(json!({"title": format!("symphony flow e2e {stamp}"), "labels": "Todo"})),
    )
    .await;
    let iid = created["iid"].as_u64().unwrap();
    eprintln!("issue #{iid}");

    // Stage labels and attribution.
    api.set_stage(iid, Stage::InProgress).await.unwrap();
    let issue = api.issue(iid).await.unwrap();
    assert_eq!(issue.stage(), Some(Stage::InProgress), "{:?}", issue.labels);
    assert!(!issue.has_label("Todo"));
    let events = api.label_events(iid).await.unwrap();
    assert!(events
        .iter()
        .any(|e| e.label == "In Progress" && e.action == LabelAction::Add && e.user == me));
    assert!(events
        .iter()
        .any(|e| e.label == "Todo" && e.action == LabelAction::Remove && e.user == me));

    api.add_labels(iid, &[LABEL_BLOCKED]).await.unwrap();
    assert!(api.issue(iid).await.unwrap().has_label(LABEL_BLOCKED));
    api.remove_labels(iid, &[LABEL_BLOCKED]).await.unwrap();
    assert!(!api.issue(iid).await.unwrap().has_label(LABEL_BLOCKED));

    let marker = format!("<!-- symphony:e2e {stamp} -->");
    api.comment(iid, &format!("{marker}\nflow e2e"))
        .await
        .unwrap();
    let notes = api.notes(iid).await.unwrap();
    let note = notes.iter().find(|n| n.body.starts_with(&marker)).unwrap();
    assert_eq!(note.author, me);
    assert!(!note.system);

    // Task branch with one commit, MR that closes the issue.
    let branch = format!("feat/{iid}-flow-e2e");
    rest(
        Method::POST,
        &format!("/projects/{pid}/repository/commits"),
        Some(json!({
            "branch": branch,
            "start_branch": default,
            "commit_message": format!("chore: flow e2e #{iid}"),
            "actions": [{"action": "create", "file_path": format!("flow-e2e/{iid}.txt"), "content": stamp}],
        })),
    )
    .await;
    let head = api.branch_sha(&project, &branch).await.unwrap().unwrap();
    let found = api.branches(&project, &format!("/{iid}-")).await.unwrap();
    assert_eq!(found, vec![(branch.clone(), head.clone())]);
    let mr_iid = rest(
        Method::POST,
        &format!("/projects/{pid}/merge_requests"),
        Some(json!({
            "source_branch": branch,
            "target_branch": default,
            "title": format!("flow e2e #{iid}"),
            "description": format!("Closes #{iid}"),
            "remove_source_branch": true,
        })),
    )
    .await["iid"]
        .as_u64()
        .unwrap();
    eprintln!("MR !{mr_iid} head {head}");

    api.set_stage(iid, Stage::Merging).await.unwrap();
    let repos = vec![project.clone()];
    let protected: Vec<String> = DEFAULT_PROTECTED_PATHS
        .iter()
        .map(|s| s.to_string())
        .collect();
    let issue = api.issue(iid).await.unwrap();

    // Item 4: no verification evidence yet.
    match evaluate(&api, &issue, &repos, &protected, &[], &[])
        .await
        .unwrap()
    {
        MergeDecision::SendBack { item, reason } => assert_eq!(item, 4, "{reason}"),
        other => panic!("expected item 4, got {other:?}"),
    }

    let set_evidence = |sha: String| {
        let pid = pid.clone();
        async move {
            rest(
                Method::PUT,
                &format!("/projects/{pid}/merge_requests/{mr_iid}"),
                Some(json!({"description": format!(
                    "Closes #{iid}\n\n<!-- symphony:verify sha={} result=pass -->",
                    &sha[..12]
                )})),
            )
            .await;
        }
    };
    let decide = || async {
        let d = evaluate(&api, &issue, &repos, &protected, &[], &[])
            .await
            .unwrap();
        let p = api
            .merge_request(&project, mr_iid)
            .await
            .unwrap()
            .head_pipeline;
        eprintln!("{d:?} pipeline={p:?}");
        (d, p)
    };

    // Item 5: the head's pipeline runs (wait), then is canceled (send back).
    set_evidence(head.clone()).await;
    let pipeline_id = loop {
        let (d, _) = decide().await;
        assert!(matches!(d, MergeDecision::Wait(_)), "{d:?}");
        let list = raw(&format!("/projects/{pid}/pipelines?sha={head}")).await;
        if let Some(id) = list[0]["id"].as_u64() {
            break id;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    };
    rest(
        Method::POST,
        &format!("/projects/{pid}/pipelines/{pipeline_id}/cancel"),
        None,
    )
    .await;
    let mut canceled = None;
    for _ in 0..30 {
        let (d, p) = decide().await;
        if p.is_some_and(|p| p.status == "canceled") {
            canceled = Some(d);
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    match canceled.expect("pipeline shows canceled") {
        MergeDecision::SendBack { item, reason } => assert_eq!(item, 5, "{reason}"),
        other => panic!("expected item 5, got {other:?}"),
    }

    // A new head without CI: the old evidence no longer counts (item 4).
    rest(
        Method::POST,
        &format!("/projects/{pid}/repository/commits"),
        Some(json!({
            "branch": branch,
            "commit_message": format!("chore: flow e2e #{iid} follow-up [skip ci]"),
            "actions": [{"action": "update", "file_path": format!("flow-e2e/{iid}.txt"), "content": format!("{stamp}\n2")}],
        })),
    )
    .await;
    let old_head = head;
    let head = api.branch_sha(&project, &branch).await.unwrap().unwrap();
    assert_ne!(head, old_head);
    match decide().await.0 {
        MergeDecision::SendBack { item, reason } => assert_eq!(item, 4, "{reason}"),
        other => panic!("expected item 4, got {other:?}"),
    }

    set_evidence(head.clone()).await;
    let mut decision = decide().await.0;
    for _ in 0..30 {
        if !matches!(decision, MergeDecision::Wait(_)) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        decision = decide().await.0;
    }
    let mrs = match decision {
        MergeDecision::Merge(mrs) => mrs,
        other => panic!("expected merge, got {other:?}"),
    };
    assert_eq!(mrs.len(), 1);
    assert_eq!(mrs[0].iid, mr_iid);
    assert_eq!(mrs[0].sha, head);

    // GitLab refuses a merge at the previous head.
    match api.merge(&project, mr_iid, &old_head).await {
        Err(FlowError::Http { status, body, .. }) => {
            eprintln!("old head -> {status}: {body}");
            assert_eq!(status, 409);
        }
        other => panic!("merge at the old head: {other:?}"),
    }
    api.merge(&project, mr_iid, &head).await.unwrap();
    let merged = api.merge_request(&project, mr_iid).await.unwrap();
    assert_eq!(merged.state, "merged");
    let main = api.branch_sha(&project, &default).await.unwrap().unwrap();
    assert_eq!(
        api.behind_count(&project, &main, &default).await.unwrap(),
        0
    );
    // The project merges with a merge commit, the only commit `head` lacks.
    assert_eq!(
        api.behind_count(&project, &head, &default).await.unwrap(),
        1
    );
    eprintln!("merged into {default} at {main}");

    api.close_issue(iid).await.unwrap();
    assert!(api.issue(iid).await.unwrap().closed);
    if api.branch_sha(&project, &branch).await.unwrap().is_some() {
        rest(
            Method::DELETE,
            &format!(
                "/projects/{pid}/repository/branches/{}",
                urlencoding::encode(&branch)
            ),
            None,
        )
        .await;
    }
}

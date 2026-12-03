//! GitLab adapter behaviour the new dispatcher relies on
//! (docs/方案/harness-runner-refactor-design.md 3.1, 5.9 S1/S13).

use std::collections::HashMap;

use serde_json::{json, Value};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use symphony_platform::config::platform::{IssueFilter, PlatformConfig, WorkflowConfig};
use symphony_platform::platform::gitlab::GitlabAdapter;
use symphony_platform::platform::{IssueId, Platform};

const ISSUES: &str = "/projects/acme%2Fapp/issues";

fn config(base_url: &str) -> PlatformConfig {
    let labels = [
        "doc:intent",
        "doc:intent-review",
        "doc:spec",
        "doc:spec-review",
        "doc:plan",
        "doc:plan-review",
        "Todo",
        "In Progress",
        "Merging",
        "Merge Review",
        "Closed",
    ];
    let states: HashMap<String, String> = labels
        .iter()
        .map(|l| {
            (
                l.trim().to_lowercase().replace([' ', '-'], "_"),
                l.to_string(),
            )
        })
        .collect();
    PlatformConfig {
        kind: "gitlab".to_string(),
        api_token: "unused".to_string(),
        base_url: base_url.to_string(),
        owner: "acme".to_string(),
        repo: "app".to_string(),
        project_id: Some("acme/app".to_string()),
        allow_custom_host: true,
        issue_filter: IssueFilter {
            labels: vec!["Todo".to_string(), "In Progress".to_string()],
            assignee: None,
            milestone: None,
        },
        workflow: WorkflowConfig {
            states,
            active_states: vec!["todo".to_string(), "in_progress".to_string()],
            terminal_states: vec!["closed".to_string()],
        },
    }
}

fn issue(iid: u64, state: &str, issue_type: &str, labels: &[&str]) -> Value {
    json!({
        "id": 1000 + iid, "iid": iid, "title": format!("Issue {iid}"),
        "description": "d", "web_url": format!("https://gitlab.example/acme/app/-/issues/{iid}"),
        "labels": labels, "assignee": null, "state": state, "issue_type": issue_type,
        "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-02T00:00:00Z"
    })
}

#[tokio::test]
async fn candidates_query_only_open_parent_issues() {
    let server = MockServer::start().await;
    for label in ["Todo", "In Progress"] {
        Mock::given(method("GET"))
            .and(path(ISSUES))
            .and(query_param("labels", label))
            .and(query_param("state", "opened"))
            .and(query_param("issue_type", "issue"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([issue(
                if label == "Todo" { 1 } else { 2 },
                "opened",
                "issue",
                &[label]
            )])))
            .expect(1)
            .mount(&server)
            .await;
    }
    let adapter = GitlabAdapter::new_with_token(config(&server.uri()), "t").unwrap();
    let issues = adapter
        .fetch_candidate_issues(Default::default())
        .await
        .unwrap();
    let iids: Vec<u64> = issues.iter().map(|i| i.number).collect();
    assert_eq!(iids, vec![1, 2]);
}

#[tokio::test]
async fn closed_issue_is_terminal_whatever_its_labels() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{ISSUES}/7")))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(
            7,
            "closed",
            "issue",
            &["In Progress"],
        )))
        .mount(&server)
        .await;
    let adapter = GitlabAdapter::new_with_token(config(&server.uri()), "t").unwrap();
    let fetched = adapter.fetch_issue(IssueId(7)).await.unwrap();
    assert_eq!(fetched.workflow_state.as_deref(), Some("closed"));
    assert!(fetched.closed);
}

#[tokio::test]
async fn task_work_items_are_never_dispatchable() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{ISSUES}/8")))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(
            8,
            "opened",
            "task",
            &["Todo"],
        )))
        .mount(&server)
        .await;
    let adapter = GitlabAdapter::new_with_token(config(&server.uri()), "t").unwrap();
    let fetched = adapter.fetch_issue(IssueId(8)).await.unwrap();
    assert_eq!(fetched.workflow_state, None);
}

#[tokio::test]
async fn several_stage_labels_resolve_by_fixed_priority() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{ISSUES}/9")))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue(
            9,
            "opened",
            "issue",
            &["doc:spec", "Todo", "doc:plan-review"],
        )))
        .mount(&server)
        .await;
    let adapter = GitlabAdapter::new_with_token(config(&server.uri()), "t").unwrap();
    for _ in 0..5 {
        let fetched = adapter.fetch_issue(IssueId(9)).await.unwrap();
        assert_eq!(fetched.workflow_state.as_deref(), Some("todo"));
    }
}

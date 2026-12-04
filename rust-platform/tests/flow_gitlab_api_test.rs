//! GitlabFlowApi request and response shapes (wiremock).

use serde_json::json;
use wiremock::matchers::{body_json, body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use symphony_platform::flow::{FlowApi, GitlabFlowApi, LabelAction};
use symphony_platform::stage::Stage;

const ISSUE: &str = "/api/v4/projects/acme%2Fapp/issues/5";

async fn api(server: &MockServer) -> GitlabFlowApi {
    GitlabFlowApi::new(&format!("{}/api/v4", server.uri()), "tok", "acme/app").unwrap()
}

#[tokio::test]
async fn set_stage_adds_one_stage_label_and_removes_the_others() {
    let server = MockServer::start().await;
    let others: Vec<&str> = Stage::all_labels()
        .into_iter()
        .filter(|l| *l != "In Progress")
        .collect();
    Mock::given(method("PUT"))
        .and(path(ISSUE))
        .and(header("PRIVATE-TOKEN", "tok"))
        .and(body_json(
            json!({"add_labels": "In Progress", "remove_labels": others.join(",")}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    api(&server)
        .await
        .set_stage(5, Stage::InProgress)
        .await
        .unwrap();
}

#[tokio::test]
async fn issue_notes_and_label_events_are_parsed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(ISSUE))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "iid": 5, "title": "T", "description": null, "labels": ["Todo"], "state": "closed"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{ISSUE}/notes")))
        .and(query_param("sort", "asc"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 1, "body": "hi", "author": {"username": "alice"},
             "created_at": "2026-01-01T00:00:00Z", "system": false}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{ISSUE}/resource_label_events")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 9, "action": "remove", "label": {"name": "Todo"}, "user": {"username": "bob"},
             "created_at": "2026-01-02T00:00:00Z"},
            {"id": 8, "action": "add", "label": {"name": "Todo"}, "user": {"username": "alice"},
             "created_at": "2026-01-01T00:00:00Z"},
            {"id": 7, "action": "add", "label": null, "user": null,
             "created_at": "2026-01-01T00:00:00Z"}
        ])))
        .mount(&server)
        .await;
    let api = api(&server).await;
    let issue = api.issue(5).await.unwrap();
    assert!(issue.closed);
    assert_eq!(issue.description, "");
    assert_eq!(issue.stage(), Some(Stage::Todo));
    let notes = api.notes(5).await.unwrap();
    assert_eq!(notes[0].author, "alice");
    let events = api.label_events(5).await.unwrap();
    assert_eq!(events.len(), 2, "deleted labels are skipped");
    assert_eq!(events[0].id, 8, "oldest first");
    assert_eq!(events[1].action, LabelAction::Remove);
    assert_eq!(events[1].user, "bob");
}

#[tokio::test]
async fn child_tasks_come_from_the_work_item_hierarchy() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .and(body_partial_json(
            json!({"variables": {"path": "acme/app", "iid": "5"}}),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": {"project": {
                "workItems": {"nodes": [{"widgets": [
                    {},
                    {"children": {"nodes": [
                        {"iid": "7", "title": "B", "state": "CLOSED"},
                        {"iid": "6", "title": "A", "state": "OPEN"}
                    ]}}
                ]}]}
            }}})),
        )
        .mount(&server)
        .await;
    let tasks = api(&server).await.child_tasks(5).await.unwrap();
    assert_eq!(tasks.len(), 2);
    assert_eq!((tasks[0].iid, tasks[0].closed), (6, false));
    assert_eq!((tasks[1].iid, tasks[1].closed), (7, true));
}

#[tokio::test]
async fn graphql_errors_are_reported() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/graphql"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"errors": [{"message": "boom"}], "data": null})),
        )
        .mount(&server)
        .await;
    assert!(api(&server).await.child_tasks(5).await.is_err());
}

#[tokio::test]
async fn repository_queries() {
    let server = MockServer::start().await;
    let p = "/api/v4/projects/acme%2Fapp";
    Mock::given(method("GET"))
        .and(path(format!("{p}/protected_branches/main")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "main", "push_access_levels": [{"access_level": 40}]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{p}/protected_branches/dev")))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "404"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{p}/repository/compare")))
        .and(query_param("from", "abc"))
        .and(query_param("to", "main"))
        .and(query_param("straight", "false"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"commits": [{"id": "1"}, {"id": "2"}]})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{p}/merge_requests/3/commits")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": "new", "message": "fix"}, {"id": "old", "message": "test\n\nSymphony-Test: 6"}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{p}/merge_requests/3")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "iid": 3, "source_branch": "integration/5-x", "target_branch": "main",
            "state": "opened", "draft": false, "has_conflicts": false, "sha": "new",
            "description": "Closes #5", "web_url": "u",
            "head_pipeline": {"id": 41, "sha": "new", "status": "running"}
        })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("{p}/merge_requests/3/merge")))
        .and(body_json(json!({"sha": "new"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{p}/merge_requests/3/diffs")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"old_path": "a.rs", "new_path": "b.rs"}, {"old_path": "c.rs", "new_path": "c.rs"}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{p}/repository/branches/gone")))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let api = api(&server).await;
    let protected = api
        .protected_branch("acme/app", "main")
        .await
        .unwrap()
        .unwrap();
    assert!(protected.blocks_developers());
    assert_eq!(api.protected_branch("acme/app", "dev").await.unwrap(), None);
    assert_eq!(
        api.behind_count("acme/app", "abc", "main").await.unwrap(),
        2
    );
    let commits = api.merge_request_commits("acme/app", 3).await.unwrap();
    assert_eq!(commits[0].sha, "old", "oldest first");
    let mr = api.merge_request("acme/app", 3).await.unwrap();
    assert_eq!(mr.head_pipeline.unwrap().status, "running");
    assert_eq!(
        api.merge_request_files("acme/app", 3).await.unwrap(),
        vec!["a.rs", "b.rs", "c.rs"]
    );
    assert_eq!(api.branch_sha("acme/app", "gone").await.unwrap(), None);
    api.merge("acme/app", 3, "new").await.unwrap();
}

#[tokio::test]
async fn pipeline_of_a_head_and_why_its_jobs_failed() {
    // Shapes checked against GitLab CE 19.5.3 (appendix C.11).
    let server = MockServer::start().await;
    let p = "/api/v4/projects/acme%2Fapp";
    Mock::given(method("GET"))
        .and(path(format!("{p}/pipelines")))
        .and(query_param("sha", "head"))
        .and(query_param("per_page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": 52, "sha": "head", "status": "failed", "ref": "integration/5-x"}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{p}/pipelines")))
        .and(query_param("sha", "none"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{p}/pipelines/52/jobs")))
        .and(query_param("scope[]", "failed"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"name": "test", "status": "failed", "failure_reason": "stuck_pending_no_matching_runners"},
            {"name": "lint", "status": "failed"}
        ])))
        .mount(&server)
        .await;

    let api = api(&server).await;
    let pipeline = api
        .pipeline_for_sha("acme/app", "head")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((pipeline.id, pipeline.status.as_str()), (52, "failed"));
    assert_eq!(
        api.pipeline_for_sha("acme/app", "none").await.unwrap(),
        None
    );
    assert_eq!(
        api.pipeline_failure_reasons("acme/app", 52).await.unwrap(),
        vec!["stuck_pending_no_matching_runners"]
    );
}

#[tokio::test]
async fn server_errors_are_transient_and_client_errors_are_not() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(ISSUE))
        .respond_with(ResponseTemplate::new(502))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let api = api(&server).await;
    assert!(api.issue(5).await.unwrap_err().is_transient());
    assert!(!api.current_user().await.unwrap_err().is_transient());
}

// --- web-platform's internal approval API (contract for P4) ---

use symphony_platform::flow::approvals::{ApprovalSource, HttpApprovalSource};
use symphony_platform::stage::Gate;

#[tokio::test]
async fn approval_records_are_read_with_the_internal_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/internal/v1/approvals"))
        .and(query_param("project", "acme/app"))
        .and(query_param("iid", "5"))
        .and(header("authorization", "Bearer svc"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "track": "plan",
            "exempt": ["G1", "G2"],
            "gates": [{"gate": "G3", "content_hash": "sha256:aa", "approved_by": "alice",
                       "approved_at": "2026-12-01T00:00:00Z"}],
            "approvers": {"G3": ["alice"]},
            "merge_confirmations": ["abc"]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/internal/v1/approvals"))
        .and(query_param("iid", "6"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/internal/v1/approvals/invalidate"))
        .and(header("authorization", "Bearer svc"))
        .and(body_json(json!({
            "project": "acme/app", "iid": 5, "from_gate": "G2", "reason": "changed"
        })))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let source = HttpApprovalSource::new(&server.uri(), "svc").unwrap();
    let r = source.records("acme/app", 5).await.unwrap();
    assert_eq!(r.track, "plan");
    assert!(r.is_exempt(Gate::G1) && !r.is_exempt(Gate::G3));
    assert_eq!(r.approval(Gate::G3).unwrap().content_hash, "sha256:aa");
    assert_eq!(r.merge_confirmations, vec!["abc"]);
    let none = source.records("acme/app", 6).await.unwrap();
    assert!(none.gates.is_empty() && none.track == "full");
    source
        .invalidate("acme/app", 5, Gate::G2, "changed")
        .await
        .unwrap();
}

#[tokio::test]
async fn approval_api_errors_are_unavailable() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/internal/v1/approvals"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let source = HttpApprovalSource::new(&server.uri(), "svc").unwrap();
    assert!(source.records("acme/app", 5).await.is_err());
}

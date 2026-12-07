//! Requirement detail, list, inbox, reminders and resume (design §3.6, §4.1,
//! appendix D.3).

mod req_support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use req_support::{ReqApp, INTENT, SPEC, TASKS, TOKEN_USER};
use web_platform::models::ServiceStatus;
use web_platform::process_manager::ProcessState;
use web_platform::sdlc::requirement::store::{self, NewApproval};
use web_platform::sdlc::requirement::{anchor, runs, Gate};
use web_platform::services::runtime_state::{
    Instance, RunningIssue, RuntimeAlert, RuntimeSnapshot, RuntimeTokens,
};

fn snapshot(
    running: Vec<RunningIssue>,
    alerts: Vec<RuntimeAlert>,
    paused: Option<&str>,
) -> RuntimeSnapshot {
    RuntimeSnapshot {
        fetched_at: chrono::Utc::now(),
        stale: false,
        running,
        retrying: vec![],
        dispatch_paused: paused.map(str::to_string),
        alerts,
    }
}

fn running(iid: u64) -> RunningIssue {
    RunningIssue {
        issue_id: iid.to_string(),
        issue_identifier: format!("#{iid}"),
        state: "in_progress".into(),
        turn_count: 0,
        started_at: "2026-11-25T08:00:00Z".into(),
        last_event_at: Some("2026-11-25T08:05:00Z".into()),
        tokens: RuntimeTokens::default(),
        credit_used: 1.5,
        current_command: Some("cargo test".into()),
        last_message: Some("running tests".into()),
    }
}

fn item(items: &[Value], iid: u64) -> &Value {
    items
        .iter()
        .find(|i| i["iid"] == iid)
        .unwrap_or_else(|| panic!("no inbox item #{iid}: {items:#?}"))
}

#[tokio::test]
async fn requirement_detail_shows_tasks_mrs_branch_run_and_approvals() {
    let app = ReqApp::new().await;
    let iid = app
        .gitlab
        .add_issue("门户显示理赔进度", INTENT, &["In Progress", "type/feature"]);
    app.gitlab.add_note(iid, TOKEN_USER, SPEC);
    app.gitlab.add_note(iid, TOKEN_USER, TASKS);
    app.gitlab.add_note(
        iid,
        TOKEN_USER,
        "<!-- symphony:workpad -->\n进度：1/2\n<!-- symphony:integration branch=integration/1-progress -->",
    );
    let t1 = app.gitlab.add_task(iid, "后端接口", true);
    app.gitlab
        .behind
        .lock()
        .unwrap()
        .insert("integration/1-progress".into(), 3);
    app.gitlab
        .add_mr("Task 后端", "task/2-api", "integration/1-progress", &[t1]);
    let final_mr = app
        .gitlab
        .add_mr("门户显示进度", "integration/1-progress", "main", &[iid]);
    store::record_approval(
        &app.pool(),
        &NewApproval {
            project_id: app.project_id,
            issue_iid: iid,
            gate: Gate::G1,
            content_hash: &anchor::hash(INTENT),
            snapshot_note_id: None,
            approved_by: None,
            approver_name: "admin",
        },
    )
    .unwrap();
    runs::upsert(
        &app.pool(),
        app.project_id,
        &[json!({"run_id": "r1", "issue_id": iid.to_string(), "stage": "doc:spec", "outcome": "finished",
                 "credit_used": 1.0, "started_at": "2026-11-24T08:00:00Z"})],
    )
    .unwrap();
    app.runtime.record(
        app.project_id,
        Instance::Dev,
        snapshot(
            vec![running(iid)],
            vec![RuntimeAlert {
                issue_id: iid.to_string(),
                kind: "label_conflict".into(),
                message: "多个状态 label".into(),
                since: "2026-11-25T07:00:00Z".into(),
            }],
            None,
        ),
    );

    let (st, v) = app.get(&app.req(&format!("/{iid}"))).await;
    assert_eq!(st, 200, "{v}");
    let d = &v["data"];
    assert_eq!(d["stage"], "in_progress");
    assert_eq!(d["kind"], "feature");
    assert_eq!(d["track"], "full");
    assert_eq!(d["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(d["tasks"][0]["closed"], true);
    assert_eq!(d["integrationBranch"]["name"], "integration/1-progress");
    assert_eq!(d["integrationBranch"]["behindBy"], 3);
    let mrs = d["mergeRequests"].as_array().unwrap();
    assert!(
        mrs.iter()
            .any(|m| m["iid"] == final_mr && m["final"] == true),
        "{mrs:?}"
    );
    assert_eq!(d["currentRun"]["currentCommand"], "cargo test");
    assert_eq!(d["currentRun"]["creditUsed"], 1.5);
    assert_eq!(d["runs"][0]["run_id"], "r1");
    assert_eq!(d["creditTotal"], 1.0);
    assert_eq!(d["approvals"][0]["gate"], "G1");
    assert_eq!(d["alerts"][0]["kind"], "label_conflict");
    assert!(d["workpad"].as_str().unwrap().contains("进度：1/2"));
}

#[tokio::test]
async fn requirement_list_holds_parent_issues_with_a_stage() {
    let app = ReqApp::new().await;
    let a = app.gitlab.add_issue("a", INTENT, &["doc:spec"]);
    let b = app
        .gitlab
        .add_issue("b", INTENT, &["Merge Review", "symphony/blocked"]);
    let plain = app.gitlab.add_issue("plain", "", &["bug"]);
    let task = app.gitlab.add_task(a, "t", false);
    let (st, v) = app.get(&app.req("")).await;
    assert_eq!(st, 200, "{v}");
    let iids: Vec<u64> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["iid"].as_u64().unwrap())
        .collect();
    assert!(iids.contains(&a) && iids.contains(&b), "{iids:?}");
    assert!(!iids.contains(&plain) && !iids.contains(&task), "{iids:?}");
    let row = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["iid"] == b)
        .unwrap();
    assert_eq!(row["stage"], "merge_review");
    assert_eq!(row["blocked"], true);
}

#[tokio::test]
async fn inbox_collects_what_people_have_to_do() {
    let app = ReqApp::new().await;
    let bob_id = {
        app.member("bob", 30).await;
        app.user_id("bob").await
    };
    let carol = app.member("carol", 30).await;
    let (st, _) = app
        .put(
            &format!("/api/projects/{}/gate-approvers", app.project_id),
            json!({"G2": [bob_id]}),
        )
        .await;
    assert_eq!(st, 200);

    let g1 = app.gitlab.add_issue("g1", INTENT, &["doc:intent-review"]);
    let g2 = app.gitlab.add_issue("g2", INTENT, &["doc:spec-review"]);
    app.gitlab.add_note(g2, TOKEN_USER, SPEC);
    let mr = app.gitlab.add_issue("mr", INTENT, &["Merge Review"]);
    let q = app
        .gitlab
        .add_issue("question", INTENT, &["In Progress", "symphony/blocked"]);
    app.gitlab
        .add_note(q, TOKEN_USER, "需要确认：进度数据从哪个服务取？");
    let changed = app
        .gitlab
        .add_issue("changed", INTENT, &["Todo", "symphony/blocked"]);
    app.gitlab.add_note(
        changed,
        TOKEN_USER,
        "<!-- symphony:approval-blocked gates=G1 -->\nintent 变了",
    );
    let failed = app
        .gitlab
        .add_issue("failed", INTENT, &["doc:plan", "symphony/failed"]);
    app.gitlab.add_note(
        failed,
        TOKEN_USER,
        "<!-- symphony:failed group=plan count=3 -->\nplan 连续失败 3 次：no progress",
    );
    let draft = app.gitlab.add_issue("draft", INTENT, &["doc:intent"]);
    let quiet = app.gitlab.add_issue("quiet", INTENT, &["In Progress"]);
    let merged = app.gitlab.add_issue("merged", INTENT, &[]);
    app.gitlab
        .add_note(merged, TOKEN_USER, "<!-- symphony:merged -->\n已合并：!7");
    app.gitlab.close(merged);
    app.runtime.record(
        app.project_id,
        Instance::Dev,
        snapshot(
            vec![],
            vec![RuntimeAlert {
                issue_id: String::new(),
                kind: "login_lost".into(),
                message: "kiro-cli 未登录".into(),
                since: "2026-11-25T07:00:00Z".into(),
            }],
            Some("kiro-cli 未登录"),
        ),
    );
    // A fresh review is not overdue.
    app.gitlab.start_clock_at(chrono::Utc::now());
    let fresh = app
        .gitlab
        .add_issue("fresh", INTENT, &["doc:intent-review"]);

    let (st, v) = app.get("/api/inbox").await;
    assert_eq!(st, 200, "{v}");
    let items = v["data"]["items"].as_array().unwrap().clone();
    assert_eq!(item(&items, g1)["kind"], "gate");
    assert_eq!(item(&items, g1)["gate"], "G1");
    assert_eq!(item(&items, g1)["overdue"], true);
    assert_eq!(item(&items, fresh)["overdue"], false);
    assert_eq!(item(&items, g2)["gate"], "G2");
    assert_eq!(item(&items, mr)["kind"], "merge_review");
    assert_eq!(item(&items, q)["kind"], "question");
    assert!(item(&items, q)["message"]
        .as_str()
        .unwrap()
        .contains("进度数据"));
    assert_eq!(item(&items, changed)["kind"], "approval_changed");
    assert_eq!(item(&items, failed)["kind"], "failed");
    assert!(item(&items, failed)["message"]
        .as_str()
        .unwrap()
        .contains("连续失败"));
    assert_eq!(item(&items, draft)["kind"], "intent_draft");
    assert_eq!(item(&items, merged)["kind"], "merged");
    assert!(!items.iter().any(|i| i["iid"] == quiet));
    // Overdue items come first.
    assert_eq!(items.last().unwrap()["overdue"], false, "{items:#?}");
    let alerts = v["data"]["alerts"].as_array().unwrap();
    assert!(alerts.iter().any(|a| a["kind"] == "login_lost"));
    assert!(alerts.iter().any(|a| a["kind"] == "dispatch_paused"));

    // Carol is not a G2 approver: she sees the item but cannot act on it.
    let (_, v) = app.get_as(&carol, "/api/inbox").await;
    let items = v["data"]["items"].as_array().unwrap();
    assert_eq!(item(items, g2)["canAct"], false);
    assert_eq!(item(items, g1)["canAct"], true);
}

#[tokio::test]
async fn a_merge_check_that_blocks_shows_the_mergers_reason() {
    // rust-platform blocks a Merging issue when no runner can run the
    // pipeline; the inbox shows why instead of an empty question.
    let app = ReqApp::new().await;
    let iid = app
        .gitlab
        .add_issue("runner", INTENT, &["Merging", "symphony/blocked"]);
    app.gitlab.add_note(
        iid,
        TOKEN_USER,
        "<!-- symphony:merge-check item=5 -->\nacme/app !3 的 pipeline 52 失败：GitLab 上没有能运行它的 runner。",
    );
    let (st, v) = app.get("/api/inbox").await;
    assert_eq!(st, 200, "{v}");
    let items = v["data"]["items"].as_array().unwrap();
    let it = item(items, iid);
    assert_eq!(it["kind"], "question");
    let message = it["message"].as_str().unwrap_or_default();
    assert!(message.contains("没有能运行它的 runner"), "{it}");
    assert!(!message.contains("symphony:merge-check"), "{it}");
}

#[tokio::test]
async fn overdue_requirements_are_reminded_once() {
    let app = ReqApp::new().await;
    let bob_id = {
        app.member("bob", 30).await;
        app.user_id("bob").await
    };
    let (st, _) = app
        .put(
            &format!("/api/projects/{}/gate-approvers", app.project_id),
            json!({"G1": [bob_id]}),
        )
        .await;
    assert_eq!(st, 200);
    let old = app
        .gitlab
        .add_issue("等很久了", INTENT, &["doc:intent-review"]);
    app.gitlab.start_clock_at(chrono::Utc::now());
    let _fresh = app
        .gitlab
        .add_issue("刚提交", INTENT, &["doc:intent-review"]);

    web_platform::sdlc::requirement::inbox::remind_all(&app.state).await;
    let sent = app.notifications.all();
    assert_eq!(sent.len(), 1, "{sent:#?}");
    assert!(
        sent[0].title.contains(&format!("#{old}")),
        "{}",
        sent[0].title
    );
    assert!(sent[0].message.contains("@bob"), "{}", sent[0].message);
    web_platform::sdlc::requirement::inbox::remind_all(&app.state).await;
    assert_eq!(app.notifications.all().len(), 1);
}

#[tokio::test]
async fn owners_resume_dispatch_after_the_login_is_fixed() {
    let app = ReqApp::new().await;
    let resumed = Arc::new(AtomicBool::new(false));
    let r = resumed.clone();
    let server = axum::Router::new().route(
        "/api/v1/resume",
        axum::routing::post(move || {
            let r = r.clone();
            async move {
                r.store(true, Ordering::SeqCst);
                axum::http::StatusCode::ACCEPTED
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, server).await.unwrap() });
    app.state.process_manager.set_state(
        app.project_id,
        ProcessState {
            pid: 1,
            started_at: chrono::Utc::now(),
            status: ServiceStatus::Running,
            restart_count: 0,
            api_port: Some(port),
        },
    );
    let carol = app.member("carol", 30).await;
    let path = format!("/api/projects/{}/resume-dispatch", app.project_id);
    let (st, _) = app.post_as(&carol, &path, json!({})).await;
    assert_eq!(st, 403);
    let (st, v) = app.post(&path, json!({})).await;
    assert_eq!(st, 200, "{v}");
    assert!(resumed.load(Ordering::SeqCst));
}

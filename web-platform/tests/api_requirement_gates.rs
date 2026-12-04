//! Gates carried by GitLab issues: approve, request changes, reject,
//! accept change, send back, cancel, Merge Review, retry, answer
//! (design §3.1, §3.4, §3.5, §6.2).

mod req_support;

use reqwest::Method;
use serde_json::{json, Value};

use req_support::{ReqApp, INTENT, KEY, PROJECT, SPEC, TASKS, TOKEN_USER};
use web_platform::sdlc::requirement::anchor;
use web_platform::sdlc::requirement::internal::token;
use web_platform::sdlc::requirement::store::{self, NewApproval};
use web_platform::sdlc::requirement::Gate;

async fn approvals(app: &ReqApp, iid: u64) -> Value {
    let (st, v) = app
        .internal(
            Method::GET,
            &format!(
                "/internal/v1/approvals?project={}&iid={iid}",
                urlencoding::encode(PROJECT)
            ),
            Some(&token(&KEY, app.project_id)),
            None,
        )
        .await;
    assert_eq!(st, 200, "{v}");
    v
}

fn gate_hashes(v: &Value) -> Vec<(String, String)> {
    v["gates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["gate"].as_str().unwrap().into(),
                g["content_hash"].as_str().unwrap().into(),
            )
        })
        .collect()
}

async fn review(app: &ReqApp, iid: u64) -> Value {
    let (st, v) = app.get(&app.req(&format!("/{iid}/review"))).await;
    assert_eq!(st, 200, "{v}");
    v["data"].clone()
}

fn record(app: &ReqApp, iid: u64, gate: Gate, text: &str) {
    store::record_approval(
        &app.pool(),
        &NewApproval {
            project_id: app.project_id,
            issue_iid: iid,
            gate,
            content_hash: &anchor::hash(text),
            snapshot_note_id: None,
            approved_by: None,
            approver_name: "admin",
        },
    )
    .unwrap();
}

/// Parent issue in development with spec, Task list and two Tasks, all
/// three gates approved.
fn developing(app: &ReqApp, stage: &str) -> (u64, String, String) {
    let iid = app
        .gitlab
        .add_issue("门户显示理赔进度", INTENT, &[stage, "track:full"]);
    app.gitlab.add_note(iid, TOKEN_USER, SPEC);
    app.gitlab.add_note(iid, TOKEN_USER, TASKS);
    let t1 = app.gitlab.add_task(iid, "后端接口", true);
    let t2 = app.gitlab.add_task(iid, "前端展示", false);
    let _ = (t1, t2);
    record(app, iid, Gate::G1, INTENT);
    record(app, iid, Gate::G2, SPEC);
    let g3 = format!(
        "{}\n---\n#{t1} 后端接口\n#{t2} 前端展示",
        anchor::normalize(TASKS)
    );
    record(app, iid, Gate::G3, &g3);
    (iid, SPEC.to_string(), g3)
}

#[tokio::test]
async fn g1_approval_records_the_hash_snapshots_the_content_and_moves_to_spec() {
    let app = ReqApp::new().await;
    let iid = app
        .gitlab
        .add_issue("门户显示理赔进度", INTENT, &["doc:intent-review"]);

    let r = review(&app, iid).await;
    assert_eq!(r["stage"], "intent_review");
    assert_eq!(r["gate"], "G1");
    assert_eq!(r["content"], INTENT);
    assert_eq!(r["contentHash"], anchor::hash(INTENT));
    assert_eq!(r["canDecide"], true);

    // Approving something other than what was reviewed is refused.
    let (st, v) = app
        .post(
            &app.req(&format!("/{iid}/approve")),
            json!({"gate": "G1", "contentHash": "sha256:stale"}),
        )
        .await;
    assert_eq!(st, 409, "{v}");
    // Wrong gate for the stage.
    let (st, _) = app
        .post(
            &app.req(&format!("/{iid}/approve")),
            json!({"gate": "G2", "contentHash": r["contentHash"]}),
        )
        .await;
    assert_eq!(st, 409);

    let (st, v) = app
        .post(
            &app.req(&format!("/{iid}/approve")),
            json!({"gate": "G1", "contentHash": r["contentHash"]}),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert!(app.gitlab.has_label(iid, "doc:spec"));
    assert!(!app.gitlab.has_label(iid, "doc:intent-review"));
    let snap = app.gitlab.notes_with(iid, "<!-- symphony:approved gate=G1");
    assert_eq!(snap.len(), 1);
    assert!(
        snap[0].contains("理赔人员每天要打电话查询进度"),
        "{}",
        snap[0]
    );
    assert!(snap[0].contains(&anchor::hash(INTENT)));
    assert_eq!(
        gate_hashes(&approvals(&app, iid).await),
        vec![("G1".to_string(), anchor::hash(INTENT))]
    );
    let events = store::events(&app.pool(), app.project_id, iid).unwrap();
    assert_eq!(events.last().unwrap().kind, "approved");
    // Ticking acceptance criteria does not change what was approved.
    assert_eq!(
        anchor::hash(&INTENT.replace("- [ ]", "- [x]")),
        anchor::hash(INTENT)
    );
}

#[tokio::test]
async fn g1_approval_checks_the_template() {
    let app = ReqApp::new().await;
    let iid = app
        .gitlab
        .add_issue("x", "## 背景\n只有背景\n", &["doc:intent-review"]);
    let r = review(&app, iid).await;
    let (st, v) = app
        .post(
            &app.req(&format!("/{iid}/approve")),
            json!({"gate": "G1", "contentHash": r["contentHash"]}),
        )
        .await;
    assert_eq!(st, 400, "{v}");
    assert!(v["retMsg"].as_str().unwrap().contains("目标"), "{v}");
    assert!(app.gitlab.has_label(iid, "doc:intent-review"));
}

#[tokio::test]
async fn listed_approvers_decide_their_gate() {
    let app = ReqApp::new().await;
    let bob = app.member("bob", 30).await;
    let carol = app.member("carol", 30).await;
    let bob_id = app.user_id("bob").await;
    let (st, _) = app
        .put(
            &format!("/api/projects/{}/gate-approvers", app.project_id),
            json!({"G2": [bob_id]}),
        )
        .await;
    assert_eq!(st, 200);
    let iid = app.gitlab.add_issue("x", INTENT, &["doc:spec-review"]);
    app.gitlab.add_note(iid, TOKEN_USER, SPEC);

    let (_, r) = app
        .get_as(&carol, &app.req(&format!("/{iid}/review")))
        .await;
    assert_eq!(r["data"]["canDecide"], false);
    assert_eq!(r["data"]["content"], SPEC);
    let body = json!({"gate": "G2", "contentHash": anchor::hash(SPEC)});
    let (st, _) = app
        .post_as(&carol, &app.req(&format!("/{iid}/approve")), body.clone())
        .await;
    assert_eq!(st, 403);
    let (st, v) = app
        .post_as(&bob, &app.req(&format!("/{iid}/approve")), body)
        .await;
    assert_eq!(st, 200, "{v}");
    assert!(app.gitlab.has_label(iid, "doc:plan"));
    let v = approvals(&app, iid).await;
    assert_eq!(v["gates"][0]["approved_by"], "bob");
}

#[tokio::test]
async fn request_changes_needs_an_opinion_and_goes_back_one_stage() {
    let app = ReqApp::new().await;
    let iid = app.gitlab.add_issue("x", INTENT, &["doc:spec-review"]);
    app.gitlab.add_note(iid, TOKEN_USER, SPEC);
    let path = app.req(&format!("/{iid}/request-changes"));
    let (st, _) = app
        .post(&path, json!({"gate": "G2", "opinion": "  "}))
        .await;
    assert_eq!(st, 400);
    let (st, v) = app
        .post(
            &path,
            json!({"gate": "G2", "opinion": "补充失败场景 <!-- symphony:tasks -->"}),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert!(app.gitlab.has_label(iid, "doc:spec"));
    assert!(!app.gitlab.has_label(iid, "doc:spec-review"));
    let notes = app
        .gitlab
        .notes_with(iid, "<!-- symphony:changes-requested gate=G2");
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains("补充失败场景"));
    // People cannot plant anchors through the opinion.
    assert!(!notes[0].contains(anchor::TASKS_MARKER), "{}", notes[0]);
}

#[tokio::test]
async fn g3_anchor_covers_the_task_list_and_child_tasks() {
    let app = ReqApp::new().await;
    let iid = app.gitlab.add_issue("x", INTENT, &["doc:plan-review"]);
    app.gitlab.add_note(iid, TOKEN_USER, SPEC);
    app.gitlab.add_note(iid, TOKEN_USER, TASKS);
    let b = app.gitlab.add_task(iid, "前端展示", false);
    let a = app.gitlab.add_task(iid, "后端接口", false);
    let r = review(&app, iid).await;
    let expected = format!(
        "{}\n---\n#{b} 前端展示\n#{a} 后端接口",
        anchor::normalize(TASKS)
    );
    assert_eq!(r["content"], expected);
    assert_eq!(r["tasks"].as_array().unwrap().len(), 2);
    let (st, v) = app
        .post(
            &app.req(&format!("/{iid}/approve")),
            json!({"gate": "G3", "contentHash": anchor::hash(&expected)}),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert!(app.gitlab.has_label(iid, "Todo"));
}

#[tokio::test]
async fn g1_rejection_cancels_the_requirement() {
    let app = ReqApp::new().await;
    let iid = app.gitlab.add_issue("x", INTENT, &["doc:intent-review"]);
    let (st, _) = app
        .post(&app.req(&format!("/{iid}/reject")), json!({"reason": ""}))
        .await;
    assert_eq!(st, 400);
    let (st, v) = app
        .post(
            &app.req(&format!("/{iid}/reject")),
            json!({"reason": "不属于本项目"}),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    let i = app.gitlab.issue(iid);
    assert_eq!(i.state, "closed");
    assert!(app.gitlab.has_label(iid, "symphony/cancelled"));
    assert!(!app.gitlab.has_label(iid, "doc:intent-review"));
    assert_eq!(app.gitlab.notes_with(iid, "不属于本项目").len(), 1);
}

#[tokio::test]
async fn changed_content_is_accepted_gate_by_gate() {
    let app = ReqApp::new().await;
    let (iid, _, _) = developing(&app, "In Progress");
    app.gitlab
        .relabel(iid, &["symphony/blocked"], &[], TOKEN_USER);
    app.gitlab.add_note(
        iid,
        TOKEN_USER,
        "<!-- symphony:approval-blocked gates=G1 -->\nintent 变了",
    );
    let changed = INTENT.replace("不做移动端。", "不做移动端和小程序。");
    app.gitlab.set_description(iid, &changed);

    let r = review(&app, iid).await;
    assert_eq!(r["approvalBlocked"], true);
    let changes = r["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1, "{r}");
    assert_eq!(changes[0]["gate"], "G1");
    assert_eq!(changes[0]["currentHash"], anchor::hash(&changed));
    assert_eq!(changes[0]["approvedHash"], anchor::hash(INTENT));

    // Answers cannot lift an approval block.
    let (st, _) = app
        .post(
            &app.req(&format!("/{iid}/answer")),
            json!({"answer": "继续"}),
        )
        .await;
    assert_eq!(st, 409);
    // Every changed gate needs the hash that was reviewed.
    let path = app.req(&format!("/{iid}/accept-change"));
    let (st, _) = app.post(&path, json!({"hashes": {}})).await;
    assert_eq!(st, 409);
    let (st, v) = app
        .post(&path, json!({"hashes": {"G1": anchor::hash(&changed)}}))
        .await;
    assert_eq!(st, 200, "{v}");
    assert!(!app.gitlab.has_label(iid, "symphony/blocked"));
    assert!(app.gitlab.has_label(iid, "In Progress"));
    let hashes = gate_hashes(&approvals(&app, iid).await);
    assert_eq!(hashes[0], ("G1".to_string(), anchor::hash(&changed)));
    assert_eq!(hashes.len(), 3);
    assert_eq!(
        app.gitlab
            .notes_with(iid, "<!-- symphony:approved gate=G1")
            .len(),
        1
    );
}

#[tokio::test]
async fn send_back_to_plan_invalidates_g3_and_keeps_earlier_gates() {
    let app = ReqApp::new().await;
    let (iid, _, _) = developing(&app, "In Progress");
    app.gitlab
        .relabel(iid, &["symphony/blocked"], &[], TOKEN_USER);
    let path = app.req(&format!("/{iid}/send-back"));
    let (st, _) = app
        .post(&path, json!({"to": "intent", "reason": "x"}))
        .await;
    assert_eq!(st, 400);
    let (st, _) = app.post(&path, json!({"to": "plan", "reason": ""})).await;
    assert_eq!(st, 400);
    let (st, v) = app
        .post(&path, json!({"to": "plan", "reason": "Task 拆分有遗漏"}))
        .await;
    assert_eq!(st, 200, "{v}");
    assert!(app.gitlab.has_label(iid, "doc:plan"));
    assert!(!app.gitlab.has_label(iid, "In Progress"));
    assert!(!app.gitlab.has_label(iid, "symphony/blocked"));
    let gates: Vec<String> = gate_hashes(&approvals(&app, iid).await)
        .into_iter()
        .map(|g| g.0)
        .collect();
    assert_eq!(gates, vec!["G1", "G2"]);
    assert_eq!(
        app.gitlab
            .notes_with(iid, "<!-- symphony:sent-back to=plan")
            .len(),
        1
    );
    // rust-platform sees that a person made the change (post-run check).
    let v = approvals(&app, iid).await;
    assert_eq!(v["human_actions"][0]["kind"], "sent_back");

    // Only from development.
    let (st, _) = app
        .post(&path, json!({"to": "spec", "reason": "again"}))
        .await;
    assert_eq!(st, 409);
}

#[tokio::test]
async fn cancel_closes_task_mrs_and_tasks_and_keeps_the_integration_branch() {
    let app = ReqApp::new().await;
    let (iid, _, _) = developing(&app, "In Progress");
    app.gitlab.add_note(
        iid,
        TOKEN_USER,
        "<!-- symphony:workpad -->\n<!-- symphony:integration branch=integration/1-progress -->",
    );
    app.gitlab
        .branches
        .lock()
        .unwrap()
        .insert("integration/1-progress".into());
    let open_task = app.gitlab.add_task(iid, "补充测试", false);
    let task_mr = app
        .gitlab
        .add_mr("Task 前端", "task/3-ui", "integration/1-progress", &[]);
    let final_mr = app
        .gitlab
        .add_mr("门户显示进度", "integration/1-progress", "main", &[iid]);

    let (st, v) = app
        .post(
            &app.req(&format!("/{iid}/cancel")),
            json!({"reason": "需求取消"}),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(app.gitlab.mr(task_mr).state, "closed");
    assert_eq!(app.gitlab.mr(final_mr).state, "closed");
    assert_eq!(app.gitlab.issue(open_task).state, "closed");
    assert_eq!(app.gitlab.issue(iid).state, "closed");
    assert!(app.gitlab.has_label(iid, "symphony/cancelled"));
    assert!(!app.gitlab.has_label(iid, "In Progress"));
    let note = app.gitlab.notes_with(iid, "<!-- symphony:cancelled -->");
    assert!(note[0].contains("integration/1-progress"), "{}", note[0]);
    assert!(app
        .gitlab
        .branches
        .lock()
        .unwrap()
        .contains("integration/1-progress"));

    // Deleting the branch is a separate confirmation.
    let (st, v) = app
        .call_as(
            &app.token,
            Method::DELETE,
            &app.req(&format!("/{iid}/integration-branch")),
            None,
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert!(!app
        .gitlab
        .branches
        .lock()
        .unwrap()
        .contains("integration/1-progress"));
}

#[tokio::test]
async fn merge_review_is_confirmed_by_a_maintainer_per_head() {
    let app = ReqApp::new().await;
    let (iid, _, _) = developing(&app, "Merge Review");
    let mr = app
        .gitlab
        .add_mr("门户显示进度", "integration/1-progress", "main", &[iid]);
    let head = app.gitlab.mr(mr).sha;
    let dev = app.member("dave", 30).await;
    let path = app.req(&format!("/{iid}/merge-confirm"));

    let (st, _) = app.post_as(&dev, &path, json!({"heads": [head]})).await;
    assert_eq!(st, 403);
    // The confirmation must name the current head.
    let (st, _) = app.post(&path, json!({"heads": ["deadbeef"]})).await;
    assert_eq!(st, 409);
    let (st, v) = app.post(&path, json!({"heads": [head]})).await;
    assert_eq!(st, 200, "{v}");
    assert!(app.gitlab.has_label(iid, "Merging"));
    assert!(!app.gitlab.has_label(iid, "Merge Review"));
    assert_eq!(
        approvals(&app, iid).await["merge_confirmations"],
        json!([head])
    );
}

#[tokio::test]
async fn merge_review_detail_shows_why_the_merger_stopped() {
    // Design §4.1: the Merge Review entry shows the protected paths touched.
    let app = ReqApp::new().await;
    let (iid, _, _) = developing(&app, "Merge Review");
    app.gitlab.add_note(
        iid,
        TOKEN_USER,
        "<!-- symphony:merge-check item=3 -->\n需要同步默认分支",
    );
    app.gitlab.add_note(
        iid,
        TOKEN_USER,
        "<!-- symphony:merge-check item=9 -->\n最终 MR 改动了受保护路径：\n- `AGENTS.md`",
    );
    let (_, d) = app.get(&app.req(&format!("/{iid}"))).await;
    let check = d["data"]["mergeCheck"].as_str().unwrap_or_default();
    assert!(
        check.contains("item=9") && check.contains("`AGENTS.md`"),
        "{d}"
    );
}

#[tokio::test]
async fn merge_review_can_be_sent_back_to_development() {
    let app = ReqApp::new().await;
    let (iid, _, _) = developing(&app, "Merge Review");
    let (st, v) = app
        .post(
            &app.req(&format!("/{iid}/merge-send-back")),
            json!({"reason": "AGENTS.md 改动不对"}),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert!(app.gitlab.has_label(iid, "In Progress"));
    assert_eq!(app.gitlab.notes_with(iid, "AGENTS.md 改动不对").len(), 1);
}

#[tokio::test]
async fn retry_clears_failed_and_answers_lift_blocked() {
    let app = ReqApp::new().await;
    let (iid, _, _) = developing(&app, "In Progress");
    app.gitlab
        .relabel(iid, &["symphony/failed"], &[], TOKEN_USER);
    let (st, v) = app
        .post(&app.req(&format!("/{iid}/retry")), json!({}))
        .await;
    assert_eq!(st, 200, "{v}");
    assert!(!app.gitlab.has_label(iid, "symphony/failed"));
    let (st, _) = app
        .post(&app.req(&format!("/{iid}/retry")), json!({}))
        .await;
    assert_eq!(st, 409);

    app.gitlab
        .relabel(iid, &["symphony/blocked"], &[], TOKEN_USER);
    app.gitlab
        .add_note(iid, TOKEN_USER, "需要确认：进度数据从哪个服务取？");
    let carol = app.member("carol", 30).await;
    let (st, _) = app
        .post_as(
            &carol,
            &app.req(&format!("/{iid}/answer")),
            json!({"answer": " "}),
        )
        .await;
    assert_eq!(st, 400);
    let (st, v) = app
        .post_as(
            &carol,
            &app.req(&format!("/{iid}/answer")),
            json!({"answer": "从 claims 服务取"}),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert!(!app.gitlab.has_label(iid, "symphony/blocked"));
    let note = app.gitlab.notes_with(iid, "从 claims 服务取");
    assert!(note[0].contains("@carol"), "{}", note[0]);
}

#[tokio::test]
async fn requirements_are_gitlab_only_and_member_only() {
    let app = ReqApp::new().await;
    let iid = app.gitlab.add_issue("x", INTENT, &["doc:intent-review"]);
    let hash = web_platform::auth::password::hash_password("pw123456").unwrap();
    use web_platform::repository::UserRepository;
    app.repo
        .create_user("eve", &hash, None, "user")
        .await
        .unwrap();
    let eve = req_support::login(&app.client, &app.addr, "eve", "pw123456").await;
    let (st, _) = app.get_as(&eve, &app.req(&format!("/{iid}/review"))).await;
    assert_eq!(st, 403);
}

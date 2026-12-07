//! New requirement: context, LLM conversation with project-bound read-only
//! tools, similar issues, uploads, submit with admission check, resubmit
//! after G1 change requests (design §4.1–§4.4).

mod req_support;

use reqwest::Method;
use serde_json::{json, Value};

use req_support::{ReqApp, INTENT, KEY, PROJECT, TOKEN_USER};
use web_platform::sdlc::requirement::anchor::ADMISSION_MARKER;
use web_platform::sdlc::requirement::internal::token;
use web_platform::sdlc::requirement::store;

const ARCH: &str =
    "# 架构\n\n## 1. 介绍与目标\n理赔门户。\n\n## 5. 构建块\n- 门户前端：见 [portal](portal.md)\n";

fn arch_requests(app: &ReqApp, method: &str) -> usize {
    app.gitlab
        .requests_matching(&format!(
            "{method} /api/v4/projects/team%2Fapp/repository/files/docs%2Farchitecture.md"
        ))
        .len()
}

#[tokio::test]
async fn context_caches_the_architecture_document_by_blob_id() {
    let app = ReqApp::new().await;
    app.gitlab
        .files
        .lock()
        .unwrap()
        .insert("docs/architecture.md".into(), ARCH.into());
    app.gitlab
        .files
        .lock()
        .unwrap()
        .insert("docs/portal.md".into(), "# 门户\n页面清单".into());
    app.gitlab.add_milestone("2026 Q4");

    let (st, v) = app.get(&app.req("/new/context")).await;
    assert_eq!(st, 200, "{v}");
    let d = &v["data"];
    assert_eq!(d["architecture"]["present"], true);
    assert!(
        d["architecture"]["documents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "docs/portal.md"),
        "{d}"
    );
    assert_eq!(d["milestones"][0]["title"], "2026 Q4");
    assert!(d["templates"]["feature"]
        .as_str()
        .unwrap()
        .contains("## 背景"));
    assert!(d["templates"]["bug"].as_str().unwrap().contains("## 现象"));
    assert_eq!(d["canChoosePlanTrack"], true);
    assert_eq!(arch_requests(&app, "GET"), 1);

    // Same blob: only the blob id is checked again.
    let (st, _) = app.get(&app.req("/new/context")).await;
    assert_eq!(st, 200);
    assert_eq!(arch_requests(&app, "GET"), 1);
    assert_eq!(arch_requests(&app, "HEAD"), 2);

    // Changed blob: fetched again.
    app.gitlab
        .files
        .lock()
        .unwrap()
        .insert("docs/architecture.md".into(), format!("{ARCH}\n更新"));
    app.get(&app.req("/new/context")).await;
    assert_eq!(arch_requests(&app, "GET"), 2);
}

#[tokio::test]
async fn chat_runs_project_bound_tools_and_returns_the_draft() {
    let app = ReqApp::new().await;
    app.gitlab
        .files
        .lock()
        .unwrap()
        .insert("docs/architecture.md".into(), ARCH.into());
    app.gitlab
        .files
        .lock()
        .unwrap()
        .insert("src/portal.rs".into(), "fn portal() {}".into());
    app.gitlab
        .add_issue("理赔进度查询太慢", "旧需求", &["doc:spec"]);
    app.llm.push_tool("search_issues", json!({"query": "理赔"}));
    app.llm
        .push_tool("read_file", json!({"path": "../../etc/passwd"}));
    app.llm.push_tool(
        "read_file",
        json!({"path": "src/portal.rs", "project": "other/repo"}),
    );
    app.llm.push_tool(
        "update_draft",
        json!({"kind": "feature", "title": "门户显示理赔进度", "description": INTENT}),
    );
    app.llm.push_text("草稿已更新。还有别的影响范围吗？");

    let (st, v) = app
        .post(
            &app.req("/new/chat"),
            json!({"messages": [{"role": "user", "content": "门户上要能看到理赔进度"}],
                   "draft": {"kind": "feature", "title": "", "description": ""}}),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    let d = &v["data"];
    assert_eq!(d["reply"], "草稿已更新。还有别的影响范围吗？");
    assert_eq!(d["draft"]["title"], "门户显示理赔进度");
    assert_eq!(d["draft"]["description"], INTENT);
    assert_eq!(d["draft"]["kind"], "feature");

    let reqs = app.llm.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 5);
    let first = reqs[0].to_string();
    assert!(
        first.contains("理赔门户"),
        "architecture document in the context"
    );
    assert!(
        first.contains("search_issues") && first.contains("read_file"),
        "tools offered"
    );
    let last = reqs[4]["messages"].to_string();
    assert!(
        last.contains("理赔进度查询太慢"),
        "search result returned to the LLM"
    );
    assert!(last.contains("fn portal()"), "file read from this project");
    assert!(
        last.contains("只能读取本项目仓库中的相对路径"),
        "path traversal refused: {last}"
    );
    // Tools never reach another project.
    let all = app.gitlab.requests.lock().unwrap().clone();
    assert!(
        all.iter()
            .filter(|r| r.contains("/projects/"))
            .all(|r| r.contains("team%2Fapp")),
        "{all:#?}"
    );
    assert!(!all.iter().any(|r| r.contains("etc")), "{all:#?}");
}

#[tokio::test]
async fn similar_issues_match_title_and_description() {
    let app = ReqApp::new().await;
    let a = app.gitlab.add_issue("门户显示理赔进度", "", &["doc:spec"]);
    let b = app.gitlab.add_issue("别的", "需要理赔进度的推送", &[]);
    app.gitlab.close(b);
    app.gitlab.add_issue("无关", "报表", &[]);
    let (st, v) = app.get(&app.req("/new/similar?q=理赔进度")).await;
    assert_eq!(st, 200, "{v}");
    let iids: Vec<u64> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["iid"].as_u64().unwrap())
        .collect();
    assert_eq!(iids.len(), 2, "{v}");
    assert!(iids.contains(&a) && iids.contains(&b));
}

#[tokio::test]
async fn a_long_drafted_query_still_finds_an_issue_with_the_same_title_topic() {
    // Found with a real LLM: the drafted 目标 is long, so only a small share
    // of its character pairs appear in an older issue about the same thing.
    let app = ReqApp::new().await;
    let old = app.gitlab.add_issue(
        "新增晚安曲，并让测试覆盖所有歌曲",
        "## 背景\n根目录只有 music.txt。\n## 目标\n新增 lullaby.txt，测试遍历根目录的每首歌。",
        &[],
    );
    app.gitlab.close(old);
    app.gitlab
        .add_issue("[E2E Test] Create a hello.txt file", "hello", &[]);
    let query = "歌曲集新增晚安曲 songs/goodnight.txt（中文歌词），并更新 README 清单与测试覆盖 \
        仓库中存在 UTF-8 编码的音符字符画文件 songs/goodnight.txt（晚安曲），歌词为中文，风格与现有歌曲一致，\
        具体文案实现时自由创作。README「歌曲清单」表格新增一行，列出 songs/goodnight.txt，中文名为\"晚安曲\"。\
        测试将 goodnight.txt 纳入必需歌曲集合，且其内容满足既有歌曲约束。";
    let (st, v) = app
        .get(&app.req(&format!("/new/similar?q={}", urlencoding::encode(query))))
        .await;
    assert_eq!(st, 200, "{v}");
    let iids: Vec<u64> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["iid"].as_u64().unwrap())
        .collect();
    assert_eq!(iids, vec![old], "{v}");
}

#[tokio::test]
async fn submit_checks_the_template_creates_the_issue_and_the_admission_check() {
    let app = ReqApp::new().await;
    app.gitlab
        .files
        .lock()
        .unwrap()
        .insert("docs/architecture.md".into(), ARCH.into());
    let m = app.gitlab.add_milestone("2026 Q4");
    let dup = app.gitlab.add_issue("理赔进度推送", "", &["Todo"]);
    let dep = app.gitlab.add_issue("理赔状态接口", "", &["In Progress"]);

    let (st, v) = app
        .post(&app.req(""), json!({"kind": "feature", "title": "x", "description": "## 背景\n只有背景", "track": "full"}))
        .await;
    assert_eq!(st, 400, "{v}");
    assert!(v["retMsg"].as_str().unwrap().contains("缺少章节"), "{v}");
    let (st, _) = app
        .post(&app.req(""), json!({"kind": "feature", "title": "x", "description": format!("{INTENT}\nglpat-xyz"), "track": "full"}))
        .await;
    assert_eq!(st, 400);
    let (st, _) = app
        .post(&app.req(""), json!({"kind": "feature", "title": "x", "description": INTENT, "track": "full", "milestoneId": 999}))
        .await;
    assert_eq!(st, 400, "closed or unknown milestone");

    app.llm.push_text("### 查重\n与 #1 相关但不重复。\n### 边界\n属于门户。\n### 建议里程碑\n2026 Q4\n### 风险\n无");
    let (st, v) = app
        .post(
            &app.req(""),
            json!({"kind": "feature", "title": "门户显示理赔进度", "description": INTENT, "track": "full",
                   "milestoneId": m, "assignee": "bob", "dependsOn": [dep]}),
        )
        .await;
    assert_eq!(st, 400, "unknown assignee: {v}");
    app.member("bob", 30).await;
    let (st, v) = app
        .post(
            &app.req(""),
            json!({"kind": "feature", "title": "门户显示理赔进度", "description": INTENT, "track": "full",
                   "milestoneId": m, "assignee": "bob", "dependsOn": [dep]}),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    let iid = v["data"]["iid"].as_u64().unwrap();
    let issue = app.gitlab.issue(iid);
    assert_eq!(issue.description, INTENT);
    for l in ["doc:intent-review", "track:full", "type/feature"] {
        assert!(app.gitlab.has_label(iid, l), "{l}: {:?}", issue.labels);
    }
    assert_eq!(issue.milestone_id, Some(m));
    assert_eq!(issue.assignee_ids.len(), 1);
    assert!(
        app.gitlab.issue(dep).links.contains(&iid),
        "dependency linked"
    );
    let rec = store::get(&app.pool(), app.project_id, iid)
        .unwrap()
        .unwrap();
    assert_eq!(rec.created_by, Some(app.admin_id));

    let admission = app.gitlab.notes_with(iid, ADMISSION_MARKER);
    assert_eq!(admission.len(), 1);
    assert!(admission[0].contains("属于门户"), "{}", admission[0]);
    assert!(
        admission[0].contains(&format!("#{dup}")),
        "similar issues listed: {}",
        admission[0]
    );
    let (_, r) = app.get(&app.req(&format!("/{iid}/review"))).await;
    assert!(r["data"]["admission"]
        .as_str()
        .unwrap()
        .contains("属于门户"));
    // The admission check is outside the G1 anchor.
    assert_eq!(r["data"]["content"], INTENT);
}

#[tokio::test]
async fn plan_track_is_for_g3_approvers_and_waives_g1_g2() {
    let app = ReqApp::new().await;
    let bob = app.member("bob", 30).await;
    let carol = app.member("carol", 30).await;
    let bob_id = app.user_id("bob").await;
    app.put(
        &format!("/api/projects/{}/gate-approvers", app.project_id),
        json!({"G3": [bob_id]}),
    )
    .await;
    let body = json!({"kind": "bug", "title": "导出失败",
        "description": "## 现象\n导出 500\n## 复现步骤\n1. 点导出\n## 期望结果\n下载\n## 实际结果\n500\n## 环境\nprod\n## 影响范围\n全部用户\n## 验收标准\n- [ ] 能导出\n## 不做的事\n无\n## 影响面（粗估）\n导出模块\n## 待 spec 确认的问题\n",
        "track": "plan"});
    let (_, ctx) = app.get_as(&carol, &app.req("/new/context")).await;
    assert_eq!(ctx["data"]["canChoosePlanTrack"], false);
    let (st, _) = app.post_as(&carol, &app.req(""), body.clone()).await;
    assert_eq!(st, 403);
    let (st, v) = app.post_as(&bob, &app.req(""), body).await;
    assert_eq!(st, 200, "{v}");
    let iid = v["data"]["iid"].as_u64().unwrap();
    assert!(app.gitlab.has_label(iid, "doc:plan"));
    assert!(app.gitlab.has_label(iid, "track:plan"));
    assert!(app.gitlab.has_label(iid, "type/bug"));
    assert!(app.gitlab.notes_with(iid, ADMISSION_MARKER).is_empty());
    let (_, v) = app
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
    assert_eq!(v["exempt"], json!(["G1", "G2"]));
}

#[tokio::test]
async fn the_submitter_is_shown_as_author_not_the_token_account() {
    // Found on real GitLab: every issue is written with the project token,
    // so GitLab names the token account as author.
    let app = ReqApp::new().await;
    let bob = app.member("bob", 30).await;
    let body = json!({"kind": "bug", "title": "导出失败",
        "description": "## 现象\n导出 500\n## 复现步骤\n1. 点导出\n## 期望结果\n下载\n## 实际结果\n500\n## 环境\nprod\n## 影响范围\n全部用户\n## 验收标准\n- [ ] 能导出\n## 不做的事\n无\n## 影响面（粗估）\n导出模块\n## 待 spec 确认的问题\n",
        "track": "full"});
    let (st, v) = app.post_as(&bob, &app.req(""), body).await;
    assert_eq!(st, 200, "{v}");
    let iid = v["data"]["iid"].as_u64().unwrap();
    assert_ne!(app.gitlab.issue(iid).author, "bob");
    let (_, d) = app.get(&app.req(&format!("/{iid}"))).await;
    assert_eq!(d["data"]["author"], "bob", "{d}");
    let (_, l) = app.get(&app.req("")).await;
    let row = l["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["iid"] == iid)
        .unwrap();
    assert_eq!(row["author"], "bob", "{row}");
    // Issues opened elsewhere keep their GitLab author.
    let other = app
        .gitlab
        .add_issue("别处建的", INTENT, &["doc:intent-review"]);
    let (_, d) = app.get(&app.req(&format!("/{other}"))).await;
    assert_eq!(d["data"]["author"], app.gitlab.issue(other).author.as_str());
}

#[tokio::test]
async fn resubmitting_after_change_requests_updates_the_issue_and_the_admission_check() {
    let app = ReqApp::new().await;
    let iid = app
        .gitlab
        .add_issue("门户显示理赔进度", INTENT, &["doc:intent", "type/feature"]);
    let old = app.gitlab.add_note(
        iid,
        TOKEN_USER,
        &format!("{ADMISSION_MARKER}\n旧的准入检查"),
    );
    app.gitlab.add_note(
        iid,
        TOKEN_USER,
        "<!-- symphony:changes-requested gate=G1 -->\n**G1 要求修改**\n> 补充证据",
    );

    // The conversation sees the change request.
    app.llm.push_text("请补充证据。");
    let (st, _) = app
        .post(
            &app.req("/new/chat"),
            json!({"iid": iid, "messages": [{"role": "user", "content": "怎么改？"}],
                   "draft": {"kind": "feature", "title": "门户显示理赔进度", "description": INTENT}}),
        )
        .await;
    assert_eq!(st, 200);
    assert!(app.llm.last_request().to_string().contains("补充证据"));

    let changed = INTENT.replace("每天 40 通查询电话", "每天 40 通查询电话（附客服月报）");
    app.llm.push_text("### 查重\n无重复");
    let (st, v) = app
        .post(
            &app.req(&format!("/{iid}/resubmit")),
            json!({"title": "门户显示理赔进度", "description": changed}),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(app.gitlab.issue(iid).description, changed);
    assert!(app.gitlab.has_label(iid, "doc:intent-review"));
    assert!(!app.gitlab.has_label(iid, "doc:intent"));
    let notes = app.gitlab.notes_of(iid);
    let admission: Vec<_> = notes
        .iter()
        .filter(|n| n.body.contains(ADMISSION_MARKER))
        .collect();
    assert_eq!(admission.len(), 1, "edited in place");
    assert_eq!(admission[0].id, old);
    assert!(admission[0].body.contains("无重复"));

    // Only from Intent.
    let (st, _) = app
        .post(
            &app.req(&format!("/{iid}/resubmit")),
            json!({"title": "x", "description": changed}),
        )
        .await;
    assert_eq!(st, 409);
}

#[tokio::test]
async fn attachments_are_uploaded_to_the_project() {
    let app = ReqApp::new().await;
    let resp = app
        .client
        .post(app.url(&app.req("/new/upload?filename=screen.png")))
        .bearer_auth(&app.token)
        .body(vec![0x89u8, b'P', b'N', b'G', 1, 2, 3])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let v: Value = resp.json().await.unwrap();
    assert!(
        v["data"]["markdown"]
            .as_str()
            .unwrap()
            .contains("screen.png"),
        "{v}"
    );
    assert_eq!(app.gitlab.uploads.lock().unwrap()[0].0, "screen.png");
}

#[tokio::test]
async fn admission_check_can_be_regenerated_for_g1_review() {
    let app = ReqApp::new().await;
    let iid = app
        .gitlab
        .add_issue("门户显示理赔进度", INTENT, &["doc:intent-review"]);
    app.llm.push_text("### 查重\n第一次");
    let (st, v) = app
        .post(&app.req(&format!("/{iid}/admission")), json!({}))
        .await;
    assert_eq!(st, 200, "{v}");
    app.llm.push_text("### 查重\n第二次");
    app.post(&app.req(&format!("/{iid}/admission")), json!({}))
        .await;
    let notes = app.gitlab.notes_with(iid, ADMISSION_MARKER);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains("第二次"));
}

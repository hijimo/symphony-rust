//! Issues Symphony opens itself (docs/方案/harness-runner-refactor-design.md
//! §8.3): project onboarding and the monthly architecture audit.

mod sdlc_support;

use std::time::Duration;

use chrono::{TimeZone, Utc};
use reqwest::StatusCode;
use sdlc_support::*;
use serde_json::json;
use web_platform::sdlc::symphony_issues::{
    self, audit_all, opened_by_symphony, recorded, Kind, ARCH_AUDIT_LABEL, ONBOARDING_LABEL,
};

fn with_label(app: &SdlcApp, label: &str) -> Vec<FakeIssue> {
    app.gitlab
        .issues
        .lock()
        .unwrap()
        .values()
        .filter(|i| i.labels.iter().any(|l| l == label))
        .cloned()
        .collect()
}

async fn wait_for_label(app: &SdlcApp, label: &str) -> FakeIssue {
    for _ in 0..100 {
        if let Some(i) = with_label(app, label).into_iter().next() {
            return i;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no issue with {label}");
}

/// Commit `files` to `main` of the bare repository behind the fake GitLab.
fn push_files(app: &SdlcApp, files: &[(&str, &str)]) {
    let work = app
        .dir
        .path()
        .join(format!("push-{}", uuid::Uuid::new_v4()));
    git(
        app.dir.path(),
        &[
            "clone",
            "-q",
            app.bare.to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    )
    .unwrap();
    for (p, c) in files {
        let f = work.join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, c).unwrap();
    }
    git(&work, &["add", "-A"]).unwrap();
    git(
        &work,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "docs",
        ],
    )
    .unwrap();
    git(&work, &["push", "-q", "origin", "HEAD:main"]).unwrap();
}

fn set_running(app: &SdlcApp) {
    let c = app.repo.pool().get().unwrap();
    c.execute(
        "UPDATE projects SET service_status = 'running' WHERE id = ?1",
        [app.project_id],
    )
    .unwrap();
}

#[tokio::test]
async fn creating_a_gitlab_project_opens_the_onboarding_issue() {
    let app = SdlcApp::with(Opts {
        symphony_issues: true,
        ..Default::default()
    })
    .await;
    let issue = wait_for_label(&app, ONBOARDING_LABEL).await;
    assert_eq!(issue.title, "项目接入：起草架构文档和 AGENTS.md");
    for l in [ONBOARDING_LABEL, "track:fast", "Todo"] {
        assert!(issue.labels.iter().any(|x| x == l), "{:?}", issue.labels);
    }
    let desc = issue.description.unwrap();
    assert!(desc.starts_with("<!-- symphony:onboarding -->"), "{desc}");
    // The fake repository has neither file on its default branch.
    assert!(
        desc.contains("默认分支 `main` 上没有 `AGENTS.md`"),
        "{desc}"
    );
    assert!(desc.contains("没有 `docs/architecture.md`"), "{desc}");
    assert!(desc.contains(".kiro/skills/symphony-org-project-onboarding/SKILL.md"));

    let pool = app.repo.pool();
    assert_eq!(
        recorded(&pool, app.project_id, Kind::Onboarding, "initial").unwrap(),
        Some(issue.iid)
    );
    assert!(opened_by_symphony(&pool, app.project_id, issue.iid).unwrap());
    assert!(!opened_by_symphony(&pool, app.project_id, issue.iid + 100).unwrap());

    // Asking again does not open a second one.
    let (st, v) = app
        .post(
            &format!("/api/projects/{}/onboarding-issue", app.project_id),
            json!({}),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(v["retMsg"]
        .as_str()
        .unwrap()
        .contains(&format!("#{}", issue.iid)));
    assert_eq!(with_label(&app, ONBOARDING_LABEL).len(), 1);
}

#[tokio::test]
async fn with_the_switch_off_the_owner_opens_it_by_hand() {
    let app = SdlcApp::new().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(with_label(&app, ONBOARDING_LABEL).is_empty());

    push_files(&app, &[("AGENTS.md", "rules\n")]);
    let (st, v) = app
        .post(
            &format!("/api/projects/{}/onboarding-issue", app.project_id),
            json!({}),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let iid = v["data"]["issueIid"].as_u64().unwrap();
    let desc = app.gitlab.issue(iid).description.unwrap();
    assert!(desc.contains("默认分支 `main` 上有 `AGENTS.md`"), "{desc}");
}

#[tokio::test]
async fn the_monthly_audit_needs_a_running_project_and_an_architecture_document() {
    let app = SdlcApp::new().await;
    let december = Utc.with_ymd_and_hms(2026, 12, 3, 8, 0, 0).unwrap();
    let january = Utc.with_ymd_and_hms(2027, 1, 1, 0, 30, 0).unwrap();
    let february = Utc.with_ymd_and_hms(2027, 2, 1, 0, 30, 0).unwrap();

    // Not running: nothing.
    push_files(&app, &[("docs/architecture.md", "# app\n")]);
    audit_all(&app.state, december).await;
    assert!(with_label(&app, ARCH_AUDIT_LABEL).is_empty());

    set_running(&app);
    audit_all(&app.state, december).await;
    let audits = with_label(&app, ARCH_AUDIT_LABEL);
    assert_eq!(audits.len(), 1);
    let audit = &audits[0];
    assert_eq!(audit.title, "架构巡检：2026-12");
    for l in [ARCH_AUDIT_LABEL, "track:fast", "Todo"] {
        assert!(audit.labels.iter().any(|x| x == l), "{:?}", audit.labels);
    }
    assert!(audit
        .description
        .as_deref()
        .unwrap()
        .starts_with("<!-- symphony:arch-audit period=2026-12 -->"));
    // Once a month.
    audit_all(&app.state, december).await;
    assert_eq!(with_label(&app, ARCH_AUDIT_LABEL).len(), 1);
    // December's audit is still open in January: no second one.
    audit_all(&app.state, january).await;
    assert_eq!(with_label(&app, ARCH_AUDIT_LABEL).len(), 1);
    // Closed: February gets its own.
    app.gitlab
        .issues
        .lock()
        .unwrap()
        .get_mut(&audit.iid)
        .unwrap()
        .state = "closed".into();
    audit_all(&app.state, february).await;
    let open: Vec<_> = with_label(&app, ARCH_AUDIT_LABEL)
        .into_iter()
        .filter(|i| i.state == "opened")
        .collect();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].title, "架构巡检：2027-02");
}

#[tokio::test]
async fn no_audit_while_onboarding_is_open_or_without_the_document() {
    let app = SdlcApp::new().await;
    set_running(&app);
    let now = Utc.with_ymd_and_hms(2026, 12, 3, 8, 0, 0).unwrap();
    // No architecture document yet.
    audit_all(&app.state, now).await;
    assert!(with_label(&app, ARCH_AUDIT_LABEL).is_empty());

    push_files(&app, &[("docs/architecture.md", "# app\n")]);
    let project =
        web_platform::repository::ProjectRepository::get_project(&app.repo, app.project_id)
            .await
            .unwrap()
            .unwrap();
    let onboarding = symphony_issues::open_onboarding_issue(&app.state, &project)
        .await
        .unwrap()
        .unwrap();
    audit_all(&app.state, now).await;
    assert!(with_label(&app, ARCH_AUDIT_LABEL).is_empty());

    app.gitlab
        .issues
        .lock()
        .unwrap()
        .get_mut(&onboarding)
        .unwrap()
        .state = "closed".into();
    audit_all(&app.state, now).await;
    assert_eq!(with_label(&app, ARCH_AUDIT_LABEL).len(), 1);
}

#[tokio::test]
async fn other_platforms_get_no_onboarding_issue() {
    let app = SdlcApp::with(Opts {
        symphony_issues: true,
        ..Default::default()
    })
    .await;
    let (st, v) = app
        .post(
            "/api/projects",
            json!({"git_url": "https://github.com/owner/elsewhere"}),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let id = v["data"]["id"].as_i64().unwrap();
    let (st, _) = app
        .post(&format!("/api/projects/{id}/onboarding-issue"), json!({}))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(recorded(&app.repo.pool(), id, Kind::Onboarding, "initial")
        .unwrap()
        .is_none());
}

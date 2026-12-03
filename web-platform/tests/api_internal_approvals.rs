//! Internal approvals API for rust-platform (design §3.4, appendix D.2).

mod req_support;

use reqwest::Method;
use serde_json::json;

use req_support::{ReqApp, KEY, PROJECT};
use web_platform::sdlc::requirement::internal::token;
use web_platform::sdlc::requirement::store::{self, NewApproval, NewRequirement};
use web_platform::sdlc::requirement::{Gate, Kind, Track};

fn approve(app: &ReqApp, iid: u64, gate: Gate, hash: &str) {
    store::record_approval(
        &app.pool(),
        &NewApproval {
            project_id: app.project_id,
            issue_iid: iid,
            gate,
            content_hash: hash,
            snapshot_note_id: Some(1),
            approved_by: Some(app.admin_id),
            approver_name: "admin",
        },
    )
    .unwrap();
}

fn path(iid: u64) -> String {
    format!(
        "/internal/v1/approvals?project={}&iid={iid}",
        urlencoding::encode(PROJECT)
    )
}

#[tokio::test]
async fn approvals_need_the_project_token() {
    let app = ReqApp::new().await;
    let (st, _) = app.internal(Method::GET, &path(5), None, None).await;
    assert_eq!(st, 401);
    let (st, _) = app
        .internal(Method::GET, &path(5), Some("wrong"), None)
        .await;
    assert_eq!(st, 401);
    // Another project's token does not open this project.
    let other = token(&KEY, app.project_id + 1);
    let (st, _) = app
        .internal(Method::GET, &path(5), Some(&other), None)
        .await;
    assert_eq!(st, 401);
    let (st, _) = app
        .internal(
            Method::GET,
            "/internal/v1/approvals?project=other%2Frepo&iid=5",
            Some(&token(&KEY, app.project_id)),
            None,
        )
        .await;
    assert_eq!(st, 401);
    // JWTs are not internal tokens.
    let (st, _) = app
        .internal(Method::GET, &path(5), Some(&app.token), None)
        .await;
    assert_eq!(st, 401);
}

#[tokio::test]
async fn approvals_list_valid_gates_approvers_and_confirmations() {
    let app = ReqApp::new().await;
    let bearer = token(&KEY, app.project_id);

    // No records yet: full track, nothing approved.
    let (st, v) = app
        .internal(Method::GET, &path(5), Some(&bearer), None)
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["track"], "full");
    assert_eq!(v["exempt"], json!([]));
    assert_eq!(v["gates"], json!([]));
    assert_eq!(v["approvers"], json!({}));

    approve(&app, 5, Gate::G1, "sha256:old");
    approve(&app, 5, Gate::G1, "sha256:g1");
    approve(&app, 5, Gate::G2, "sha256:g2");
    store::add_merge_confirmation(&app.pool(), app.project_id, 5, "abc123", None, "admin").unwrap();
    let bob = app.member("bob", 30).await;
    let _ = bob;
    let bob_id = app.user_id("bob").await;
    let (st, _) = app
        .put(
            &format!("/api/projects/{}/gate-approvers", app.project_id),
            json!({"G3": [bob_id]}),
        )
        .await;
    assert_eq!(st, 200);

    let (_, v) = app
        .internal(Method::GET, &path(5), Some(&bearer), None)
        .await;
    let gates: Vec<(String, String)> = v["gates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["gate"].as_str().unwrap().into(),
                g["content_hash"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(
        gates,
        vec![
            ("G1".into(), "sha256:g1".into()),
            ("G2".into(), "sha256:g2".into())
        ]
    );
    assert_eq!(v["gates"][0]["approved_by"], "admin");
    assert!(v["gates"][0]["approved_at"]
        .as_str()
        .unwrap()
        .ends_with('Z'));
    assert_eq!(v["approvers"], json!({"G3": ["bob"]}));
    assert_eq!(v["merge_confirmations"], json!(["abc123"]));
}

#[tokio::test]
async fn tracks_waive_gates() {
    let app = ReqApp::new().await;
    let bearer = token(&KEY, app.project_id);
    store::insert(
        &app.pool(),
        &NewRequirement {
            project_id: app.project_id,
            issue_iid: 7,
            track: Track::Plan,
            kind: Kind::Feature,
            created_by: None,
            signal_id: None,
        },
    )
    .unwrap();
    let (_, v) = app
        .internal(Method::GET, &path(7), Some(&bearer), None)
        .await;
    assert_eq!(v["track"], "plan");
    assert_eq!(v["exempt"], json!(["G1", "G2"]));

    // Issues Symphony opened itself are fast (decision 53).
    app.pool()
        .get()
        .unwrap()
        .execute(
            "INSERT INTO symphony_issues (project_id, kind, period, issue_iid) VALUES (?1, 'onboarding', 'initial', 9)",
            [app.project_id],
        )
        .unwrap();
    let (_, v) = app
        .internal(Method::GET, &path(9), Some(&bearer), None)
        .await;
    assert_eq!(v["track"], "fast");
    assert_eq!(v["exempt"], json!(["G1", "G2", "G3"]));
}

#[tokio::test]
async fn invalidation_ends_the_gate_and_its_downstream() {
    let app = ReqApp::new().await;
    let bearer = token(&KEY, app.project_id);
    approve(&app, 5, Gate::G1, "sha256:g1");
    approve(&app, 5, Gate::G2, "sha256:g2");
    approve(&app, 5, Gate::G3, "sha256:g3");

    let body = json!({"project": PROJECT, "iid": 5, "from_gate": "G2", "reason": "spec changed"});
    let (st, _) = app
        .internal(
            Method::POST,
            "/internal/v1/approvals/invalidate",
            Some("bad"),
            Some(body.clone()),
        )
        .await;
    assert_eq!(st, 401);
    let (st, v) = app
        .internal(
            Method::POST,
            "/internal/v1/approvals/invalidate",
            Some(&bearer),
            Some(body),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    let (_, v) = app
        .internal(Method::GET, &path(5), Some(&bearer), None)
        .await;
    assert_eq!(v["gates"].as_array().unwrap().len(), 1);
    assert_eq!(v["gates"][0]["gate"], "G1");
    let events = store::events(&app.pool(), app.project_id, 5).unwrap();
    assert_eq!(events.last().unwrap().kind, "invalidated");
    assert_eq!(
        events.last().unwrap().detail.as_deref(),
        Some("spec changed")
    );

    let (st, _) = app
        .internal(
            Method::POST,
            "/internal/v1/approvals/invalidate",
            Some(&bearer),
            Some(json!({"project": PROJECT, "iid": 5, "from_gate": "G9", "reason": "x"})),
        )
        .await;
    assert_eq!(st, 400);
}

#[path = "common/mod.rs"]
mod common;

/// rust-platform gets the URL and its own token (design §3.4).
#[tokio::test]
async fn spawned_gitlab_worker_gets_the_internal_api() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let bin_dir = tempfile::TempDir::new().unwrap();
    let env_out = bin_dir.path().join("env.txt");
    let script_path = bin_dir.path().join("fake-symphony.sh");
    {
        let mut script = std::fs::File::create(&script_path).unwrap();
        writeln!(
            script,
            "#!/bin/sh\n/usr/bin/env > '{0}.tmp' && mv '{0}.tmp' '{0}'\nsleep 5\n",
            env_out.display(),
        )
        .unwrap();
    }
    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();

    let app = common::TestApp::new_with_symphony_bin(script_path.to_str().unwrap()).await;
    let body = app
        .create_test_project("https://gitlab.com/owner/internal-api", &app.admin_token)
        .await;
    let project_id = app.get_project_id(&body);
    let resp = app
        .post(
            &format!("/api/projects/{project_id}/start"),
            &json!({}),
            Some(&app.admin_token),
        )
        .await;
    assert_eq!(resp.status(), 200, "{:?}", resp.text().await);
    for _ in 0..200 {
        if env_out.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let dump = std::fs::read_to_string(&env_out).unwrap();
    let expected = format!("SYMPHONY_INTERNAL_TOKEN={}", token(&KEY, project_id));
    assert!(dump.lines().any(|l| l == expected), "{dump}");
    assert!(
        dump.lines()
            .any(|l| l.starts_with("SYMPHONY_WEB_URL=http://127.0.0.1:")),
        "{dump}"
    );
    let _ = app
        .post(
            &format!("/api/projects/{project_id}/stop"),
            &json!({}),
            Some(&app.admin_token),
        )
        .await;
}

//! Harness settings of a project: MCP servers, verification command,
//! protected paths, command limit, Developer harness token (design §5.1,
//! §6.1, §6.2, appendix D.4).

mod req_support;

use serde_json::json;

use req_support::{ReqApp, KEY};
use web_platform::sdlc::requirement::settings;

fn path(app: &ReqApp) -> String {
    format!("/api/projects/{}/harness-settings", app.project_id)
}

#[tokio::test]
async fn settings_are_validated_and_rendered_into_the_workflow() {
    let app = ReqApp::new().await;
    let (st, v) = app.get(&path(&app)).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["data"]["mcpServers"], json!([]));
    assert_eq!(v["data"]["hasHarnessToken"], false);
    assert_eq!(v["data"]["sameIdentity"], true);

    let carol = app.member("carol", 30).await;
    let (st, _) = app
        .call_as(
            &carol,
            reqwest::Method::PUT,
            &path(&app),
            Some(json!({"verifyCommand": "make test"})),
        )
        .await;
    assert_eq!(st, 403);
    let (st, _) = app
        .put(&path(&app), json!({"mcpServers": [{"command": "x"}]}))
        .await;
    assert_eq!(st, 400);
    let (st, _) = app
        .put(&path(&app), json!({"maxToolRuntimeMs": 1000}))
        .await;
    assert_eq!(st, 400);
    let (st, _) = app.put(&path(&app), json!({"verifyCommand": "a\nb"})).await;
    assert_eq!(st, 400);

    let (st, v) = app
        .put(
            &path(&app),
            json!({"mcpServers": [{"name": "docs", "command": "docs-mcp", "args": ["--ro"], "env": []}],
                   "verifyCommand": "make verify", "protectedPaths": ["scripts/verify.sh", " ", "scripts/verify.sh"],
                   "maxToolRuntimeMs": 7200000}),
        )
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["data"]["protectedPaths"], json!(["scripts/verify.sh"]));

    let (st, w) = app
        .get(&format!("/api/projects/{}/workflow", app.project_id))
        .await;
    assert_eq!(st, 200, "{w}");
    let content = w["data"]["content"].as_str().unwrap();
    let fm = content
        .strip_prefix("---\n")
        .unwrap()
        .split("\n---\n")
        .next()
        .unwrap();
    let y: serde_yaml::Value = serde_yaml::from_str(fm).unwrap();
    assert_eq!(y["agent"]["mcp_servers"][0]["name"], "docs");
    assert_eq!(y["agent"]["max_tool_runtime_ms"], 7_200_000);
    assert_eq!(y["verify"]["command"], "make verify");
    assert_eq!(y["gate"]["protected_paths"][0], "scripts/verify.sh");
    // The project's fast-track whitelist (default `hotfix, docs-only`).
    assert_eq!(y["gate"]["fast_labels"][0], "hotfix");
}

#[tokio::test]
async fn the_harness_token_must_belong_to_a_developer() {
    let app = ReqApp::new().await;
    app.gitlab.add_member("maint-bot", 40);
    app.gitlab.add_member("dev-bot", 30);
    app.gitlab.add_member("guest-bot", 20);
    for (t, u) in [
        ("maint-token", "maint-bot"),
        ("dev-token", "dev-bot"),
        ("guest-token", "guest-bot"),
    ] {
        app.gitlab.tokens.lock().unwrap().insert(t.into(), u.into());
    }
    for bad in ["maint-token", "guest-token", "unknown-token"] {
        let (st, v) = app.put(&path(&app), json!({"harnessToken": bad})).await;
        assert_eq!(st, 400, "{bad}: {v}");
    }
    let (st, v) = app
        .put(&path(&app), json!({"harnessToken": "dev-token"}))
        .await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["data"]["harnessUser"], "dev-bot");
    assert_eq!(v["data"]["hasHarnessToken"], true);
    assert_eq!(v["data"]["sameIdentity"], false);
    assert!(!v.to_string().contains("dev-token"));
    // Stored encrypted.
    let raw: String = app
        .pool()
        .get()
        .unwrap()
        .query_row(
            "SELECT harness_token FROM project_harness_settings WHERE project_id = ?1",
            [app.project_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_ne!(raw, "dev-token");
    assert_eq!(
        settings::harness_token(&app.pool(), &KEY, app.project_id).unwrap(),
        Some(("dev-token".to_string(), "dev-bot".to_string()))
    );
    // Other settings keep the token; an empty token removes it.
    app.put(&path(&app), json!({"verifyCommand": "make"})).await;
    assert!(settings::harness_token(&app.pool(), &KEY, app.project_id)
        .unwrap()
        .is_some());
    let (_, v) = app.put(&path(&app), json!({"harnessToken": ""})).await;
    assert_eq!(v["data"]["hasHarnessToken"], false);
}

#[path = "common/mod.rs"]
mod common;

#[tokio::test]
async fn spawned_worker_gets_the_harness_token_and_its_account() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let bin_dir = tempfile::TempDir::new().unwrap();
    let env_out = bin_dir.path().join("env.txt");
    let script_path = bin_dir.path().join("fake-symphony.sh");
    {
        let mut script = std::fs::File::create(&script_path).unwrap();
        // The workflow is copied before the environment appears, so the
        // test may read both once `env.txt` exists.
        writeln!(
            script,
            "#!/bin/sh\ncp WORKFLOW.md '{0}.workflow'\n/usr/bin/env > '{0}.tmp' && mv '{0}.tmp' '{0}'\nsleep 5\n",
            env_out.display(),
        )
        .unwrap();
    }
    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();

    let app = common::TestApp::new_with_symphony_bin(script_path.to_str().unwrap()).await;
    let body = app
        .create_test_project("https://gitlab.com/owner/harness", &app.admin_token)
        .await;
    let project_id = app.get_project_id(&body);
    let pool = app.repo.pool();
    settings::store_token(
        &pool,
        &[0x42u8; 32],
        project_id,
        Some(("dev-token", "dev-bot")),
    )
    .unwrap();
    pool.get()
        .unwrap()
        .execute(
            "UPDATE project_harness_settings SET verify_command = 'make verify' WHERE project_id = ?1",
            [project_id],
        )
        .unwrap();
    let resp = app
        .post(
            &format!("/api/projects/{project_id}/start"),
            &json!({}),
            Some(&app.admin_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    for _ in 0..200 {
        if env_out.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let dump = std::fs::read_to_string(&env_out).unwrap();
    assert!(
        dump.lines()
            .any(|l| l == "SYMPHONY_HARNESS_TOKEN=dev-token"),
        "{dump}"
    );
    assert!(
        dump.lines().any(|l| l == "SYMPHONY_HARNESS_USER=dev-bot"),
        "{dump}"
    );
    let workflow = std::fs::read_to_string(format!("{}.workflow", env_out.display())).unwrap();
    assert!(
        workflow.contains("verify:\n  command: \"make verify\""),
        "{workflow}"
    );
    let _ = app
        .post(
            &format!("/api/projects/{project_id}/stop"),
            &json!({}),
            Some(&app.admin_token),
        )
        .await;
}

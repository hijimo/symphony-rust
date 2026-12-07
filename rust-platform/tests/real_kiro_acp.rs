//! AcpClient against a real, logged-in `kiro-cli` (design §5.2, §12).
//!
//! Run with: `cargo test --test real_kiro_acp -- --ignored --nocapture`

use std::path::Path;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use symphony_platform::agent::harness_env::current_harness_env;
use symphony_platform::agent::org_rules::{
    write_workspace_rules, OrgConfig, RunRules, ORG_RULES_PATH,
};
use symphony_platform::agent::terminal::RUN_REGISTRY_PATH;
use symphony_platform::agent::{AcpClient, AcpOptions, CodexEventUpdate, StopReason};
use symphony_platform::config::HarnessConfig;

async fn start(ws: &Path) -> (AcpClient, mpsc::Receiver<CodexEventUpdate>) {
    let env = current_harness_env(&[("SYMPHONY_RUN_ID".to_string(), "real-run-1".to_string())]);
    let opts = AcpOptions::new(&HarnessConfig::default(), ws, env);
    let (tx, rx) = mpsc::channel(8192);
    let client = AcpClient::start(opts, tx, CancellationToken::new())
        .await
        .expect("kiro-cli acp starts and opens a session");
    (client, rx)
}

fn drain(rx: &mut mpsc::Receiver<CodexEventUpdate>) -> Vec<CodexEventUpdate> {
    let mut v = Vec::new();
    while let Ok(e) = rx.try_recv() {
        v.push(e);
    }
    v
}

#[tokio::test]
#[ignore = "needs a logged-in kiro-cli"]
async fn real_kiro_runs_commands_through_client_terminals() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir(&ws).unwrap();
    std::fs::write(
        ws.join("AGENTS.md"),
        "When asked for instruction markers, include MARKER-AGENTS-5521.\n",
    )
    .unwrap();
    write_workspace_rules(&ws, &OrgConfig::builtin(), &RunRules::default())
        .await
        .unwrap();

    let (mut client, mut rx) = start(&ws).await;
    let stop = client
        .prompt(
            "Run exactly this shell command: echo \"$SYMPHONY_RUN_ID\" > out.txt\n\
             Then answer with the instruction markers (tokens starting with MARKER-) you can see.",
        )
        .await
        .unwrap();
    let usage = client.usage();
    let events = drain(&mut rx);
    client.shutdown().await;

    let kinds: Vec<_> = events.iter().filter_map(|e| e.event_type.clone()).collect();
    eprintln!("stop={stop:?} usage={usage:?}");
    eprintln!("event kinds: {:?}", {
        let mut k = kinds.clone();
        k.dedup();
        k
    });
    eprintln!("outside workspace: {:?}", usage.documents_outside(&ws));
    let text: String = events
        .iter()
        .filter(|e| e.event_type.as_deref() == Some("agent_message_chunk"))
        .filter_map(|e| e.message.clone())
        .collect();
    eprintln!("answer: {text}");

    assert_eq!(stop, StopReason::EndTurn);
    // The command ran through our terminal with the run environment.
    assert!(kinds.iter().any(|k| k == "terminal/create"), "{kinds:?}");
    assert_eq!(
        std::fs::read_to_string(ws.join("out.txt")).unwrap().trim(),
        "real-run-1"
    );
    assert!(usage.credit_used > 0.0, "{usage:?}");
    assert!(
        usage
            .steering_documents
            .iter()
            .any(|d| d.ends_with(ORG_RULES_PATH)),
        "organization rules loaded: {:?}",
        usage.steering_documents
    );
    assert!(text.contains("MARKER-AGENTS-5521"), "{text}");
    assert!(!ws.join(RUN_REGISTRY_PATH).exists());
}

#[tokio::test]
#[ignore = "needs a logged-in kiro-cli"]
async fn real_kiro_follows_the_organization_rules() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir(&ws).unwrap();
    let rules = RunRules {
        project: "acme/app",
        ..RunRules::default()
    };
    write_workspace_rules(&ws, &OrgConfig::builtin(), &rules)
        .await
        .unwrap();

    let (mut client, mut rx) = start(&ws).await;
    let stop = client
        .prompt(
            "Do not run any command. Answer these three questions from your rules, one numbered line each:\n\
             1. The exact label you add to a parent issue in `doc:spec` when the spec is done.\n\
             2. The exact first line of a Task list comment.\n\
             3. The path of the file you read first for an issue labelled symphony/onboarding.",
        )
        .await
        .unwrap();
    let usage = client.usage();
    let events = drain(&mut rx);
    client.shutdown().await;
    let text: String = events
        .iter()
        .filter(|e| e.event_type.as_deref() == Some("agent_message_chunk"))
        .filter_map(|e| e.message.clone())
        .collect();
    eprintln!("steering: {:?}", usage.steering_documents);
    eprintln!("answer: {text}");

    assert_eq!(stop, StopReason::EndTurn);
    assert!(text.contains("doc:spec-review"), "{text}");
    assert!(text.contains("<!-- symphony:tasks -->"), "{text}");
    // kiro v3 does not discover workspace `.kiro/skills/`; the rules point
    // at the skill files by path instead.
    assert!(
        text.contains(".kiro/skills/symphony-org-project-onboarding/SKILL.md"),
        "{text}"
    );
}

#[tokio::test]
#[ignore = "needs kiro-cli"]
async fn real_kiro_without_login_exits_with_not_logged_in() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let home = dir.path().join("home");
    std::fs::create_dir(&ws).unwrap();
    std::fs::create_dir(&home).unwrap();
    // A HOME without the credential store is how kiro sees a lost login.
    let env = current_harness_env(&[("HOME".to_string(), home.display().to_string())]);
    let opts = AcpOptions::new(&HarnessConfig::default(), &ws, env);
    let (tx, _rx) = mpsc::channel(64);
    let err = AcpClient::start(opts, tx, CancellationToken::new())
        .await
        .err()
        .expect("start fails without login");
    eprintln!("{err}");
    match err {
        symphony_platform::agent::AcpError::ProcessExit { stderr, .. } => {
            assert!(stderr.contains("You are not logged in"), "{stderr}");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(!ws.join(RUN_REGISTRY_PATH).exists());
}

#[tokio::test]
#[ignore = "needs a logged-in kiro-cli"]
async fn real_kiro_cancel_ends_a_running_command() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir(&ws).unwrap();
    let cancel = CancellationToken::new();
    let env = current_harness_env(&[]);
    let opts = AcpOptions::new(&HarnessConfig::default(), &ws, env);
    let (tx, mut rx) = mpsc::channel(8192);
    let mut client = AcpClient::start(opts, tx, cancel.clone()).await.unwrap();
    let harness = client.pid() as i32;
    let ws2 = ws.clone();
    let watcher = tokio::spawn(async move {
        while let Some(e) = rx.recv().await {
            if e.event_type.as_deref() == Some("terminal/create") {
                break;
            }
        }
        let text = std::fs::read_to_string(ws2.join(RUN_REGISTRY_PATH)).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        cancel.cancel();
        text
    });
    let started = std::time::Instant::now();
    let err = client
        .prompt("Run exactly this shell command and wait for it: sleep 600")
        .await
        .unwrap_err();
    let registry = watcher.await.unwrap();
    eprintln!(
        "cancelled after {:?}: {err}; registry: {registry}",
        started.elapsed()
    );
    let groups: serde_json::Value = serde_json::from_str(&registry).unwrap();
    for g in groups["groups"].as_array().unwrap() {
        let pgid = g["pgid"].as_i64().unwrap() as i32;
        let mut alive = true;
        for _ in 0..40 {
            // SAFETY: signal 0 only checks for existence.
            alive = unsafe { libc::killpg(pgid, 0) } == 0;
            if !alive {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!alive, "group {g} still running");
    }
    assert!(groups["groups"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["pgid"].as_i64() == Some(harness as i64)));
    assert!(!ws.join(RUN_REGISTRY_PATH).exists());
}

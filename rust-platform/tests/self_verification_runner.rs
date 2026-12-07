//! Runner-level contract tests for self-verification (docs/方案/self-verification-and-agents-md.md).
//!
//! The fake ACP agent (`tests/fixtures/fake_acp_server.py`) records what
//! Symphony sends (prompt, environment, working directory), finishes a
//! subagent session before the main one, asks for a permission, and runs the
//! test's "agent work" script through a client terminal before ending the turn.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use symphony_platform::agent::org_rules::ORG_RULES_PATH;
use symphony_platform::agent::{AgentIssue, AgentRunner, IssueStateRefresher};
use symphony_platform::config::repos::{CheckoutMode, RepoMode, RepoRole, RepoSpec};
use symphony_platform::config::service_config::{HarnessConfig, HooksConfig, ServiceConfig};
use symphony_platform::config::{ConfigHolder, EffectiveConfig};
use symphony_platform::prompt::PromptEngine;
use symphony_platform::workspace::WorkspaceManager;

const FAKE_SERVER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/fake_acp_server.py"
);

/// Script of the fake agent: `work` is a shell script run through a client
/// terminal (in the workspace, with the run's environment).
fn agent_script(work: &Path) -> Value {
    json!({
        "record_env": ["SYMPHONY_RUN_ID", "SYMPHONY_E2E_ENV_FILE"],
        "prompt": [
            // A subagent finishing first must not end the main session's run.
            {"update": {"sessionUpdate": "session_info_update",
                        "_meta": {"kiro": {"kind": "turn_end", "stopReason": "end_turn"}}},
             "session": "sess_subagent"},
            {"request": "session/request_permission", "params": {
                "toolCall": {"toolCallId": "t1"},
                "options": [
                    {"optionId": "allow_always", "name": "Always", "kind": "allow_always"},
                    {"optionId": "allow_once", "name": "Yes", "kind": "allow_once"}
                ]}},
            {"request": "terminal/create",
             "params": {"command": format!("sh '{}'", work.display())}, "save": "work"},
            {"request": "terminal/wait_for_exit", "params": {"terminalId": "$work.terminalId"}},
            {"stop": "end_turn"}
        ]
    })
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn make_remote(host: &Path, slug: &str, branch: &str, agents: Option<&str>) {
    let bare = host.join(format!("{slug}.git"));
    std::fs::create_dir_all(&bare).unwrap();
    git(
        &bare,
        &[
            "init",
            "--bare",
            "-q",
            &format!("--initial-branch={branch}"),
        ],
    );
    let seed = host.join(format!("seed-{}", slug.replace('/', "-")));
    std::fs::create_dir_all(&seed).unwrap();
    git(
        &seed,
        &["init", "-q", &format!("--initial-branch={branch}")],
    );
    if let Some(a) = agents {
        std::fs::write(seed.join("AGENTS.md"), a).unwrap();
    }
    std::fs::write(seed.join("package.json"), "{}").unwrap();
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-qm", "init"]);
    git(
        &seed,
        &[
            "push",
            "-q",
            bare.to_str().unwrap(),
            &format!("HEAD:refs/heads/{branch}"),
        ],
    );
}

/// Workpad / label fake.
#[derive(Default)]
struct Fake {
    state_after: Mutex<String>,
    workpad: Mutex<String>,
    labels_added: Mutex<Vec<String>>,
    labels_removed: Mutex<Vec<String>>,
}

#[async_trait]
impl IssueStateRefresher for Fake {
    async fn refresh_issue_state(&self, id: &str) -> Result<Option<AgentIssue>, String> {
        Ok(Some(issue(id, &self.state_after.lock().unwrap(), None)))
    }
    fn is_terminal_state(&self, _s: &str) -> bool {
        false
    }
    fn is_active_state(&self, s: &str) -> bool {
        matches!(s, "Todo" | "In Progress" | "Rework" | "Merging")
    }
    fn supports_workpad(&self) -> bool {
        true
    }
    async fn fetch_workpad(&self, _id: &str) -> Result<Option<(u64, String)>, String> {
        Ok(Some((1, self.workpad.lock().unwrap().clone())))
    }
    async fn update_workpad(&self, _c: u64, body: &str) -> Result<(), String> {
        *self.workpad.lock().unwrap() = body.to_string();
        Ok(())
    }
    async fn add_labels(&self, _id: &str, labels: &[String]) -> Result<(), String> {
        self.labels_added
            .lock()
            .unwrap()
            .extend(labels.iter().cloned());
        Ok(())
    }
    async fn remove_labels(&self, _id: &str, labels: &[String]) -> Result<(), String> {
        self.labels_removed
            .lock()
            .unwrap()
            .extend(labels.iter().cloned());
        Ok(())
    }
}

fn issue(id: &str, state: &str, description: Option<&str>) -> AgentIssue {
    AgentIssue {
        id: id.to_string(),
        identifier: format!("#{id}"),
        title: "T".into(),
        description: description.map(str::to_string),
        priority: None,
        state: state.into(),
        labels: vec![],
        url: None,
        branch_name: None,
        blocked_by: vec![],
        created_at: None,
        updated_at: None,
    }
}

struct Env {
    tmp: TempDir,
    root: PathBuf,
    host: PathBuf,
    record: PathBuf,
}

fn env() -> Env {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    let host = tmp.path().join("host");
    Env {
        record: tmp.path().join("record.jsonl"),
        root,
        host,
        tmp,
    }
}

const DEFAULT_TEMPLATE: &str =
    "PROMPT {{ issue.identifier }} run={{ run_id }} layout={{ workspace_layout }}";

fn runner(e: &Env, service: ServiceConfig, before_done: &str) -> AgentRunner {
    runner_with_template(e, service, before_done, DEFAULT_TEMPLATE)
}

fn runner_with_template(
    e: &Env,
    service: ServiceConfig,
    before_done: &str,
    template: &str,
) -> AgentRunner {
    let work = e.tmp.path().join("agent-work.sh");
    std::fs::write(&work, before_done).unwrap();
    let script = e.tmp.path().join("agent-script.json");
    std::fs::write(&script, agent_script(&work).to_string()).unwrap();
    let service = ServiceConfig {
        workspace_root: e.root.clone(),
        harness: HarnessConfig {
            command: format!(
                "FAKE_ACP_SCRIPT='{}' FAKE_ACP_RECORD='{}' python3 '{FAKE_SERVER}'",
                script.display(),
                e.record.display(),
            ),
            handshake_timeout_ms: 20_000,
            ..HarnessConfig::default()
        },
        ..service
    };
    let holder = Arc::new(ConfigHolder::new(
        EffectiveConfig {
            service,
            prompt_template: template.to_string(),
            loaded_at: Utc::now(),
        },
        e.root.join("WORKFLOW.md"),
    ));
    let engine = Arc::new(PromptEngine::compile(template).unwrap());
    let (tx, mut rx) = tokio::sync::mpsc::channel(256);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    AgentRunner::new(
        Arc::new(WorkspaceManager::new(
            e.root.clone(),
            HooksConfig::default(),
        )),
        holder,
        engine,
        tx,
        CancellationToken::new(),
    )
}

/// What the fake agent saw: `prompt`, `env`, `cwd`, and the client's
/// replies to `session/request_permission` and the work terminal.
fn record(e: &Env) -> Value {
    let lines: Vec<Value> = std::fs::read_to_string(&e.record)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let find = |kind: &str, method: Option<&str>| {
        lines
            .iter()
            .find(|r| r["kind"] == kind && method.is_none_or(|m| r["msg"]["method"] == m))
            .map(|r| r["msg"].clone())
            .unwrap_or(Value::Null)
    };
    json!({
        "prompt": find("in", Some("session/prompt"))["params"]["prompt"][0]["text"],
        "env": find("env", None),
        "cwd": find("cwd", None),
        "permission_reply": find("reply", Some("session/request_permission"))["reply"],
        "work_exit": find("reply", Some("terminal/wait_for_exit"))["reply"]["result"],
    })
}

fn set_gitlab_env(host: &Path) {
    // checkout_context() reads GITLAB_HOST; a file:// host stands in for GitLab.
    std::env::set_var("GITLAB_HOST", format!("file://{}", host.display()));
    std::env::remove_var("GITLAB_TOKEN");
}

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn multi_repo_run_injects_agents_md_ignores_subagent_completion_and_labels_blocked() {
    let _g = ENV_LOCK.lock().await;
    let e = env();
    set_gitlab_env(&e.host);
    make_remote(&e.host, "g/fe", "dev", Some("FE-ORIGIN-RULES\n"));
    make_remote(&e.host, "g/ro", "main", Some("RO-RULES-NOT-INJECTED\n"));
    let specs = vec![
        RepoSpec {
            alias: "fe".into(),
            slug: "g/fe".into(),
            role: RepoRole::Primary,
            mode: RepoMode::Write,
            default_branch: "dev".into(),
            checkout: CheckoutMode::Partial,
            merge_after: vec![],
        },
        RepoSpec {
            alias: "ro".into(),
            slug: "g/ro".into(),
            role: RepoRole::Secondary,
            mode: RepoMode::Read,
            default_branch: "main".into(),
            checkout: CheckoutMode::Partial,
            merge_after: vec![],
        },
    ];
    // The agent writes a blocked marker for *this* run (run id from env).
    let marker_cmd = "true";
    let r = runner(
        &e,
        ServiceConfig {
            workspace_repos: specs,
            ..ServiceConfig::default()
        },
        marker_cmd,
    );
    let fake = Arc::new(Fake::default());
    *fake.state_after.lock().unwrap() = "Human Review".into();
    *fake.workpad.lock().unwrap() =
        "## Codex Workpad\n<!-- symphony:blocked run=old-run reason=validation heads=fe:aaaaaaaaaaaa -->\n".into();
    let desc = "## E2E\n- 环境变量: E2E_TOKEN=tok-123\n";
    r.run_attempt(issue("41", "In Progress", Some(desc)), None, fake.clone())
        .await
        .unwrap();

    let rec = record(&e);
    let prompt = rec["prompt"].as_str().unwrap();
    assert!(
        prompt.starts_with("<<<SYMPHONY-REPO-INSTRUCTIONS nonce="),
        "{prompt}"
    );
    assert!(prompt.contains("FE-ORIGIN-RULES"));
    assert!(!prompt.contains("RO-RULES-NOT-INJECTED"));
    assert!(prompt.contains("layout=multi_repo"));
    assert!(
        !prompt.contains("tok-123"),
        "token must not reach the prompt"
    );
    let run_id = rec["env"]["SYMPHONY_RUN_ID"].as_str().unwrap().to_string();
    assert!(prompt.contains(&format!("run={run_id}")));
    // Safety rules reach kiro as workspace steering instead of developer instructions.
    let cwd = PathBuf::from(rec["cwd"].as_str().unwrap());
    assert!(std::fs::read_to_string(cwd.join(ORG_RULES_PATH))
        .unwrap()
        .contains("Symphony safety rules"));
    // The subagent's turn_end did not end the run: the permission request
    // and the work terminal that follow it were served.
    assert_eq!(
        rec["permission_reply"]["result"],
        json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}})
    );
    assert_eq!(rec["work_exit"]["exitCode"], 0);
    // E2E env file existed for the run and was removed afterwards.
    let env_file = rec["env"]["SYMPHONY_E2E_ENV_FILE"].as_str().unwrap();
    assert!(env_file.ends_with("e2e.env"));
    assert!(
        !Path::new(env_file).exists(),
        "E2E file removed after the run"
    );

    // Run start removed labels and cleared the previous run's marker; that
    // stale marker did not produce a label at the end.
    assert!(fake
        .labels_removed
        .lock()
        .unwrap()
        .contains(&"validation-blocked".to_string()));
    assert!(fake
        .workpad
        .lock()
        .unwrap()
        .contains("symphony:blocked-cleared run=old-run"));
    assert!(fake.labels_added.lock().unwrap().is_empty());
}

#[tokio::test]
async fn effective_marker_of_this_run_adds_label_even_from_merging() {
    let _g = ENV_LOCK.lock().await;
    let e = env();
    set_gitlab_env(&e.host);
    make_remote(&e.host, "g/app", "dev", Some("APP\n"));
    // Before finishing, the fake agent appends a marker with its own run id
    // and current head to a file the refresher mirrors into the workpad.
    let mirror = e.root.join("marker.txt");
    let cmd = format!(
        "printf '<!-- symphony:blocked run=%s reason=validation heads=primary:%s -->' \"$SYMPHONY_RUN_ID\" \"$(git rev-parse --short=12 HEAD)\" > {}",
        mirror.display()
    );
    let r = runner(
        &e,
        ServiceConfig {
            workspace_single_repo: Some(
                symphony_platform::config::service_config::SingleRepoSpec {
                    slug: "g/app".into(),
                    default_branch: "dev".into(),
                },
            ),
            ..ServiceConfig::default()
        },
        &cmd,
    );
    struct Mirror {
        inner: Fake,
        file: PathBuf,
    }
    #[async_trait]
    impl IssueStateRefresher for Mirror {
        async fn refresh_issue_state(&self, id: &str) -> Result<Option<AgentIssue>, String> {
            self.inner.refresh_issue_state(id).await
        }
        fn is_terminal_state(&self, s: &str) -> bool {
            self.inner.is_terminal_state(s)
        }
        fn is_active_state(&self, s: &str) -> bool {
            self.inner.is_active_state(s)
        }
        fn supports_workpad(&self) -> bool {
            true
        }
        async fn fetch_workpad(&self, _id: &str) -> Result<Option<(u64, String)>, String> {
            let m = std::fs::read_to_string(&self.file).unwrap_or_default();
            Ok(Some((1, format!("## Codex Workpad\n{m}\n"))))
        }
        async fn add_labels(&self, id: &str, l: &[String]) -> Result<(), String> {
            self.inner.add_labels(id, l).await
        }
        async fn remove_labels(&self, id: &str, l: &[String]) -> Result<(), String> {
            self.inner.remove_labels(id, l).await
        }
    }
    let fake = Arc::new(Mirror {
        inner: Fake::default(),
        file: mirror.clone(),
    });
    *fake.inner.state_after.lock().unwrap() = "Human Review".into();
    r.run_attempt(issue("42", "Merging", None), None, fake.clone())
        .await
        .unwrap();
    let rec = record(&e);
    // single_root: repository at the root, no injected block (kiro loads AGENTS.md).
    let prompt = rec["prompt"].as_str().unwrap();
    assert!(!prompt.contains("SYMPHONY-REPO-INSTRUCTIONS"));
    assert!(prompt.contains("layout=single_root"));
    let cwd = PathBuf::from(rec["cwd"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(cwd.join("AGENTS.md")).unwrap(),
        "APP\n"
    );
    // Merging run does not clear labels, but recognizes its own marker.
    assert!(fake.inner.labels_removed.lock().unwrap().is_empty());
    assert_eq!(
        *fake.inner.labels_added.lock().unwrap(),
        vec!["validation-blocked".to_string()]
    );

    // Next run (human removed the label and moved to Merging again): the old
    // marker belongs to a previous run, so the label is not re-added.
    let r2 = runner(
        &e,
        ServiceConfig {
            workspace_single_repo: Some(
                symphony_platform::config::service_config::SingleRepoSpec {
                    slug: "g/app".into(),
                    default_branch: "dev".into(),
                },
            ),
            ..ServiceConfig::default()
        },
        "true",
    );
    fake.inner.labels_added.lock().unwrap().clear();
    r2.run_attempt(issue("42", "Merging", None), None, fake.clone())
        .await
        .unwrap();
    assert!(fake.inner.labels_added.lock().unwrap().is_empty());
    let _ = BTreeMap::<u8, u8>::new();
    let _ = Duration::from_secs(0);
}

/// Refresher that serves a change-docs listing and records the request.
#[derive(Default)]
struct DocsRefresher {
    requests: Mutex<Vec<(String, String, String)>>,
}

#[async_trait]
impl IssueStateRefresher for DocsRefresher {
    async fn refresh_issue_state(&self, id: &str) -> Result<Option<AgentIssue>, String> {
        Ok(Some(issue(id, "Human Review", None)))
    }
    fn is_terminal_state(&self, _s: &str) -> bool {
        false
    }
    fn is_active_state(&self, s: &str) -> bool {
        matches!(s, "Todo" | "In Progress")
    }
    async fn list_repo_directory(
        &self,
        slug: &str,
        path: &str,
        git_ref: &str,
    ) -> Result<Option<Vec<symphony_platform::platform::RepoFile>>, String> {
        self.requests
            .lock()
            .unwrap()
            .push((slug.into(), path.into(), git_ref.into()));
        Ok(Some(vec![symphony_platform::platform::RepoFile {
            name: "plan.md".into(),
            path: format!("{path}/plan.md"),
            blob_sha: "abcdef0123456789".into(),
        }]))
    }
}

#[tokio::test]
async fn first_turn_prompt_lists_approved_change_docs() {
    let _g = ENV_LOCK.lock().await;
    let e = env();
    let r = runner_with_template(
        &e,
        ServiceConfig {
            tracker_project_slug: "acme/app".into(),
            ..ServiceConfig::default()
        },
        "true",
        "{% if change_docs %}DOCS {% for f in change_docs.files %}{{ change_docs.dir }}/{{ f.name }}@{{ f.blob_sha }}{% endfor %}{% endif %} [{{ change_docs_status }}]",
    );
    let refresher = Arc::new(DocsRefresher::default());
    r.run_attempt(issue("57", "Todo", None), None, refresher.clone())
        .await
        .unwrap();

    let prompt = record(&e)["prompt"].as_str().unwrap().to_string();
    assert!(
        prompt.contains("DOCS docs/changes/57/plan.md@abcdef012345 [present]"),
        "{prompt}"
    );
    assert_eq!(
        refresher.requests.lock().unwrap().as_slice(),
        &[(
            "acme/app".to_string(),
            "docs/changes/57".to_string(),
            String::new()
        )],
        "one lookup, default branch"
    );
}

/// Records plan-check side effects of a run that ends in Human Review.
#[derive(Default)]
struct PlanRefresher {
    /// When set, `list_repo_directory` serves an approved plan.md.
    docs: bool,
    workpad: Mutex<String>,
    added: Mutex<Vec<String>>,
    pr_comments: Mutex<Vec<String>>,
}

#[async_trait]
impl IssueStateRefresher for PlanRefresher {
    async fn refresh_issue_state(&self, id: &str) -> Result<Option<AgentIssue>, String> {
        Ok(Some(issue(id, "Human Review", None)))
    }
    fn is_terminal_state(&self, _s: &str) -> bool {
        false
    }
    fn is_active_state(&self, s: &str) -> bool {
        matches!(s, "Todo" | "In Progress")
    }
    fn supports_workpad(&self) -> bool {
        true
    }
    async fn fetch_workpad(&self, _id: &str) -> Result<Option<(u64, String)>, String> {
        Ok(Some((1, self.workpad.lock().unwrap().clone())))
    }
    async fn update_workpad(&self, _c: u64, body: &str) -> Result<(), String> {
        *self.workpad.lock().unwrap() = body.to_string();
        Ok(())
    }
    async fn add_labels(&self, _id: &str, l: &[String]) -> Result<(), String> {
        self.added.lock().unwrap().extend(l.iter().cloned());
        Ok(())
    }
    async fn remove_labels(&self, _id: &str, _l: &[String]) -> Result<(), String> {
        Ok(())
    }
    async fn list_repo_directory(
        &self,
        _slug: &str,
        path: &str,
        _git_ref: &str,
    ) -> Result<Option<Vec<symphony_platform::platform::RepoFile>>, String> {
        if !self.docs {
            return Err("repository listing not supported".into());
        }
        Ok(Some(vec![symphony_platform::platform::RepoFile {
            name: "plan.md".into(),
            path: format!("{path}/plan.md"),
            blob_sha: "0123456789abcdef".into(),
        }]))
    }
    async fn find_open_pull_request(
        &self,
        slug: &str,
        _branch: &str,
    ) -> Result<Option<symphony_platform::platform::PullRequestRef>, String> {
        Ok(Some(symphony_platform::platform::PullRequestRef {
            repo_slug: slug.into(),
            number: 3,
            url: "u".into(),
        }))
    }
    async fn upsert_pull_request_comment(
        &self,
        _pr: &symphony_platform::platform::PullRequestRef,
        _marker: &str,
        body: &str,
        _mode: symphony_platform::platform::CommentMode,
    ) -> Result<(), String> {
        self.pr_comments.lock().unwrap().push(body.into());
        Ok(())
    }
}

#[tokio::test]
async fn development_run_handing_off_runs_plan_deviation_check() {
    let _g = ENV_LOCK.lock().await;
    let e = env();
    // Remote main already carries the approved plan.
    let bare = e.host.join("acme/app.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare", "-q", "--initial-branch=main"]);
    let seed = e.host.join("seed-app");
    std::fs::create_dir_all(seed.join("docs/changes/61")).unwrap();
    git(&seed, &["init", "-q", "--initial-branch=main"]);
    std::fs::write(
        seed.join("docs/changes/61/plan.md"),
        "## Files\n- src/planned.rs\n",
    )
    .unwrap();
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-qm", "docs"]);
    git(
        &seed,
        &["push", "-q", bare.to_str().unwrap(), "HEAD:refs/heads/main"],
    );

    // The fake agent clones into the workspace root and commits an unplanned file.
    let agent = format!(
        "set -e\ngit init -q -b main .\ngit remote add origin '{}'\ngit fetch -q origin\n\
         git checkout -q -b feat/61 origin/main\ngit remote set-head origin main\n\
         mkdir -p src && echo 1 > src/other.rs\ngit add src\n\
         git -c user.name=t -c user.email=t@e commit -qm work\n",
        bare.display()
    );
    let r = runner(
        &e,
        ServiceConfig {
            tracker_project_slug: "acme/app".into(),
            ..ServiceConfig::default()
        },
        &agent,
    );
    let refresher = Arc::new(PlanRefresher::default());
    *refresher.workpad.lock().unwrap() = "## Codex Workpad\n".into();
    r.run_attempt(issue("61", "In Progress", None), None, refresher.clone())
        .await
        .unwrap();

    assert!(
        refresher
            .added
            .lock()
            .unwrap()
            .contains(&"plan-deviation".to_string()),
        "labels: {:?}",
        refresher.added.lock().unwrap()
    );
    let comments = refresher.pr_comments.lock().unwrap();
    assert_eq!(comments.len(), 1);
    assert!(comments[0].contains("`src/other.rs`"), "{}", comments[0]);
    assert!(comments[0].contains("`src/planned.rs`"));
    assert!(refresher
        .workpad
        .lock()
        .unwrap()
        .contains("### Symphony plan check"));
}

/// Remote with arbitrary files on `branch`.
fn make_remote_with(host: &Path, slug: &str, branch: &str, files: &[(&str, &str)]) {
    let bare = host.join(format!("{slug}.git"));
    std::fs::create_dir_all(&bare).unwrap();
    git(
        &bare,
        &[
            "init",
            "--bare",
            "-q",
            &format!("--initial-branch={branch}"),
        ],
    );
    let seed = host.join(format!("seed-{}", slug.replace('/', "-")));
    std::fs::create_dir_all(&seed).unwrap();
    git(
        &seed,
        &["init", "-q", &format!("--initial-branch={branch}")],
    );
    for (path, content) in files {
        let f = seed.join(path);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, content).unwrap();
    }
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-qm", "init"]);
    git(
        &seed,
        &[
            "push",
            "-q",
            bare.to_str().unwrap(),
            &format!("HEAD:refs/heads/{branch}"),
        ],
    );
}

#[tokio::test]
async fn multi_repo_handoff_runs_plan_check_per_repository() {
    let _g = ENV_LOCK.lock().await;
    let e = env();
    set_gitlab_env(&e.host);
    make_remote_with(
        &e.host,
        "g/fe",
        "main",
        &[
            ("package.json", "{}"),
            (
                "docs/changes/63/plan.md",
                "## Files\n- fe/src/planned.rs\n- be/src/api.rs\n",
            ),
        ],
    );
    make_remote_with(&e.host, "g/be", "main", &[("src/api.rs", "fn api() {}\n")]);
    let spec = |alias: &str, slug: &str, role| RepoSpec {
        alias: alias.into(),
        slug: slug.into(),
        role,
        mode: RepoMode::Write,
        default_branch: "main".into(),
        checkout: CheckoutMode::Partial,
        merge_after: vec![],
    };
    // The agent changes an unplanned file in the primary repository only.
    let agent = "set -e\ncd fe\nmkdir -p src && echo 1 > src/other.rs\ngit add src\n\
                 git -c user.name=t -c user.email=t@e commit -qm work\n";
    let r = runner(
        &e,
        ServiceConfig {
            tracker_project_slug: "g/fe".into(),
            workspace_repos: vec![
                spec("fe", "g/fe", RepoRole::Primary),
                spec("be", "g/be", RepoRole::Secondary),
            ],
            ..ServiceConfig::default()
        },
        agent,
    );
    let refresher = Arc::new(PlanRefresher {
        docs: true,
        ..Default::default()
    });
    *refresher.workpad.lock().unwrap() = "## Codex Workpad\n".into();
    r.run_attempt(issue("63", "In Progress", None), None, refresher.clone())
        .await
        .unwrap();

    let comments = refresher.pr_comments.lock().unwrap().clone();
    let plan = comments
        .iter()
        .find(|c| c.contains("fe/docs/changes/63/plan.md"))
        .unwrap_or_else(|| panic!("plan check uses the primary alias prefix: {comments:?}"));
    assert!(plan.contains("`fe/src/other.rs`"), "{plan}");
    assert!(
        refresher
            .added
            .lock()
            .unwrap()
            .contains(&"plan-deviation".to_string()),
        "{:?}",
        refresher.added.lock().unwrap()
    );
}

/// Design §5.5 and §5.8: a spec run cannot push, its local changes are
/// discarded, and the run record keeps the commands without credentials.
#[tokio::test]
async fn read_only_stage_discards_changes_and_writes_a_redacted_run_record() {
    use symphony_platform::agent::run_record::RunStore;
    use symphony_platform::agent::RunOutcome;

    let _g = ENV_LOCK.lock().await;
    let e = env();
    set_gitlab_env(&e.host);
    make_remote(&e.host, "g/app", "dev", Some("APP\n"));
    std::env::set_var("SYMPHONY_TEST_SECRET_TOKEN", "tok-very-secret-1");
    let work = "echo changed > package.json\n\
                git -c user.name=t -c user.email=t@e commit -qam scratch\n\
                echo untracked > notes.txt\n\
                echo \"secret $SYMPHONY_TEST_SECRET_TOKEN\"\n\
                git push origin HEAD:refs/heads/spec-scratch 2>&1 || true\n";
    let r = runner(
        &e,
        ServiceConfig {
            workspace_single_repo: Some(
                symphony_platform::config::service_config::SingleRepoSpec {
                    slug: "g/app".into(),
                    default_branch: "dev".into(),
                },
            ),
            ..ServiceConfig::default()
        },
        work,
    );
    let fake = Arc::new(Fake::default());
    *fake.state_after.lock().unwrap() = "doc:spec-review".into();
    let report = r
        .run_attempt_report(issue("96", "doc:spec", None), None, fake)
        .await;
    std::env::remove_var("SYMPHONY_TEST_SECRET_TOKEN");

    assert_eq!(report.outcome, RunOutcome::Finished, "{report:?}");
    assert!(
        report
            .discarded_changes
            .iter()
            .any(|c| c.starts_with("primary: commits after")),
        "{:?}",
        report.discarded_changes
    );
    assert!(report
        .discarded_changes
        .contains(&"primary: notes.txt".to_string()));
    let cwd = PathBuf::from(record(&e)["cwd"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(cwd.join("package.json")).unwrap(),
        "{}"
    );
    assert!(!cwd.join("notes.txt").exists());
    assert_eq!(
        git(
            &e.host,
            &[
                "--git-dir",
                e.host.join("g/app.git").to_str().unwrap(),
                "branch",
                "--list",
                "spec-scratch"
            ]
        ),
        "",
        "the push was refused"
    );

    let runs = RunStore::new(&e.root).list("96", 10);
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(run.stage.as_deref(), Some("doc:spec"));
    assert_eq!(run.outcome, "finished");
    assert_eq!(run.commands.len(), 1);
    let output = &run.commands[0].output_tail;
    assert!(output.contains("read-only"), "{output}");
    assert!(!output.contains("tok-very-secret-1"), "{output}");
    assert!(output.contains("[已脱敏]"), "{output}");
    assert_eq!(run.discarded_changes, report.discarded_changes);
}

/// Design §3.3, §5.3, §7.1: a spec run of a repository without AGENTS.md
/// gets the spec section of a staged WORKFLOW with its run variables, the
/// Symphony/organization rules, the fallback rules, skills and templates;
/// none of them shows up as a change, and the read-only discard keeps them.
#[tokio::test]
async fn staged_prompt_and_rules_reach_a_spec_run_without_agents_md() {
    use symphony_platform::agent::org_rules::{FALLBACK_RULES_PATH, TEMPLATES_DIR};
    use symphony_platform::stage::{Stage, StageRun};

    let _g = ENV_LOCK.lock().await;
    let e = env();
    set_gitlab_env(&e.host);
    make_remote(&e.host, "g/app", "dev", None);
    let template = "COMMON {{ issue.identifier }}\n\
        <!-- symphony:prompt stage=spec -->\n\
        SPEC-SECTION stage={{ stage }} run={{ run_index }} cont={{ is_continuation }} failures={{ failure_count }}\n\
        <!-- symphony:prompt stage=plan -->\nPLAN-SECTION\n\
        <!-- symphony:prompt stage=dev -->\nDEV-SECTION\n";
    let r = runner_with_template(
        &e,
        ServiceConfig {
            tracker_project_slug: "g/app".into(),
            verify_command: Some("make verify".into()),
            workspace_single_repo: Some(
                symphony_platform::config::service_config::SingleRepoSpec {
                    slug: "g/app".into(),
                    default_branch: "dev".into(),
                },
            ),
            ..ServiceConfig::default()
        },
        "true",
        template,
    )
    .with_stage_run(Some(StageRun {
        stage: Stage::Spec,
        run_index: 2,
        failure_count: 1,
    }));
    let fake = Arc::new(Fake::default());
    *fake.state_after.lock().unwrap() = "doc:spec-review".into();
    r.run_attempt(issue("97", "doc:spec", None), None, fake)
        .await
        .unwrap();

    let rec = record(&e);
    let prompt = rec["prompt"].as_str().unwrap();
    assert_eq!(
        prompt,
        "COMMON #97\nSPEC-SECTION stage=spec run=2 cont=true failures=1"
    );
    let cwd = PathBuf::from(rec["cwd"].as_str().unwrap());
    let rules = std::fs::read_to_string(cwd.join(ORG_RULES_PATH)).unwrap();
    assert!(rules.contains("Symphony safety rules"));
    assert!(rules.contains("-R g/app") && rules.contains("本次阶段：spec"));
    let fallback = std::fs::read_to_string(cwd.join(FALLBACK_RULES_PATH)).unwrap();
    assert!(fallback.contains("`make verify`"), "{fallback}");
    assert!(cwd
        .join(".kiro/skills/symphony-org-project-onboarding/SKILL.md")
        .is_file());
    assert!(cwd.join(TEMPLATES_DIR).join("spec.md").is_file());
    // Nothing Symphony wrote is a change of the repository.
    assert_eq!(git(&cwd, &["status", "--porcelain"]), "");
}

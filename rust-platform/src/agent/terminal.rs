//! Client-side terminals for the ACP harness (design §5.4).
//!
//! kiro-cli (v3 engine) asks the client to run every shell command through
//! ACP `terminal/*` requests. Symphony starts each command in its own process
//! group, so it always knows which commands are running, can end one command
//! without touching the harness, and can clean up everything on cancel.
//!
//! Process groups of a run are recorded in `<workspace>/.symphony/run.json`
//! so groups left behind by a crashed Symphony can be ended at startup.

use std::collections::HashMap;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;

use super::run_record::{tail, CommandRecord, OUTPUT_TAIL_BYTES};
use crate::proxy::{proxy_command, proxy_command_with_env};

/// Output kept per terminal when the agent does not set `outputByteLimit`.
pub const DEFAULT_OUTPUT_LIMIT: usize = 1024 * 1024;

/// Errors answered to the agent as JSON-RPC errors.
#[derive(Debug, thiserror::Error)]
pub enum TerminalError {
    #[error("unknown terminal: {0}")]
    Unknown(String),
    #[error("invalid terminal request: {0}")]
    Invalid(String),
    #[error("failed to start command: {0}")]
    Spawn(#[from] std::io::Error),
}

/// Exit status in ACP form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalExit {
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
}

impl TerminalExit {
    fn from_status(status: std::process::ExitStatus) -> Self {
        Self {
            exit_code: status.code(),
            signal: status.signal().map(signal_name),
        }
    }
}

fn signal_name(n: i32) -> String {
    match n {
        1 => "SIGHUP".to_string(),
        2 => "SIGINT".to_string(),
        6 => "SIGABRT".to_string(),
        9 => "SIGKILL".to_string(),
        11 => "SIGSEGV".to_string(),
        15 => "SIGTERM".to_string(),
        other => format!("SIG{other}"),
    }
}

/// Send SIGKILL to a whole process group. Missing groups are ignored.
pub fn kill_group(pgid: i32) {
    if pgid > 1 {
        // SAFETY: plain syscall; a negative/unknown group only yields ESRCH.
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
}

/// True while any process of the group is alive.
pub fn group_alive(pgid: i32) -> bool {
    // SAFETY: signal 0 only checks for existence and permission.
    pgid > 1 && unsafe { libc::killpg(pgid, 0) } == 0
}

// ---------------------------------------------------------------------------
// Output buffer
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct OutputBuf {
    bytes: Vec<u8>,
    limit: usize,
    truncated: bool,
}

impl OutputBuf {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit: limit.max(1),
            truncated: false,
        }
    }

    /// Append and drop the oldest bytes beyond the limit, cutting at a
    /// UTF-8 character boundary (ACP terminals spec).
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > self.limit {
            let mut cut = self.bytes.len() - self.limit;
            while cut < self.bytes.len() && (self.bytes[cut] & 0b1100_0000) == 0b1000_0000 {
                cut += 1;
            }
            self.bytes.drain(..cut);
            self.truncated = true;
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

// ---------------------------------------------------------------------------
// Run registry (`.symphony/run.json`)
// ---------------------------------------------------------------------------

/// One recorded process group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupEntry {
    pub pgid: i32,
    /// `harness` or `terminal`.
    pub kind: String,
    /// `ps -o lstart=` of the group leader; guards against pid reuse.
    pub started: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RunFile {
    groups: Vec<GroupEntry>,
}

/// Process groups of the current run, persisted next to the workspace.
#[derive(Debug)]
pub struct RunRegistry {
    path: PathBuf,
    lock: Mutex<()>,
}

/// Relative path of the registry inside a workspace.
pub const RUN_REGISTRY_PATH: &str = ".symphony/run.json";

impl RunRegistry {
    pub fn new(workspace: &Path) -> Self {
        Self {
            path: workspace.join(RUN_REGISTRY_PATH),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read(&self) -> RunFile {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn write(&self, file: &RunFile) {
        if file.groups.is_empty() {
            let _ = std::fs::remove_file(&self.path);
            return;
        }
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string(file) {
            let tmp = self.path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
            }
        }
    }

    /// Record a process group (reads its start time first).
    pub async fn add(&self, pgid: i32, kind: &str) {
        let started = process_start(pgid).await;
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut file = self.read();
        file.groups.retain(|g| g.pgid != pgid);
        file.groups.push(GroupEntry {
            pgid,
            kind: kind.to_string(),
            started,
        });
        self.write(&file);
    }

    pub fn remove(&self, pgid: i32) {
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut file = self.read();
        file.groups.retain(|g| g.pgid != pgid);
        self.write(&file);
    }

    pub fn entries(&self) -> Vec<GroupEntry> {
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.read().groups
    }
}

/// Start time of a process (`ps -o lstart=`), `None` when it does not exist.
pub async fn process_start(pid: i32) -> Option<String> {
    let out = proxy_command("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// End the process groups recorded by earlier runs under `workspace_root`
/// (`<root>/<workspace>/.symphony/run.json`). A group is only killed when its
/// leader still has the recorded start time, and workspaces whose issue lock
/// is held by a live worker (the testing worker shares the root) are left
/// alone. Returns the number of groups ended. Called once at startup, before
/// any dispatch.
pub async fn reap_leftover_groups(workspace_root: &Path) -> usize {
    let Ok(dirs) = std::fs::read_dir(workspace_root) else {
        return 0;
    };
    let mut killed = 0;
    for dir in dirs.flatten() {
        let ws = dir.path();
        if !ws.is_dir() {
            continue;
        }
        let registry = RunRegistry::new(&ws);
        if !registry.path().exists() {
            continue;
        }
        let name = dir.file_name().to_string_lossy().into_owned();
        if let Some(key) = issue_key_of_workspace(&name) {
            if !crate::workspace::issue_lock_is_free(workspace_root, key) {
                continue;
            }
        }
        for entry in registry.entries() {
            let current = process_start(entry.pgid).await;
            if current.is_some() && current == entry.started {
                kill_group(entry.pgid);
                killed += 1;
                tracing::warn!(
                    workspace = %ws.display(),
                    pgid = entry.pgid,
                    kind = %entry.kind,
                    "ended a process group left behind by an earlier run"
                );
            }
        }
        let _ = std::fs::remove_file(registry.path());
    }
    killed
}

/// `i-<hex>` issue key of a workspace directory `i-<hex>-<identifier>`.
fn issue_key_of_workspace(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("i-")?;
    let end = rest.find('-')?;
    Some(&name[..2 + end])
}

// ---------------------------------------------------------------------------
// Terminal manager
// ---------------------------------------------------------------------------

struct Terminal {
    pgid: i32,
    output: Arc<Mutex<OutputBuf>>,
    exit: watch::Receiver<Option<TerminalExit>>,
    timed_out: Arc<AtomicBool>,
    command: String,
}

/// A finished command that ran into `max_tool_runtime_ms`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedOutCommand {
    pub terminal_id: String,
    pub command: String,
}

/// Runs the commands one harness session asks for.
pub struct TerminalManager {
    cwd: PathBuf,
    env: Vec<(String, String)>,
    max_runtime: Duration,
    registry: Arc<RunRegistry>,
    terminals: Mutex<HashMap<String, Terminal>>,
    next_id: AtomicU64,
    /// Finished commands, oldest first (run record, design §5.8).
    history: Arc<Mutex<Vec<CommandRecord>>>,
}

fn param_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, TerminalError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| TerminalError::Invalid(format!("missing {key}")))
}

async fn pump<R: AsyncRead + Unpin>(mut reader: R, buf: Arc<Mutex<OutputBuf>>) {
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => buf
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(&chunk[..n]),
        }
    }
}

impl TerminalManager {
    pub fn new(
        cwd: PathBuf,
        env: Vec<(String, String)>,
        max_runtime: Duration,
        registry: Arc<RunRegistry>,
    ) -> Self {
        Self {
            cwd,
            env,
            max_runtime,
            registry,
            terminals: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            history: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Terminal>> {
        self.terminals.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Dispatch one `terminal/*` request. `None` when `method` is not a
    /// terminal method.
    pub async fn handle(
        &self,
        method: &str,
        params: &Value,
    ) -> Option<Result<Value, TerminalError>> {
        Some(match method {
            "terminal/create" => self.create(params).await,
            "terminal/output" => self.output(params),
            "terminal/wait_for_exit" => self.wait_for_exit(params).await,
            "terminal/kill" => self.kill(params),
            "terminal/release" => self.release(params),
            _ => return None,
        })
    }

    /// `terminal/create`: start the command and return its id immediately.
    pub async fn create(&self, params: &Value) -> Result<Value, TerminalError> {
        let command = param_str(params, "command")?.to_string();
        let args: Vec<String> = params
            .get("args")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let cwd = params
            .get("cwd")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .unwrap_or_else(|| self.cwd.clone());
        let mut env = self.env.clone();
        if let Some(extra) = params.get("env").and_then(Value::as_array) {
            for var in extra {
                if let (Some(name), Some(value)) = (
                    var.get("name").and_then(Value::as_str),
                    var.get("value").and_then(Value::as_str),
                ) {
                    env.retain(|(k, _)| k != name);
                    env.push((name.to_string(), value.to_string()));
                }
            }
        }
        let limit = params
            .get("outputByteLimit")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_OUTPUT_LIMIT);

        let mut cmd = if args.is_empty() {
            let mut c = proxy_command_with_env("bash", &env);
            c.arg("-c").arg(&command);
            c
        } else {
            let mut c = proxy_command_with_env(&command, &env);
            c.args(&args);
            c
        };
        cmd.current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut child = cmd.spawn()?;
        let pgid = child
            .id()
            .ok_or_else(|| TerminalError::Invalid("command exited before start".into()))?
            as i32;
        self.registry.add(pgid, "terminal").await;

        let output = Arc::new(Mutex::new(OutputBuf::new(limit)));
        let readers: Vec<_> = [
            child
                .stdout
                .take()
                .map(|r| tokio::spawn(pump(r, output.clone()))),
            child
                .stderr
                .take()
                .map(|r| tokio::spawn(pump(r, output.clone()))),
        ]
        .into_iter()
        .flatten()
        .collect();
        let (exit_tx, exit_rx) = watch::channel(None);
        let timed_out = Arc::new(AtomicBool::new(false));
        let max_runtime = self.max_runtime;
        let to_flag = timed_out.clone();
        let history = self.history.clone();
        let output_for_record = output.clone();
        let record_command = command.clone();
        let record_cwd = cwd.display().to_string();
        let started_at = chrono::Utc::now();
        let started = std::time::Instant::now();
        tokio::spawn(async move {
            let status = tokio::select! {
                s = child.wait() => s,
                _ = tokio::time::sleep(max_runtime) => {
                    to_flag.store(true, Ordering::SeqCst);
                    kill_group(pgid);
                    child.wait().await
                }
            };
            // Collect trailing output; background processes may keep the
            // pipes open, so do not wait for them.
            for r in readers {
                let _ = tokio::time::timeout(Duration::from_millis(200), r).await;
            }
            let exit = match status {
                Ok(s) => TerminalExit::from_status(s),
                Err(_) => TerminalExit {
                    exit_code: None,
                    signal: None,
                },
            };
            let output_tail = {
                let buf = output_for_record.lock().unwrap_or_else(|p| p.into_inner());
                tail(&buf.text(), OUTPUT_TAIL_BYTES)
            };
            history
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(CommandRecord {
                    command: record_command,
                    cwd: record_cwd,
                    started_at,
                    duration_ms: started.elapsed().as_millis() as u64,
                    exit_code: exit.exit_code,
                    signal: exit.signal.clone(),
                    timed_out: to_flag.load(Ordering::SeqCst),
                    output_tail,
                });
            let _ = exit_tx.send(Some(exit));
        });

        let id = format!("term-{}", self.next_id.fetch_add(1, Ordering::SeqCst));
        tracing::info!(terminal = %id, pgid, command = %command, "terminal command started");
        self.lock().insert(
            id.clone(),
            Terminal {
                pgid,
                output,
                exit: exit_rx,
                timed_out,
                command,
            },
        );
        Ok(json!({ "terminalId": id }))
    }

    fn with_terminal<T>(
        &self,
        params: &Value,
        f: impl FnOnce(&Terminal) -> T,
    ) -> Result<T, TerminalError> {
        let id = param_str(params, "terminalId")?;
        let map = self.lock();
        let t = map
            .get(id)
            .ok_or_else(|| TerminalError::Unknown(id.to_string()))?;
        Ok(f(t))
    }

    /// `terminal/output`: output so far, plus the exit status once finished.
    pub fn output(&self, params: &Value) -> Result<Value, TerminalError> {
        self.with_terminal(params, |t| {
            let buf = t.output.lock().unwrap_or_else(|p| p.into_inner());
            let mut v = json!({ "output": buf.text(), "truncated": buf.truncated });
            if let Some(exit) = t.exit.borrow().clone() {
                v["exitStatus"] = json!(exit);
            }
            v
        })
    }

    /// `terminal/wait_for_exit`: resolves when the command's leader exits.
    pub async fn wait_for_exit(&self, params: &Value) -> Result<Value, TerminalError> {
        let mut rx = self.with_terminal(params, |t| t.exit.clone())?;
        let exit = loop {
            if let Some(exit) = rx.borrow().clone() {
                break exit;
            }
            if rx.changed().await.is_err() {
                break rx.borrow().clone().unwrap_or(TerminalExit {
                    exit_code: None,
                    signal: None,
                });
            }
        };
        Ok(json!(exit))
    }

    /// `terminal/kill`: end the command; the terminal stays readable.
    pub fn kill(&self, params: &Value) -> Result<Value, TerminalError> {
        let pgid = self.with_terminal(params, |t| t.pgid)?;
        kill_group(pgid);
        Ok(json!({}))
    }

    /// `terminal/release`: end whatever still runs in the group and forget it.
    pub fn release(&self, params: &Value) -> Result<Value, TerminalError> {
        let id = param_str(params, "terminalId")?;
        let t = self
            .lock()
            .remove(id)
            .ok_or_else(|| TerminalError::Unknown(id.to_string()))?;
        kill_group(t.pgid);
        self.registry.remove(t.pgid);
        Ok(json!({}))
    }

    /// Commands whose leader has not exited yet.
    pub fn running(&self) -> usize {
        self.lock()
            .values()
            .filter(|t| t.exit.borrow().is_none())
            .count()
    }

    /// Finished commands that hit `max_tool_runtime_ms`, oldest first.
    pub fn timed_out(&self) -> Vec<TimedOutCommand> {
        let mut v: Vec<TimedOutCommand> = self
            .lock()
            .iter()
            .filter(|(_, t)| t.timed_out.load(Ordering::SeqCst))
            .map(|(id, t)| TimedOutCommand {
                terminal_id: id.clone(),
                command: t.command.clone(),
            })
            .collect();
        v.sort_by(|a, b| a.terminal_id.cmp(&b.terminal_id));
        v
    }

    /// Commands that finished so far, oldest first.
    pub fn history(&self) -> Vec<CommandRecord> {
        self.history
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// End every command of the session (cancel, shutdown, drop).
    pub fn kill_all(&self) {
        let drained: Vec<Terminal> = self.lock().drain().map(|(_, t)| t).collect();
        for t in drained {
            kill_group(t.pgid);
            self.registry.remove(t.pgid);
        }
    }
}

impl Drop for TerminalManager {
    fn drop(&mut self) {
        self.kill_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager(dir: &Path, max_runtime: Duration) -> TerminalManager {
        TerminalManager::new(
            dir.to_path_buf(),
            crate::agent::harness_env::current_harness_env(&[]),
            max_runtime,
            Arc::new(RunRegistry::new(dir)),
        )
    }

    async fn create(m: &TerminalManager, params: Value) -> String {
        m.create(&params).await.unwrap()["terminalId"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn runs_a_shell_command_and_reports_output_and_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let m = manager(dir.path(), Duration::from_secs(30));
        let id = create(&m, json!({"command": "echo out; echo err >&2; exit 3"})).await;
        let exit = m.wait_for_exit(&json!({ "terminalId": id })).await.unwrap();
        assert_eq!(exit, json!({"exitCode": 3, "signal": null}));
        let out = m.output(&json!({ "terminalId": id })).unwrap();
        let text = out["output"].as_str().unwrap();
        assert!(text.contains("out") && text.contains("err"), "{text}");
        assert_eq!(out["truncated"], json!(false));
        assert_eq!(out["exitStatus"]["exitCode"], json!(3));
        assert_eq!(m.running(), 0);
        let history = m.history();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].command, "echo out; echo err >&2; exit 3");
        assert_eq!(history[0].exit_code, Some(3));
        assert!(history[0].output_tail.contains("err"));
        assert!(!history[0].timed_out);
    }

    #[tokio::test]
    async fn runs_command_with_args_in_given_cwd_and_env() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let m = manager(dir.path(), Duration::from_secs(30));
        let id = create(
            &m,
            json!({
                "command": "bash",
                "args": ["-c", "pwd; echo $PROBE"],
                "cwd": sub.display().to_string(),
                "env": [{"name": "PROBE", "value": "probe-value"}]
            }),
        )
        .await;
        m.wait_for_exit(&json!({ "terminalId": id })).await.unwrap();
        let text = m.output(&json!({ "terminalId": id })).unwrap()["output"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(text.contains("/sub"), "{text}");
        assert!(text.contains("probe-value"), "{text}");
    }

    #[tokio::test]
    async fn truncates_output_from_the_start_at_char_boundary() {
        let mut buf = OutputBuf::new(5);
        buf.push("ab中文".as_bytes()); // 2 + 3 + 3 = 8 bytes
        assert!(buf.truncated);
        assert_eq!(buf.text(), "文");
        assert!(buf.bytes.len() <= 5);
    }

    #[tokio::test]
    async fn kill_ends_command_but_keeps_terminal_readable() {
        let dir = tempfile::tempdir().unwrap();
        let m = manager(dir.path(), Duration::from_secs(30));
        let id = create(&m, json!({"command": "sleep 30"})).await;
        assert_eq!(m.running(), 1);
        m.kill(&json!({ "terminalId": id })).unwrap();
        let exit = m.wait_for_exit(&json!({ "terminalId": id })).await.unwrap();
        assert_eq!(exit["signal"], json!("SIGKILL"));
        assert!(m.output(&json!({ "terminalId": id })).is_ok());
    }

    #[tokio::test]
    async fn runtime_limit_kills_the_whole_group() {
        let dir = tempfile::tempdir().unwrap();
        let m = manager(dir.path(), Duration::from_millis(500));
        let id = create(&m, json!({"command": "sleep 31 & sleep 32; wait"})).await;
        let pgid = m
            .with_terminal(&json!({ "terminalId": id }), |t| t.pgid)
            .unwrap();
        let exit = m.wait_for_exit(&json!({ "terminalId": id })).await.unwrap();
        assert_eq!(exit["signal"], json!("SIGKILL"));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!group_alive(pgid), "background child must be gone too");
        assert!(m.history()[0].timed_out);
        assert_eq!(
            m.timed_out(),
            vec![TimedOutCommand {
                terminal_id: id,
                command: "sleep 31 & sleep 32; wait".into()
            }]
        );
    }

    #[tokio::test]
    async fn release_kills_leftover_background_processes_and_unregisters() {
        let dir = tempfile::tempdir().unwrap();
        let m = manager(dir.path(), Duration::from_secs(30));
        let id = create(&m, json!({"command": "(sleep 33 &) ; echo started"})).await;
        let pgid = m
            .with_terminal(&json!({ "terminalId": id }), |t| t.pgid)
            .unwrap();
        m.wait_for_exit(&json!({ "terminalId": id })).await.unwrap();
        let reg = RunRegistry::new(dir.path());
        assert!(reg.entries().iter().any(|g| g.pgid == pgid));
        assert!(group_alive(pgid), "background sleep keeps the group alive");
        m.release(&json!({ "terminalId": id })).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!group_alive(pgid));
        assert!(reg.entries().is_empty());
        assert!(!reg.path().exists());
        assert!(matches!(
            m.output(&json!({ "terminalId": id })),
            Err(TerminalError::Unknown(_))
        ));
    }

    #[tokio::test]
    async fn kill_all_ends_every_command() {
        let dir = tempfile::tempdir().unwrap();
        let m = manager(dir.path(), Duration::from_secs(30));
        let a = create(&m, json!({"command": "sleep 34"})).await;
        let b = create(&m, json!({"command": "sleep 35"})).await;
        let pa = m
            .with_terminal(&json!({ "terminalId": a }), |t| t.pgid)
            .unwrap();
        let pb = m
            .with_terminal(&json!({ "terminalId": b }), |t| t.pgid)
            .unwrap();
        m.kill_all();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!group_alive(pa) && !group_alive(pb));
        assert_eq!(m.running(), 0);
        assert!(RunRegistry::new(dir.path()).entries().is_empty());
    }

    #[tokio::test]
    async fn reap_skips_workspaces_whose_issue_lock_is_held() {
        use std::os::fd::AsRawFd;
        let root = tempfile::tempdir().unwrap();
        // Workspace keys are `<issue_id_path_key>-<identifier>`.
        let ws = root.path().join("i-6162-ABC-1");
        std::fs::create_dir(&ws).unwrap();
        let mut child = proxy_command("sleep")
            .arg("38")
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = child.id().unwrap() as i32;
        RunRegistry::new(&ws).add(pgid, "terminal").await;
        let locks = root.path().join(".symphony/locks/issues");
        std::fs::create_dir_all(&locks).unwrap();
        let lock = std::fs::File::create(locks.join("i-6162.lock")).unwrap();
        // SAFETY: plain flock on an open file descriptor.
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);

        // Another live worker (e.g. the testing worker sharing the root) owns it.
        assert_eq!(reap_leftover_groups(root.path()).await, 0);
        assert!(group_alive(pgid));
        assert!(RunRegistry::new(&ws).path().exists());

        drop(lock);
        // A command forked by a parallel test may hold a copy of the lock fd
        // until it execs, so allow a few attempts.
        let mut reaped = 0;
        for _ in 0..20 {
            reaped = reap_leftover_groups(root.path()).await;
            if reaped > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(reaped, 1);
        assert_eq!(child.wait().await.unwrap().signal(), Some(9));
    }

    #[tokio::test]
    async fn reaps_recorded_groups_and_skips_reused_pids() {
        let root = tempfile::tempdir().unwrap();
        let ws = root.path().join("ws-1");
        std::fs::create_dir(&ws).unwrap();
        let mut child = proxy_command("sleep")
            .arg("36")
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = child.id().unwrap() as i32;
        let reg = RunRegistry::new(&ws);
        reg.add(pgid, "terminal").await;
        // A stale entry whose start time no longer matches must be left alone.
        let other = proxy_command("sleep")
            .arg("37")
            .process_group(0)
            .spawn()
            .unwrap();
        let other_pgid = other.id().unwrap() as i32;
        {
            let mut file = reg.read();
            file.groups.push(GroupEntry {
                pgid: other_pgid,
                kind: "terminal".into(),
                started: Some("Thu Jan  1 00:00:00 1970".into()),
            });
            reg.write(&file);
        }
        assert_eq!(reap_leftover_groups(root.path()).await, 1);
        let status = child.wait().await.unwrap();
        assert_eq!(status.signal(), Some(9));
        assert!(group_alive(other_pgid));
        assert!(!reg.path().exists());
        kill_group(other_pgid);
    }
}

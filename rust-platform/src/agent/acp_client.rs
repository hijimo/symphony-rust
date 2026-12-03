//! ACP client for the kiro-cli harness (design §5.2, §5.4).
//!
//! One `AcpClient` runs one harness process for one run: `initialize`,
//! `session/new`, a single `session/prompt`, then shutdown. kiro-cli (v3
//! engine) runs every shell command through the client's `terminal/*`
//! methods; those are served by [`TerminalManager`], one process group per
//! command.
//!
//! Only real agent activity is forwarded to the orchestrator as
//! [`CodexEventUpdate`]: message and thought chunks, tool calls, plans, turn
//! completions and terminal commands. While a terminal command runs, kiro
//! sends nothing, so the client emits a heartbeat every
//! [`HEARTBEAT_INTERVAL`] to keep the stall timer from firing.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::Utc;
use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::terminal::{kill_group, RunRegistry, TerminalManager, TimedOutCommand};
use crate::config::HarnessConfig;
use crate::models::CodexEventUpdate;
use crate::proxy::proxy_command_with_env;

/// ACP protocol version sent in `initialize`.
pub const PROTOCOL_VERSION: u64 = 1;
/// Interval of the heartbeat sent while terminal commands run.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
/// Time the harness gets to exit after `session/cancel` and stdin close.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
const STDERR_TAIL_BYTES: usize = 8 * 1024;
const LAST_MESSAGE_BYTES: usize = 4 * 1024;
const MESSAGE_CHARS: usize = 200;
const METHOD_NOT_FOUND: i64 = -32601;
const SERVER_ERROR: i64 = -32000;

/// Errors of a harness run.
#[derive(Debug, Error)]
pub enum AcpError {
    #[error("harness command not found")]
    NotFound,

    #[error("invalid workspace cwd")]
    InvalidWorkspaceCwd,

    #[error("harness handshake timed out after {0:?}")]
    HandshakeTimeout(Duration),

    #[error("harness exited (code {code:?}); stderr tail: {stderr}")]
    ProcessExit { code: Option<i32>, stderr: String },

    #[error("{method} failed ({code}): {message}")]
    Rpc {
        method: String,
        code: i64,
        message: String,
        /// `data.retryErrorType` was `TRANSIENT` (appendix C.8).
        transient: bool,
    },

    #[error("malformed {method} response: {detail}")]
    Protocol { method: String, detail: String },

    #[error("run cancelled")]
    Cancelled,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// stderr / error text of kiro-cli when its login is missing or lost.
const NOT_LOGGED_IN: &str = "not logged in";

impl AcpError {
    /// kiro-cli has no usable login (design §5.6): it exits before
    /// answering `initialize`, or a request fails with that message.
    pub fn is_login_lost(&self) -> bool {
        let text = match self {
            Self::ProcessExit { stderr, .. } => stderr,
            Self::Rpc { message, .. } => message,
            _ => return false,
        };
        text.to_lowercase().contains(NOT_LOGGED_IN)
    }

    /// kiro reported a retryable server error.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Rpc {
                transient: true,
                ..
            }
        )
    }
}

/// `stopReason` of `session/prompt` (handling in design §5.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    Other(String),
}

impl StopReason {
    pub fn parse(s: &str) -> Self {
        match s {
            "end_turn" => Self::EndTurn,
            "max_tokens" => Self::MaxTokens,
            "max_turn_requests" => Self::MaxTurnRequests,
            "refusal" => Self::Refusal,
            "cancelled" => Self::Cancelled,
            other => Self::Other(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::EndTurn => "end_turn",
            Self::MaxTokens => "max_tokens",
            Self::MaxTurnRequests => "max_turn_requests",
            Self::Refusal => "refusal",
            Self::Cancelled => "cancelled",
            Self::Other(s) => s,
        }
    }
}

/// Usage and context reported by kiro during the run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunUsage {
    /// Sum of `turn_completion` credit summaries (all sessions, incl. subagents).
    pub credit_used: f64,
    /// Latest context window usage in percent.
    pub context_usage_percent: Option<f64>,
    /// URIs of the steering documents kiro loaded (`steering_inclusion`).
    pub steering_documents: Vec<String>,
}

impl RunUsage {
    /// Loaded steering documents that are not inside `root`, e.g. personal
    /// `~/.kiro/steering` files (design §5.1).
    pub fn documents_outside(&self, root: &Path) -> Vec<String> {
        let canonical = root.canonicalize().ok();
        self.steering_documents
            .iter()
            .filter(|uri| {
                let path = reqwest::Url::parse(uri)
                    .ok()
                    .and_then(|u| u.to_file_path().ok())
                    .unwrap_or_else(|| PathBuf::from(uri.as_str()));
                !(path.starts_with(root) || canonical.as_ref().is_some_and(|c| path.starts_with(c)))
            })
            .cloned()
            .collect()
    }
}

/// Inputs of [`AcpClient::start`].
#[derive(Debug, Clone)]
pub struct AcpOptions {
    /// Started as `bash -lc <command>` in `cwd`.
    pub command: String,
    pub cwd: PathBuf,
    /// Complete environment of the harness and its terminal commands.
    pub env: Vec<(String, String)>,
    /// `mcpServers` of `session/new`.
    pub mcp_servers: Vec<Value>,
    pub handshake_timeout: Duration,
    pub max_tool_runtime: Duration,
    pub heartbeat_interval: Duration,
}

impl AcpOptions {
    pub fn new(config: &HarnessConfig, cwd: &Path, env: Vec<(String, String)>) -> Self {
        Self {
            command: config.command.clone(),
            cwd: cwd.to_path_buf(),
            env,
            mcp_servers: config.mcp_servers.clone(),
            handshake_timeout: Duration::from_millis(config.handshake_timeout_ms),
            max_tool_runtime: Duration::from_millis(config.max_tool_runtime_ms),
            heartbeat_interval: HEARTBEAT_INTERVAL,
        }
    }
}

enum Outgoing {
    Line(String),
    Close,
}

/// Our answer to a request of the harness: `Err((code, message))` for a
/// JSON-RPC error.
type Reply = Result<Value, (i64, String)>;

/// A JSON-RPC error answer to one of our requests.
#[derive(Debug)]
struct RpcFailure {
    code: i64,
    message: String,
    /// kiro marks retryable server errors with `data.retryErrorType: TRANSIENT`.
    transient: bool,
}

/// Result of one of our requests. A dropped sender means the harness exited.
type Answer = Result<Value, RpcFailure>;

/// State shared by the client, the stdout reader and request handlers.
struct Shared {
    out: mpsc::UnboundedSender<Outgoing>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Answer>>>,
    next_id: AtomicU64,
    events: mpsc::Sender<CodexEventUpdate>,
    pid: String,
    session_id: Mutex<Option<String>>,
    usage: Mutex<RunUsage>,
    terminals: Arc<TerminalManager>,
    closing: AtomicBool,
    exited: AtomicBool,
    stderr_tail: Mutex<String>,
    /// Activity events by kind (run record).
    activity: Mutex<std::collections::BTreeMap<String, u64>>,
    /// Agent text since the last tool call: its latest answer.
    last_message: Mutex<String>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn truncate(s: &str, chars: usize) -> String {
    match s.char_indices().nth(chars) {
        Some((i, _)) => format!("{}...", &s[..i]),
        None => s.to_string(),
    }
}

impl Shared {
    fn send(&self, msg: Value) {
        let _ = self.out.send(Outgoing::Line(msg.to_string()));
    }

    fn request(&self, method: &str, params: Value) -> oneshot::Receiver<Answer> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        if !self.exited.load(Ordering::SeqCst) {
            locked(&self.pending).insert(id, tx);
            self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        }
        rx
    }

    fn resolve(&self, msg: &Value) {
        let Some(id) = msg.get("id").and_then(Value::as_u64) else {
            return;
        };
        let Some(tx) = locked(&self.pending).remove(&id) else {
            return;
        };
        let reply = match msg.get("error") {
            Some(err) => Err(RpcFailure {
                code: err
                    .get("code")
                    .and_then(Value::as_i64)
                    .unwrap_or(SERVER_ERROR),
                message: err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
                    .to_string(),
                transient: err
                    .pointer("/data/retryErrorType")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.eq_ignore_ascii_case("transient")),
            }),
            None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
        };
        let _ = tx.send(reply);
    }

    fn respond(&self, id: Value, reply: Reply) {
        let msg = match reply {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            }
        };
        self.send(msg);
    }

    fn event(&self, kind: &str, message: Option<String>) -> CodexEventUpdate {
        let session = locked(&self.session_id).clone();
        CodexEventUpdate {
            event_type: Some(kind.to_string()),
            message: message.map(|m| truncate(&m, MESSAGE_CHARS)),
            timestamp: Some(Utc::now()),
            pid: Some(self.pid.clone()),
            session_id: session.clone(),
            thread_id: session,
            credit_used: Some(locked(&self.usage).credit_used),
            ..CodexEventUpdate::default()
        }
    }

    async fn emit(&self, kind: &str, message: Option<String>) {
        *locked(&self.activity).entry(kind.to_string()).or_default() += 1;
        match kind {
            "agent_message_chunk" => {
                if let Some(m) = &message {
                    let mut last = locked(&self.last_message);
                    last.push_str(m);
                    if last.len() > LAST_MESSAGE_BYTES {
                        *last = super::run_record::tail(&last, LAST_MESSAGE_BYTES);
                    }
                }
            }
            "tool_call" => locked(&self.last_message).clear(),
            _ => {}
        }
        let update = self.event(kind, message);
        let _ = self.events.send(update).await;
    }
}

/// `session/request_permission`: always `allow_once`, never `allow_always`.
fn permission_outcome(params: &Value) -> Value {
    let options = params
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let pick = options
        .iter()
        .find(|o| o.get("kind").and_then(Value::as_str) == Some("allow_once"))
        .or_else(|| {
            options
                .iter()
                .find(|o| o.get("optionId").and_then(Value::as_str) == Some("allow_once"))
        })
        .and_then(|o| o.get("optionId").cloned());
    match pick {
        Some(option_id) => json!({"outcome": {"outcome": "selected", "optionId": option_id}}),
        None => {
            let offered = Value::Array(options);
            tracing::warn!(options = %offered, "permission request without allow_once; cancelling it");
            json!({"outcome": {"outcome": "cancelled"}})
        }
    }
}

async fn handle_request(shared: &Arc<Shared>, method: String, id: Value, params: Value) {
    match method.as_str() {
        "session/request_permission" => shared.respond(id, Ok(permission_outcome(&params))),
        "_kiro/terminal/shell_type" => shared.respond(id, Ok(json!({"shellType": "bash"}))),
        m if m.starts_with("terminal/") => {
            let shared = shared.clone();
            tokio::spawn(async move {
                if method == "terminal/create" && shared.closing.load(Ordering::SeqCst) {
                    shared.respond(id, Err((SERVER_ERROR, "run is shutting down".to_string())));
                    return;
                }
                let reply = match shared.terminals.handle(&method, &params).await {
                    Some(Ok(v)) => Ok(v),
                    Some(Err(e)) => Err((SERVER_ERROR, e.to_string())),
                    None => Err((METHOD_NOT_FOUND, format!("method not supported: {method}"))),
                };
                let activity = match (&reply, method.as_str()) {
                    (Ok(_), "terminal/create") => Some((
                        "terminal/create",
                        params
                            .get("command")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    )),
                    (Ok(exit), "terminal/wait_for_exit") => {
                        Some(("terminal/exit", Some(exit.to_string())))
                    }
                    _ => None,
                };
                shared.respond(id, reply);
                if let Some((kind, message)) = activity {
                    shared.emit(kind, message).await;
                }
            });
        }
        other => {
            tracing::warn!(method = %other, "unsupported request from harness");
            shared.respond(
                id,
                Err((METHOD_NOT_FOUND, format!("method not supported: {other}"))),
            );
        }
    }
}

fn text_of(update: &Value) -> Option<String> {
    update
        .get("content")
        .and_then(|c| c.get("text"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// `session/update`. Everything else the harness notifies (`_kiro/*`) is
/// not activity (design §5.2).
async fn handle_update(shared: &Arc<Shared>, params: &Value) {
    let Some(update) = params.get("update") else {
        return;
    };
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "agent_message_chunk" | "agent_thought_chunk" => shared.emit(kind, text_of(update)).await,
        "tool_call" => {
            let title = update
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let message = match update
                .get("rawInput")
                .and_then(|i| i.get("command"))
                .and_then(Value::as_str)
            {
                Some(cmd) => format!("{title}: {cmd}"),
                None => title.to_string(),
            };
            shared.emit(kind, Some(message)).await;
        }
        "tool_call_update" => {
            let status = update
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string);
            shared.emit(kind, status).await;
        }
        "plan" => shared.emit(kind, None).await,
        "session_info_update" => {
            let Some(meta) = update.get("_meta").and_then(|m| m.get("kiro")) else {
                return;
            };
            if let Some(pct) = meta.get("usagePercentage").and_then(Value::as_f64) {
                locked(&shared.usage).context_usage_percent = Some(pct);
            }
            match meta.get("kind").and_then(Value::as_str) {
                Some("turn_completion") => {
                    let credit: f64 = meta
                        .get("promptTurnSummaries")
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter(|s| s.get("unit").and_then(Value::as_str) == Some("credit"))
                                .filter_map(|s| s.get("usage").and_then(Value::as_f64))
                                .sum()
                        })
                        .unwrap_or(0.0);
                    locked(&shared.usage).credit_used += credit;
                    let status = meta
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    shared.emit("turn_completion", status).await;
                }
                Some("steering_inclusion") => {
                    if let Some(docs) = meta.get("steeringDocuments").and_then(Value::as_array) {
                        locked(&shared.usage).steering_documents = docs
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect();
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

async fn read_loop(shared: Arc<Shared>, stdout: ChildStdout) {
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            tracing::debug!(line = %truncate(line, MESSAGE_CHARS), "non-JSON line from harness");
            continue;
        };
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_string);
        match (method, msg.get("id").cloned()) {
            (None, Some(_)) => shared.resolve(&msg),
            (Some(method), Some(id)) => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                handle_request(&shared, method, id, params).await;
            }
            (Some(method), None) if method == "session/update" => {
                handle_update(&shared, msg.get("params").unwrap_or(&Value::Null)).await;
            }
            _ => {}
        }
    }
    shared.exited.store(true, Ordering::SeqCst);
    // Dropping the senders fails every pending request with "exited".
    locked(&shared.pending).clear();
}

async fn write_loop(stdin: ChildStdin, mut rx: mpsc::UnboundedReceiver<Outgoing>) {
    let mut w = tokio::io::BufWriter::new(stdin);
    while let Some(Outgoing::Line(line)) = rx.recv().await {
        let ok = w.write_all(line.as_bytes()).await.is_ok()
            && w.write_all(b"\n").await.is_ok()
            && w.flush().await.is_ok();
        if !ok {
            break;
        }
    }
    // `Close` or all senders gone: dropping the writer closes stdin.
}

async fn drain_stderr(shared: Arc<Shared>, stderr: ChildStderr) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        tracing::debug!(pid = %shared.pid, "harness stderr: {line}");
        let mut tail = locked(&shared.stderr_tail);
        tail.push_str(&line);
        tail.push('\n');
        if tail.len() > STDERR_TAIL_BYTES {
            let mut cut = tail.len() - STDERR_TAIL_BYTES;
            while !tail.is_char_boundary(cut) {
                cut += 1;
            }
            tail.drain(..cut);
        }
    }
}

async fn heartbeat(shared: Arc<Shared>, every: Duration) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    tick.tick().await;
    loop {
        tick.tick().await;
        let running = shared.terminals.running();
        if running > 0 {
            shared
                .emit(
                    "terminal/running",
                    Some(format!("{running} terminal command(s) running")),
                )
                .await;
        }
    }
}

/// One harness process and its ACP session.
pub struct AcpClient {
    child: Child,
    pgid: i32,
    shared: Arc<Shared>,
    registry: Arc<RunRegistry>,
    cancel: CancellationToken,
    tasks: Vec<JoinHandle<()>>,
    session_id: String,
    closed: bool,
}

impl AcpClient {
    /// Start the harness in its own process group and open a session
    /// (`initialize` + `session/new` within `handshake_timeout`).
    pub async fn start(
        opts: AcpOptions,
        events: mpsc::Sender<CodexEventUpdate>,
        cancel: CancellationToken,
    ) -> Result<Self, AcpError> {
        if !opts.cwd.is_dir() {
            return Err(AcpError::InvalidWorkspaceCwd);
        }
        tracing::info!(command = %opts.command, cwd = %opts.cwd.display(), "starting harness");
        let mut cmd = proxy_command_with_env("bash", &opts.env);
        cmd.args(["-lc", &opts.command])
            .current_dir(&opts.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut child = cmd.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => AcpError::NotFound,
            _ => AcpError::Io(e),
        })?;
        let pgid = child.id().ok_or_else(|| AcpError::ProcessExit {
            code: None,
            stderr: String::new(),
        })? as i32;
        let registry = Arc::new(RunRegistry::new(&opts.cwd));
        registry.add(pgid, "harness").await;
        let terminals = Arc::new(TerminalManager::new(
            opts.cwd.clone(),
            opts.env.clone(),
            opts.max_tool_runtime,
            registry.clone(),
        ));

        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            out: out_tx,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            events,
            pid: pgid.to_string(),
            session_id: Mutex::new(None),
            usage: Mutex::new(RunUsage::default()),
            terminals,
            closing: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            stderr_tail: Mutex::new(String::new()),
            activity: Mutex::new(Default::default()),
            last_message: Mutex::new(String::new()),
        });
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            kill_group(pgid);
            registry.remove(pgid);
            return Err(AcpError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "harness stdio not captured",
            )));
        };
        let tasks = vec![
            tokio::spawn(write_loop(stdin, out_rx)),
            tokio::spawn(read_loop(shared.clone(), stdout)),
            tokio::spawn(drain_stderr(shared.clone(), stderr)),
            tokio::spawn(heartbeat(shared.clone(), opts.heartbeat_interval)),
        ];
        tracing::info!(pid = pgid, "harness started");

        let mut client = Self {
            child,
            pgid,
            shared,
            registry,
            cancel: cancel.clone(),
            tasks,
            session_id: String::new(),
            closed: false,
        };
        let result = tokio::select! {
            r = tokio::time::timeout(opts.handshake_timeout, client.handshake(&opts)) => {
                r.unwrap_or(Err(AcpError::HandshakeTimeout(opts.handshake_timeout)))
            }
            _ = cancel.cancelled() => Err(AcpError::Cancelled),
        };
        match result {
            Ok(session_id) => {
                *locked(&client.shared.session_id) = Some(session_id.clone());
                client.session_id = session_id;
                client.shared.emit("session/started", None).await;
                Ok(client)
            }
            Err(e) => {
                client.shutdown().await;
                Err(e)
            }
        }
    }

    async fn handshake(&mut self, opts: &AcpOptions) -> Result<String, AcpError> {
        self.call(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": true
                },
                "clientInfo": {"name": "symphony", "version": env!("CARGO_PKG_VERSION")}
            }),
        )
        .await?;
        let session = self
            .call(
                "session/new",
                json!({"cwd": opts.cwd, "mcpServers": opts.mcp_servers}),
            )
            .await?;
        session
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| AcpError::Protocol {
                method: "session/new".to_string(),
                detail: "missing sessionId".to_string(),
            })
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, AcpError> {
        let reply = self.shared.request(method, params).await;
        self.reply(method, reply).await
    }

    async fn reply(
        &mut self,
        method: &str,
        reply: Result<Answer, oneshot::error::RecvError>,
    ) -> Result<Value, AcpError> {
        match reply {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(f)) => Err(AcpError::Rpc {
                method: method.to_string(),
                code: f.code,
                message: f.message,
                transient: f.transient,
            }),
            Err(_) => Err(self.exit_error().await),
        }
    }

    async fn exit_error(&mut self) -> AcpError {
        let code = tokio::time::timeout(Duration::from_secs(2), self.child.wait())
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|s| s.code());
        AcpError::ProcessExit {
            code,
            stderr: locked(&self.shared.stderr_tail).trim().to_string(),
        }
    }

    /// Send the run's single prompt and wait for its `stopReason`. On
    /// cancellation the whole run is shut down (design §5.4).
    pub async fn prompt(&mut self, text: &str) -> Result<StopReason, AcpError> {
        let rx = self.shared.request(
            "session/prompt",
            json!({
                "sessionId": self.session_id,
                "prompt": [{"type": "text", "text": text}]
            }),
        );
        let cancel = self.cancel.clone();
        let reply = tokio::select! {
            r = rx => r,
            _ = cancel.cancelled() => {
                tracing::info!(pid = self.pgid, "run cancelled; shutting down harness");
                self.shutdown().await;
                return Err(AcpError::Cancelled);
            }
        };
        let result = self.reply("session/prompt", reply).await?;
        let reason = result
            .get("stopReason")
            .and_then(Value::as_str)
            .ok_or_else(|| AcpError::Protocol {
                method: "session/prompt".to_string(),
                detail: "missing stopReason".to_string(),
            })?;
        Ok(StopReason::parse(reason))
    }

    /// End the run: `session/cancel`, end every terminal command's process
    /// group, close stdin, give the harness [`SHUTDOWN_GRACE`] to exit, then
    /// end its process group.
    pub async fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        // `closed` is only set at the end: if this future is dropped midway
        // (worker task aborted), `Drop` still ends every process group.
        self.shared.closing.store(true, Ordering::SeqCst);
        if !self.session_id.is_empty() {
            self.shared.send(json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": {"sessionId": self.session_id}
            }));
        }
        self.shared.terminals.kill_all();
        let _ = self.shared.out.send(Outgoing::Close);
        if tokio::time::timeout(SHUTDOWN_GRACE, self.child.wait())
            .await
            .is_err()
        {
            tracing::warn!(
                pid = self.pgid,
                "harness did not exit in time; killing its process group"
            );
        }
        // Also ends what the harness left behind in its group (MCP servers).
        kill_group(self.pgid);
        let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
        self.registry.remove(self.pgid);
        for task in self.tasks.drain(..) {
            task.abort();
        }
        self.closed = true;
        tracing::info!(pid = self.pgid, "harness stopped");
    }

    /// Process (group) id of the harness.
    pub fn pid(&self) -> u32 {
        self.pgid as u32
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn usage(&self) -> RunUsage {
        locked(&self.shared.usage).clone()
    }

    /// Terminal commands ended by `max_tool_runtime_ms`.
    pub fn timed_out_commands(&self) -> Vec<TimedOutCommand> {
        self.shared.terminals.timed_out()
    }

    /// Terminal commands that finished, oldest first.
    pub fn command_history(&self) -> Vec<super::run_record::CommandRecord> {
        self.shared.terminals.history()
    }

    /// Activity events by kind and the agent's latest answer.
    pub fn activity(&self) -> (std::collections::BTreeMap<String, u64>, Option<String>) {
        let last = locked(&self.shared.last_message).clone();
        (
            locked(&self.shared.activity).clone(),
            Some(last).filter(|m| !m.is_empty()),
        )
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        if !self.closed {
            self.shared.closing.store(true, Ordering::SeqCst);
            self.shared.terminals.kill_all();
            kill_group(self.pgid);
            self.registry.remove(self.pgid);
        }
        for task in &self.tasks {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::terminal::{group_alive, RUN_REGISTRY_PATH};

    const FAKE_SERVER: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/fake_acp_server.py"
    );

    struct Fake {
        dir: tempfile::TempDir,
    }

    impl Fake {
        fn ws(&self) -> PathBuf {
            self.dir.path().join("ws")
        }

        fn record(&self) -> Vec<Value> {
            std::fs::read_to_string(self.dir.path().join("record.jsonl"))
                .unwrap_or_default()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        }

        /// Replies the client sent to requests of the fake agent.
        fn reply(&self, method: &str) -> Value {
            self.record()
                .into_iter()
                .find(|r| r["kind"] == "reply" && r["msg"]["method"] == method)
                .map(|r| r["msg"]["reply"].clone())
                .unwrap_or_else(|| panic!("no reply to {method}"))
        }

        /// Messages the client sent with `method`.
        fn received(&self, method: &str) -> Vec<Value> {
            self.record()
                .into_iter()
                .filter(|r| r["kind"] == "in" && r["msg"]["method"] == method)
                .map(|r| r["msg"].clone())
                .collect()
        }
    }

    fn fake_with_env(script: Value, env: Vec<(String, String)>) -> (Fake, AcpOptions) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("ws")).unwrap();
        let script_path = dir.path().join("script.json");
        std::fs::write(&script_path, script.to_string()).unwrap();
        let mut env = env;
        env.push(("FAKE_ACP_SCRIPT".into(), script_path.display().to_string()));
        env.push((
            "FAKE_ACP_RECORD".into(),
            dir.path().join("record.jsonl").display().to_string(),
        ));
        let opts = AcpOptions {
            command: format!("python3 '{FAKE_SERVER}'"),
            cwd: dir.path().join("ws"),
            env,
            mcp_servers: Vec::new(),
            handshake_timeout: Duration::from_secs(20),
            max_tool_runtime: Duration::from_secs(30),
            heartbeat_interval: HEARTBEAT_INTERVAL,
        };
        (Fake { dir }, opts)
    }

    fn fake(script: Value) -> (Fake, AcpOptions) {
        let env = crate::agent::harness_env::current_harness_env(&[(
            "SYMPHONY_RUN_ID".to_string(),
            "run-1".to_string(),
        )]);
        fake_with_env(script, env)
    }

    async fn start(opts: AcpOptions) -> (AcpClient, mpsc::Receiver<CodexEventUpdate>) {
        let (tx, rx) = mpsc::channel(1024);
        let client = AcpClient::start(opts, tx, CancellationToken::new())
            .await
            .unwrap();
        (client, rx)
    }

    fn kinds(rx: &mut mpsc::Receiver<CodexEventUpdate>) -> Vec<String> {
        let mut v = Vec::new();
        while let Ok(e) = rx.try_recv() {
            v.push(e.event_type.unwrap_or_default());
        }
        v
    }

    async fn gone(pgid: i32) -> bool {
        for _ in 0..60 {
            if !group_alive(pgid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    fn terminal_groups(ws: &Path) -> Vec<i32> {
        RunRegistry::new(ws)
            .entries()
            .into_iter()
            .filter(|g| g.kind == "terminal")
            .map(|g| g.pgid)
            .collect()
    }

    #[tokio::test]
    async fn handshake_declares_terminals_and_answers_shell_type() {
        let (fake, opts) = fake(json!({}));
        let (mut client, mut rx) = start(opts).await;
        assert_eq!(client.session_id(), "sess_fake");

        let init = &fake.received("initialize")[0]["params"];
        assert_eq!(init["protocolVersion"], json!(1));
        assert_eq!(init["clientCapabilities"]["terminal"], json!(true));
        assert_eq!(
            init["clientCapabilities"]["fs"],
            json!({"readTextFile": false, "writeTextFile": false})
        );
        let new = &fake.received("session/new")[0]["params"];
        assert_eq!(new["cwd"], json!(fake.ws().display().to_string()));
        assert_eq!(new["mcpServers"], json!([]));
        assert_eq!(
            fake.reply("_kiro/terminal/shell_type")["result"],
            json!({"shellType": "bash"})
        );

        let started = rx.try_recv().unwrap();
        assert_eq!(started.event_type.as_deref(), Some("session/started"));
        assert_eq!(started.session_id.as_deref(), Some("sess_fake"));
        assert_eq!(started.pid, Some(client.pid().to_string()));
        let harness = RunRegistry::new(&fake.ws()).entries();
        assert_eq!(harness.len(), 1);
        assert_eq!(harness[0].kind, "harness");
        assert_eq!(harness[0].pgid, client.pid() as i32);
        client.shutdown().await;
    }

    #[tokio::test]
    async fn prompt_returns_stop_reason_and_forwards_only_activity() {
        let (fake, opts) = fake(json!({"prompt": [
            {"notify": "_kiro/mcp/status", "params": {"servers": []}},
            {"notify": "_kiro/tools/didChange", "params": {}},
            {"update": {"sessionUpdate": "session_info_update",
                        "_meta": {"kiro": {"kind": "display_error", "message": "mcp failed"}}}},
            {"update": {"sessionUpdate": "available_commands_update", "availableCommands": []}},
            {"update": {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "thinking"}}},
            {"update": {"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Run Command",
                        "status": "pending", "rawInput": {"command": "cargo test"}}},
            {"update": {"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed"}},
            {"update": {"sessionUpdate": "plan", "entries": []}},
            {"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "done"}},
             "session": "sess_subagent"},
            {"stop": "max_turn_requests"}
        ]}));
        let (mut client, mut rx) = start(opts).await;
        rx.try_recv().unwrap(); // session/started
        let stop = client.prompt("Fix #1").await.unwrap();
        assert_eq!(stop, StopReason::MaxTurnRequests);
        assert_eq!(
            fake.received("session/prompt")[0]["params"],
            json!({"sessionId": "sess_fake", "prompt": [{"type": "text", "text": "Fix #1"}]})
        );
        let mut events = Vec::new();
        while let Ok(e) = rx.try_recv() {
            events.push(e);
        }
        let kinds: Vec<_> = events
            .iter()
            .map(|e| e.event_type.clone().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "agent_thought_chunk",
                "tool_call",
                "tool_call_update",
                "plan",
                "agent_message_chunk"
            ]
        );
        assert_eq!(
            events[1].message.as_deref(),
            Some("Run Command: cargo test")
        );
        assert_eq!(events[4].message.as_deref(), Some("done"));
        assert_eq!(client.activity().1.as_deref(), Some("done"));
        client.shutdown().await;
    }

    #[tokio::test]
    async fn permission_requests_get_allow_once() {
        let (fake, opts) = fake(json!({"prompt": [
            {"request": "session/request_permission", "params": {
                "toolCall": {"toolCallId": "t1"},
                "options": [
                    {"optionId": "always", "name": "Always", "kind": "allow_always"},
                    {"optionId": "once", "name": "Once", "kind": "allow_once"},
                    {"optionId": "no", "name": "No", "kind": "reject_once"}
                ]}},
            {"stop": "end_turn"}
        ]}));
        let (mut client, _rx) = start(opts).await;
        assert_eq!(client.prompt("go").await.unwrap(), StopReason::EndTurn);
        assert_eq!(
            fake.reply("session/request_permission")["result"],
            json!({"outcome": {"outcome": "selected", "optionId": "once"}})
        );
        client.shutdown().await;
    }

    #[tokio::test]
    async fn unknown_agent_requests_get_method_not_found() {
        let (fake, opts) = fake(json!({"prompt": [
            {"request": "_kiro/auth/getAccessToken", "params": {}},
            {"stop": "end_turn"}
        ]}));
        let (mut client, _rx) = start(opts).await;
        client.prompt("go").await.unwrap();
        assert_eq!(
            fake.reply("_kiro/auth/getAccessToken")["error"]["code"],
            json!(-32601)
        );
        client.shutdown().await;
    }

    #[tokio::test]
    async fn credit_is_summed_and_context_is_recorded() {
        let ws_doc = "file:///placeholder/AGENTS.md";
        let (_fake, opts) = fake(json!({"prompt": [
            {"update": {"sessionUpdate": "session_info_update", "_meta": {"kiro": {
                "kind": "steering_inclusion",
                "steeringDocuments": [ws_doc, "file:///Users/x/.kiro/steering/Mine%20Too.md"]}}}},
            {"update": {"sessionUpdate": "session_info_update", "_meta": {"kiro": {
                "kind": "context_usage", "usagePercentage": 3.5, "contextUsage": {"usagePercentage": 3.5}}}}},
            {"update": {"sessionUpdate": "session_info_update", "_meta": {"kiro": {
                "kind": "turn_completion", "status": "success",
                "promptTurnSummaries": [{"unit": "credit", "usage": 0.25}]}}}},
            {"update": {"sessionUpdate": "session_info_update", "_meta": {"kiro": {
                "kind": "turn_completion", "status": "success",
                "promptTurnSummaries": [{"unit": "credit", "usage": 0.5}, {"unit": "other", "usage": 9}]}}},
             "session": "sess_subagent"},
            {"stop": "end_turn"}
        ]}));
        let (mut client, mut rx) = start(opts).await;
        client.prompt("go").await.unwrap();
        let usage = client.usage();
        assert!((usage.credit_used - 0.75).abs() < 1e-9, "{usage:?}");
        assert_eq!(usage.context_usage_percent, Some(3.5));
        assert_eq!(
            usage.documents_outside(Path::new("/placeholder")),
            vec!["file:///Users/x/.kiro/steering/Mine%20Too.md".to_string()]
        );
        let mut last_credit = None;
        let mut completions = 0;
        while let Ok(e) = rx.try_recv() {
            if e.event_type.as_deref() == Some("turn_completion") {
                completions += 1;
                last_credit = e.credit_used;
            }
        }
        assert_eq!(completions, 2);
        assert!((last_credit.unwrap() - 0.75).abs() < 1e-9);
        client.shutdown().await;
    }

    #[tokio::test]
    async fn terminal_requests_run_commands_with_the_run_env() {
        let (fake, opts) = fake(json!({"prompt": [
            {"request": "terminal/create", "params": {"command": "echo hi-$SYMPHONY_RUN_ID; pwd"}, "save": "t"},
            {"request": "terminal/wait_for_exit", "params": {"terminalId": "$t.terminalId"}},
            {"request": "terminal/output", "params": {"terminalId": "$t.terminalId"}},
            {"request": "terminal/release", "params": {"terminalId": "$t.terminalId"}},
            {"stop": "end_turn"}
        ]}));
        let ws = fake.ws();
        let (mut client, mut rx) = start(opts).await;
        client.prompt("go").await.unwrap();
        assert_eq!(
            fake.reply("terminal/wait_for_exit")["result"],
            json!({"exitCode": 0, "signal": null})
        );
        let output = fake.reply("terminal/output")["result"]["output"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(output.contains("hi-run-1"), "{output}");
        assert!(
            output.contains(ws.file_name().unwrap().to_str().unwrap()),
            "{output}"
        );
        assert_eq!(fake.reply("terminal/release")["result"], json!({}));
        let kinds = kinds(&mut rx);
        assert!(kinds.contains(&"terminal/create".to_string()), "{kinds:?}");
        assert!(kinds.contains(&"terminal/exit".to_string()), "{kinds:?}");
        let history = client.command_history();
        assert_eq!(history.len(), 1);
        assert!(history[0].output_tail.contains("hi-run-1"));
        let (activity, _) = client.activity();
        assert_eq!(activity.get("terminal/create"), Some(&1));
        client.shutdown().await;
    }

    #[tokio::test]
    async fn heartbeat_is_sent_while_a_terminal_command_runs() {
        let (_fake, mut opts) = fake(json!({"prompt": [
            {"request": "terminal/create", "params": {"command": "sleep 1"}, "save": "t"},
            {"request": "terminal/wait_for_exit", "params": {"terminalId": "$t.terminalId"}},
            {"sleep": 0.5},
            {"stop": "end_turn"}
        ]}));
        opts.heartbeat_interval = Duration::from_millis(100);
        let (mut client, mut rx) = start(opts).await;
        client.prompt("go").await.unwrap();
        let kinds = kinds(&mut rx);
        let beats = kinds.iter().filter(|k| *k == "terminal/running").count();
        assert!((5..=12).contains(&beats), "{beats} heartbeats: {kinds:?}");
        client.shutdown().await;
    }

    #[tokio::test]
    async fn harness_env_is_exactly_the_given_env() {
        let env = vec![
            ("PATH".to_string(), std::env::var("PATH").unwrap()),
            ("HOME".to_string(), std::env::var("HOME").unwrap()),
            ("SYMPHONY_RUN_ID".to_string(), "run-2".to_string()),
        ];
        let (fake, opts) = fake_with_env(
            json!({"record_env": ["SYMPHONY_RUN_ID", "CARGO_PKG_NAME"]}),
            env,
        );
        assert!(std::env::var("CARGO_PKG_NAME").is_ok());
        let (mut client, _rx) = start(opts).await;
        let recorded = fake
            .record()
            .into_iter()
            .find(|r| r["kind"] == "env")
            .unwrap();
        assert_eq!(
            recorded["msg"],
            json!({"SYMPHONY_RUN_ID": "run-2", "CARGO_PKG_NAME": null})
        );
        client.shutdown().await;
    }

    #[tokio::test]
    async fn harness_exit_fails_the_prompt_and_shutdown_ends_its_commands() {
        let (fake, opts) = fake(json!({"prompt": [
            {"request": "terminal/create", "params": {"command": "sleep 305"}},
            {"exit": 3}
        ]}));
        let ws = fake.ws();
        let (mut client, _rx) = start(opts).await;
        let err = client.prompt("go").await.unwrap_err();
        assert!(
            matches!(err, AcpError::ProcessExit { code: Some(3), .. }),
            "{err:?}"
        );
        let groups = terminal_groups(&ws);
        assert_eq!(groups.len(), 1);
        client.shutdown().await;
        assert!(
            gone(groups[0]).await,
            "terminal command outlived the harness"
        );
        assert!(!ws.join(RUN_REGISTRY_PATH).exists());
    }

    #[tokio::test]
    async fn command_over_runtime_limit_is_ended_and_the_run_continues() {
        let (fake, mut opts) = fake(json!({"prompt": [
            {"request": "terminal/create", "params": {"command": "sleep 306"}, "save": "t"},
            {"request": "terminal/wait_for_exit", "params": {"terminalId": "$t.terminalId"}},
            {"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "it timed out"}}},
            {"stop": "end_turn"}
        ]}));
        opts.max_tool_runtime = Duration::from_millis(500);
        let (mut client, _rx) = start(opts).await;
        assert_eq!(client.prompt("go").await.unwrap(), StopReason::EndTurn);
        assert_eq!(
            fake.reply("terminal/wait_for_exit")["result"],
            json!({"exitCode": null, "signal": "SIGKILL"})
        );
        let timed_out = client.timed_out_commands();
        assert_eq!(timed_out.len(), 1);
        assert_eq!(timed_out[0].command, "sleep 306");
        client.shutdown().await;
    }

    #[tokio::test]
    async fn transient_prompt_errors_are_marked() {
        let (_fake, opts) = fake(json!({"prompt": [{"error": {
            "code": -32000,
            "message": "Your connection was interrupted. Please try again in a moment.",
            "data": {"errorType": "ServerConnectionResetError", "retryErrorType": "TRANSIENT"}
        }}]}));
        let (mut client, _rx) = start(opts).await;
        let err = client.prompt("go").await.unwrap_err();
        assert!(err.is_transient(), "{err:?}");
        assert!(!err.is_login_lost());
        client.shutdown().await;
    }

    #[tokio::test]
    async fn session_new_error_is_reported() {
        let (fake, opts) =
            fake(json!({"new_error": {"code": -32000, "message": "You are not logged in"}}));
        let ws = fake.ws();
        let (tx, _rx) = mpsc::channel(16);
        let err = AcpClient::start(opts, tx, CancellationToken::new())
            .await
            .err()
            .unwrap();
        match err {
            ref e @ AcpError::Rpc {
                ref method,
                code,
                ref message,
                transient,
            } => {
                assert!(!transient);
                assert!(e.is_login_lost());
                assert_eq!(method, "session/new");
                assert_eq!(code, -32000);
                assert!(message.contains("not logged in"));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(!ws.join(RUN_REGISTRY_PATH).exists());
    }

    #[tokio::test]
    async fn handshake_timeout_kills_the_harness() {
        let (fake, mut opts) = fake(json!({"init_delay": 30}));
        opts.handshake_timeout = Duration::from_millis(500);
        let ws = fake.ws();
        let (tx, _rx) = mpsc::channel(16);
        let started = std::time::Instant::now();
        let err = AcpClient::start(opts, tx, CancellationToken::new())
            .await
            .err()
            .unwrap();
        assert!(matches!(err, AcpError::HandshakeTimeout(_)), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(!ws.join(RUN_REGISTRY_PATH).exists());
    }

    #[tokio::test]
    async fn cancel_ends_terminal_commands_and_the_harness_group() {
        let (fake, opts) = fake(json!({"prompt": [
            {"spawn": ["sleep", "301"]},
            {"background": [{"request": "terminal/create", "params": {"command": "sleep 302"}}]},
            {"wait_cancel": 30},
            {"stop": "cancelled"}
        ]}));
        let ws = fake.ws();
        let cancel = CancellationToken::new();
        let (tx, mut rx) = mpsc::channel(256);
        let mut client = AcpClient::start(opts, tx, cancel.clone()).await.unwrap();
        let harness = client.pid() as i32;
        let watch_ws = ws.clone();
        let watcher = tokio::spawn(async move {
            while let Some(e) = rx.recv().await {
                if e.event_type.as_deref() == Some("terminal/create") {
                    break;
                }
            }
            let groups = terminal_groups(&watch_ws);
            cancel.cancel();
            groups
        });
        let err = client.prompt("go").await.unwrap_err();
        assert!(matches!(err, AcpError::Cancelled), "{err:?}");
        let groups = watcher.await.unwrap();
        assert_eq!(groups.len(), 1);
        assert!(gone(groups[0]).await, "terminal command still running");
        assert!(gone(harness).await, "harness group still running");
        assert_eq!(fake.received("session/cancel").len(), 1);
        let spawned = fake
            .record()
            .into_iter()
            .find(|r| r["kind"] == "spawned")
            .unwrap()["msg"]
            .as_i64()
            .unwrap() as i32;
        let mut alive = true;
        for _ in 0..60 {
            // SAFETY: signal 0 only checks for existence. A killed child is
            // briefly a zombie until launchd reaps it.
            alive = unsafe { libc::kill(spawned, 0) } == 0;
            if !alive {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!alive, "harness child survived");
        assert!(!ws.join(RUN_REGISTRY_PATH).exists());
    }

    #[tokio::test]
    async fn shutdown_and_drop_end_leftover_terminal_commands() {
        for use_drop in [false, true] {
            let (fake, opts) = fake(json!({"prompt": [
                {"request": "terminal/create", "params": {"command": "sleep 303"}},
                {"stop": "end_turn"}
            ]}));
            let ws = fake.ws();
            let (mut client, _rx) = start(opts).await;
            client.prompt("go").await.unwrap();
            let harness = client.pid() as i32;
            let groups = terminal_groups(&ws);
            assert_eq!(groups.len(), 1);
            assert!(group_alive(groups[0]));
            let started = std::time::Instant::now();
            if use_drop {
                drop(client);
            } else {
                client.shutdown().await;
                // The fake exits on stdin close, well before the grace period.
                assert!(
                    started.elapsed() < SHUTDOWN_GRACE,
                    "{:?}",
                    started.elapsed()
                );
            }
            assert!(
                gone(groups[0]).await,
                "terminal command still running (drop={use_drop})"
            );
            assert!(
                gone(harness).await,
                "harness still running (drop={use_drop})"
            );
            assert!(!ws.join(RUN_REGISTRY_PATH).exists());
        }
    }

    #[tokio::test]
    async fn abort_during_shutdown_still_ends_the_harness_group() {
        // The harness ignores stdin close for 30s, so shutdown waits in its
        // grace period when the worker task is aborted.
        let (fake, opts) = fake(json!({"linger": 30, "prompt": [{"stop": "end_turn"}]}));
        let ws = fake.ws();
        let (mut client, _rx) = start(opts).await;
        client.prompt("go").await.unwrap();
        let harness = client.pid() as i32;
        let task = tokio::spawn(async move { client.shutdown().await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        task.abort();
        let _ = task.await;
        assert!(gone(harness).await, "harness survived an aborted shutdown");
        assert!(!ws.join(RUN_REGISTRY_PATH).exists());
    }

    #[test]
    fn stop_reasons_round_trip() {
        for s in [
            "end_turn",
            "max_tokens",
            "max_turn_requests",
            "refusal",
            "cancelled",
            "weird",
        ] {
            assert_eq!(StopReason::parse(s).as_str(), s);
        }
    }
}

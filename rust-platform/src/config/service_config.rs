//! Service Configuration — typed runtime config derived from WORKFLOW.md front matter.
//!
//! Resolves $VAR environment variables, applies defaults, expands paths,
//! and validates the configuration for dispatch readiness.
//!
//! SPEC reference: Section 4.1.3, Section 6.1-6.4

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_yaml::Value as YamlValue;
use thiserror::Error;

use super::repos::{parse_repos, RepoSpec};
use super::workflow_loader::WorkflowDefinition;

/// Tracker kind enumeration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackerKind {
    Linear,
    GitHub,
    GitLab,
    Gitea,
}

/// Hooks configuration (SPEC Section 5.3.4).
#[derive(Debug, Clone)]
pub struct HooksConfig {
    pub after_create: Option<String>,
    pub before_run: Option<String>,
    pub after_run: Option<String>,
    pub before_remove: Option<String>,
    pub timeout_ms: u64,
}

/// Workspace garbage-collection configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceGcConfig {
    pub gc_interval_ms: u64,
    pub gc_retention_ms: u64,
    pub gc_batch_size: usize,
    pub gc_cycle_timeout_ms: u64,
}

impl Default for WorkspaceGcConfig {
    fn default() -> Self {
        Self {
            gc_interval_ms: 300_000,
            gc_retention_ms: 3_600_000,
            gc_batch_size: 10,
            gc_cycle_timeout_ms: 120_000,
        }
    }
}

impl Default for HooksConfig {
    fn default() -> Self {
        Self {
            after_create: None,
            before_run: None,
            after_run: None,
            before_remove: None,
            timeout_ms: 60_000,
        }
    }
}

/// kiro-cli harness configuration (`agent.*`, design §5.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessConfig {
    /// Command started with `bash -lc` in the workspace (ACP over stdio).
    pub command: String,
    /// No activity for this long, with no terminal command running, is a stall.
    /// `<= 0` disables stall detection.
    pub stall_timeout_ms: i64,
    /// Upper bound for one client-terminal command (design §5.4).
    pub max_tool_runtime_ms: u64,
    /// Deadline for `initialize` + `session/new`.
    pub handshake_timeout_ms: u64,
    /// Consecutive failures of one stage group before `symphony/failed`.
    pub max_consecutive_failures: u32,
    /// Consecutive runs without progress that count as one failure.
    pub max_no_progress_runs: u32,
    /// Checks the kiro-cli login while dispatch is paused (design §5.6).
    pub login_check_command: String,
    /// Project MCP servers, passed as `mcpServers` of `session/new`
    /// (design §5.1, decision 36). Entries without a `name` are dropped.
    pub mcp_servers: Vec<serde_json::Value>,
}

pub const DEFAULT_HARNESS_COMMAND: &str = "kiro-cli acp --agent-engine v3 --auth-method cli";
pub const DEFAULT_LOGIN_CHECK_COMMAND: &str = "kiro-cli whoami";

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            command: DEFAULT_HARNESS_COMMAND.to_string(),
            stall_timeout_ms: 300_000,
            max_tool_runtime_ms: 14_400_000,
            handshake_timeout_ms: 120_000,
            max_consecutive_failures: 3,
            max_no_progress_runs: 3,
            login_check_command: DEFAULT_LOGIN_CHECK_COMMAND.to_string(),
            mcp_servers: Vec::new(),
        }
    }
}

/// Approval gates (design §3.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateConfig {
    /// Check approvals before every dispatch. `false` is for development
    /// only: every gate counts as waived.
    pub enforce: bool,
    /// Labels that waive G1–G3 when a G3 approver adds them (`hotfix`).
    pub fast_labels: Vec<String>,
    /// Paths (besides the defaults) whose change needs Merge Review:
    /// verification entry point, coverage configuration (design §6.2).
    pub protected_paths: Vec<String>,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            enforce: true,
            fast_labels: Vec::new(),
            protected_paths: Vec::new(),
        }
    }
}

/// Typed runtime configuration (SPEC Section 4.1.3 + Section 6.4).
/// Single-repo checkout source (self-verification design §4.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingleRepoSpec {
    pub slug: String,
    pub default_branch: String,
}

#[derive(Debug, Clone)]
pub struct ServiceConfig {
    // -- tracker --
    pub tracker_kind: TrackerKind,
    pub tracker_endpoint: String,
    pub tracker_api_key: String,
    pub tracker_project_slug: String,
    pub active_states: Vec<String>,
    pub terminal_states: Vec<String>,
    pub workflow_labels: Vec<String>,

    // -- polling --
    pub poll_interval_ms: u64,

    // -- workspace --
    pub workspace_root: PathBuf,
    pub workspace_gc: WorkspaceGcConfig,
    /// Multi-repo workspace entries; empty = legacy single-repo mode.
    pub workspace_repos: Vec<RepoSpec>,
    /// Single-repo checkout source (`workspace.slug` / `workspace.default_branch`).
    /// When set, Symphony prepares the repository at the workspace root
    /// (`single_root` layout) before Codex starts.
    pub workspace_single_repo: Option<SingleRepoSpec>,

    // -- validation --
    /// Deterministic validation gate (`validation.gate`, default off).
    pub validation_gate: bool,
    /// Standard verification entry of the project (`verify.command`),
    /// written into the fallback rules when a repository has no AGENTS.md.
    pub verify_command: Option<String>,

    // -- hooks --
    pub hooks: HooksConfig,

    // -- agent --
    pub max_concurrent_agents: usize,
    pub max_retry_backoff_ms: u64,
    pub max_concurrent_agents_by_state: HashMap<String, usize>,
    pub blocker_check_states: Vec<String>,

    // -- harness (kiro-cli) --
    pub harness: HarnessConfig,
    pub gate: GateConfig,

    // -- extensions --
    pub server_port: Option<u16>,
    pub ssh_hosts: Vec<String>,
    pub max_concurrent_agents_per_host: Option<usize>,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            tracker_kind: TrackerKind::Linear,
            tracker_endpoint: "https://api.linear.app/graphql".to_string(),
            tracker_api_key: String::new(),
            tracker_project_slug: String::new(),
            active_states: vec!["Todo".to_string(), "In Progress".to_string()],
            terminal_states: vec![
                "Closed".to_string(),
                "Cancelled".to_string(),
                "Canceled".to_string(),
                "Duplicate".to_string(),
                "Done".to_string(),
            ],
            workflow_labels: default_workflow_labels(),
            poll_interval_ms: 30_000,
            workspace_root: std::env::temp_dir().join("symphony_workspaces"),
            workspace_gc: WorkspaceGcConfig::default(),
            workspace_repos: Vec::new(),
            workspace_single_repo: None,
            validation_gate: false,
            verify_command: None,
            hooks: HooksConfig::default(),
            max_concurrent_agents: 10,
            max_retry_backoff_ms: 300_000,
            max_concurrent_agents_by_state: HashMap::new(),
            blocker_check_states: vec!["todo".to_string()],
            harness: HarnessConfig::default(),
            gate: GateConfig::default(),
            server_port: None,
            ssh_hosts: Vec::new(),
            max_concurrent_agents_per_host: None,
        }
    }
}

fn default_workflow_labels() -> Vec<String> {
    vec!["Backlog".to_string(), "Human Review".to_string()]
}

/// Errors from service config parsing.
#[derive(Debug, Error)]
pub enum ServiceConfigError {
    #[error("missing environment variable: ${0}")]
    MissingEnvVar(String),

    #[error("invalid configuration value: {field} — {detail}")]
    InvalidValue { field: String, detail: String },

    #[error("missing required field: {0}")]
    MissingField(String),

    #[error("unsupported tracker kind: {0}")]
    UnsupportedTrackerKind(String),

    #[error("dispatch preflight validation failed: {0}")]
    ValidationFailed(String),
}

impl ServiceConfig {
    /// Build a typed ServiceConfig from a WorkflowDefinition.
    ///
    /// `workflow_dir` is the directory containing WORKFLOW.md, used for
    /// resolving relative paths.
    pub fn from_workflow(
        workflow: &WorkflowDefinition,
        workflow_dir: &Path,
    ) -> Result<Self, ServiceConfigError> {
        let config = &workflow.config;

        // -- tracker section --
        let tracker = get_section(config, "tracker");
        let tracker_kind = parse_tracker_kind(&tracker)?;
        let tracker_endpoint = get_string_or_default(
            &tracker,
            "endpoint",
            default_endpoint_for_kind(&tracker_kind),
        );
        let tracker_api_key = resolve_tracker_api_key(&tracker, &tracker_kind)?;
        let tracker_project_slug = get_string_or_default(&tracker, "project_slug", String::new());
        let active_states = get_string_list_or_default(
            &tracker,
            "active_states",
            vec!["Todo".to_string(), "In Progress".to_string()],
        );
        let terminal_states = get_string_list_or_default(
            &tracker,
            "terminal_states",
            vec![
                "Closed".to_string(),
                "Cancelled".to_string(),
                "Canceled".to_string(),
                "Duplicate".to_string(),
                "Done".to_string(),
            ],
        );
        let mut workflow_labels =
            get_string_list_or_default(&tracker, "workflow_labels", default_workflow_labels());
        // GitLab runs the requirement lifecycle with fixed stage labels
        // (design §3.1); configured state lists cannot change them.
        let active_states = if tracker_kind == TrackerKind::GitLab {
            let stages = crate::stage::dispatch_labels();
            if tracker.contains_key("active_states") && active_states != stages {
                tracing::warn!(
                    configured = ?active_states,
                    used = ?stages,
                    "tracker.active_states is ignored for GitLab; stage labels are fixed"
                );
            }
            for label in crate::stage::waiting_labels() {
                if !workflow_labels.iter().any(|l| l == &label) {
                    workflow_labels.push(label);
                }
            }
            stages
        } else {
            active_states
        };

        // -- polling section --
        let polling = get_section(config, "polling");
        let poll_interval_ms = get_u64_or_default(&polling, "interval_ms", 30_000);

        // -- workspace section --
        let workspace = get_section(config, "workspace");
        let workspace_root = resolve_workspace_root(&workspace, workflow_dir);
        let workspace_gc = parse_workspace_gc(&workspace);

        // -- hooks section --
        let hooks_section = get_section(config, "hooks");
        let hooks = parse_hooks(&hooks_section);
        let workspace_repos = parse_repos(
            &workspace,
            &tracker_project_slug,
            hooks.after_create.as_deref(),
        )?;

        let workspace_single_repo = match (
            get_optional_string(&workspace, "slug").filter(|v| !v.trim().is_empty()),
            get_optional_string(&workspace, "default_branch").filter(|v| !v.trim().is_empty()),
        ) {
            (Some(slug), Some(branch)) if !slug.is_empty() && !branch.is_empty() => {
                if !workspace_repos.is_empty() {
                    return Err(ServiceConfigError::InvalidValue {
                        field: "workspace.slug".to_string(),
                        detail: "workspace.slug cannot be combined with workspace.repos"
                            .to_string(),
                    });
                }
                if hooks
                    .after_create
                    .as_deref()
                    .is_some_and(crate::config::repos::clones_into_workspace_root)
                {
                    return Err(ServiceConfigError::InvalidValue {
                        field: "hooks.after_create".to_string(),
                        detail: "Symphony already checks the repository out at the workspace root \
                                 (workspace.slug); after_create must not clone into `.`"
                            .to_string(),
                    });
                }
                Some(SingleRepoSpec {
                    slug,
                    default_branch: branch,
                })
            }
            (None, None) => None,
            _ => {
                return Err(ServiceConfigError::InvalidValue {
                    field: "workspace.slug".to_string(),
                    detail: "workspace.slug and workspace.default_branch must be set together"
                        .to_string(),
                })
            }
        };

        let validation = get_section(config, "validation");
        let validation_gate = matches!(validation.get("gate"), Some(YamlValue::Bool(true)));
        // Project's standard verification entry for the fallback rules (design §7.1).
        let verify_command = match get_section(config, "verify").get("command") {
            Some(YamlValue::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
            _ => None,
        };

        // -- agent section --
        let agent = get_section(config, "agent");
        let max_concurrent_agents =
            get_u64_or_default(&agent, "max_concurrent_agents", 10) as usize;
        let max_retry_backoff_ms = get_u64_or_default(&agent, "max_retry_backoff_ms", 300_000);
        let max_concurrent_agents_by_state = parse_state_concurrency_map(&agent);
        let blocker_check_states =
            get_string_list_or_default(&agent, "blocker_check_states", vec!["todo".to_string()]);

        let harness = parse_harness_config(&agent);

        // -- gate section (design §3.1, §3.4) --
        let gate_section = get_section(config, "gate");
        let gate = GateConfig {
            enforce: match gate_section.get("enforce") {
                Some(YamlValue::Bool(b)) => *b,
                _ => true,
            },
            fast_labels: get_string_list_or_default(&gate_section, "fast_labels", Vec::new()),
            protected_paths: get_string_list_or_default(
                &gate_section,
                "protected_paths",
                Vec::new(),
            ),
        };
        if !gate.enforce {
            tracing::warn!("gate.enforce is false: approvals are NOT checked before dispatch");
        }

        // -- server extension --
        let server = get_section(config, "server");
        let server_port = get_optional_u16(&server, "port");

        // -- worker/SSH extension --
        let worker = get_section(config, "worker");
        let ssh_hosts = get_string_list_or_default(&worker, "ssh_hosts", Vec::new());
        let max_concurrent_agents_per_host =
            worker
                .get("max_concurrent_agents_per_host")
                .and_then(|v| match v {
                    YamlValue::Number(n) => n.as_u64().map(|n| n as usize),
                    _ => None,
                });

        Ok(ServiceConfig {
            tracker_kind,
            tracker_endpoint,
            tracker_api_key,
            tracker_project_slug,
            active_states,
            terminal_states,
            workflow_labels,
            poll_interval_ms,
            workspace_root,
            workspace_gc,
            workspace_repos,
            workspace_single_repo,
            validation_gate,
            verify_command,
            hooks,
            max_concurrent_agents,
            max_retry_backoff_ms,
            max_concurrent_agents_by_state,
            blocker_check_states,
            harness,
            gate,
            server_port,
            ssh_hosts,
            max_concurrent_agents_per_host,
        })
    }

    /// Dispatch preflight validation (SPEC Section 6.3).
    ///
    /// Validates that the config has enough information to poll and launch workers.
    pub fn validate_for_dispatch(&self) -> Result<(), ServiceConfigError> {
        // tracker.api_key must be non-empty after resolution
        if self.tracker_api_key.is_empty() {
            return Err(ServiceConfigError::ValidationFailed(
                "tracker.api_key is empty after resolution".to_string(),
            ));
        }

        // tracker.project_slug must be present for Linear
        if self.tracker_kind == TrackerKind::Linear && self.tracker_project_slug.is_empty() {
            return Err(ServiceConfigError::ValidationFailed(
                "tracker.project_slug is required for Linear tracker".to_string(),
            ));
        }

        // tracker.project_slug required for GitHub/Gitea (owner/repo format)
        if (self.tracker_kind == TrackerKind::GitHub || self.tracker_kind == TrackerKind::Gitea)
            && self.tracker_project_slug.is_empty()
        {
            return Err(ServiceConfigError::ValidationFailed(
                "tracker.project_slug is required for GitHub/Gitea tracker (format: owner/repo)"
                    .to_string(),
            ));
        }

        // Gitea is self-hosted, endpoint is mandatory
        if self.tracker_kind == TrackerKind::Gitea && self.tracker_endpoint.is_empty() {
            return Err(ServiceConfigError::ValidationFailed(
                "tracker.endpoint is required for Gitea (e.g. https://gitea.example.com/api/v1)"
                    .to_string(),
            ));
        }

        if self.harness.command.trim().is_empty() {
            return Err(ServiceConfigError::ValidationFailed(
                "agent.command is empty".to_string(),
            ));
        }
        for (field, value) in [
            (
                "agent.max_tool_runtime_ms",
                self.harness.max_tool_runtime_ms,
            ),
            (
                "agent.handshake_timeout_ms",
                self.harness.handshake_timeout_ms,
            ),
            (
                "agent.max_consecutive_failures",
                self.harness.max_consecutive_failures as u64,
            ),
            (
                "agent.max_no_progress_runs",
                self.harness.max_no_progress_runs as u64,
            ),
        ] {
            if value == 0 {
                return Err(ServiceConfigError::InvalidValue {
                    field: field.to_string(),
                    detail: "must be > 0".to_string(),
                });
            }
        }

        // hooks.timeout_ms must be positive if specified
        if self.hooks.timeout_ms == 0 {
            return Err(ServiceConfigError::InvalidValue {
                field: "hooks.timeout_ms".to_string(),
                detail: "must be > 0".to_string(),
            });
        }

        if self.workspace_gc.gc_batch_size == 0 {
            return Err(ServiceConfigError::InvalidValue {
                field: "workspace.gc_batch_size".to_string(),
                detail: "must be > 0".to_string(),
            });
        }

        if self.workspace_gc.gc_cycle_timeout_ms == 0 {
            return Err(ServiceConfigError::InvalidValue {
                field: "workspace.gc_cycle_timeout_ms".to_string(),
                detail: "must be > 0".to_string(),
            });
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Extract a section from the config map as a sub-map.
fn get_section(config: &HashMap<String, YamlValue>, key: &str) -> HashMap<String, YamlValue> {
    config
        .get(key)
        .and_then(|v| match v {
            YamlValue::Mapping(m) => {
                let mut map = HashMap::new();
                for (k, val) in m {
                    if let YamlValue::String(ks) = k {
                        map.insert(ks.clone(), val.clone());
                    }
                }
                Some(map)
            }
            _ => None,
        })
        .unwrap_or_default()
}

/// Get a string value from a section, with a default fallback.
fn get_string_or_default(
    section: &HashMap<String, YamlValue>,
    key: &str,
    default: String,
) -> String {
    section
        .get(key)
        .and_then(|v| match v {
            YamlValue::String(s) => Some(s.clone()),
            _ => None,
        })
        .unwrap_or(default)
}

/// Get a u64 value from a section, with a default fallback.
fn get_u64_or_default(section: &HashMap<String, YamlValue>, key: &str, default: u64) -> u64 {
    section
        .get(key)
        .and_then(|v| match v {
            YamlValue::Number(n) => n.as_u64(),
            _ => None,
        })
        .unwrap_or(default)
}

/// Get an i64 value from a section, with a default fallback.
fn get_i64_or_default(section: &HashMap<String, YamlValue>, key: &str, default: i64) -> i64 {
    section
        .get(key)
        .and_then(|v| match v {
            YamlValue::Number(n) => n.as_i64(),
            _ => None,
        })
        .unwrap_or(default)
}

/// Get an optional u16 value from a section.
fn get_optional_u16(section: &HashMap<String, YamlValue>, key: &str) -> Option<u16> {
    section.get(key).and_then(|v| match v {
        YamlValue::Number(n) => n.as_u64().and_then(|n| u16::try_from(n).ok()),
        _ => None,
    })
}

/// Get a list of strings from a section, with a default fallback.
fn get_string_list_or_default(
    section: &HashMap<String, YamlValue>,
    key: &str,
    default: Vec<String>,
) -> Vec<String> {
    section
        .get(key)
        .and_then(|v| match v {
            YamlValue::Sequence(seq) => {
                let strings: Vec<String> = seq
                    .iter()
                    .filter_map(|item| match item {
                        YamlValue::String(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect();
                if strings.is_empty() {
                    None
                } else {
                    Some(strings)
                }
            }
            _ => None,
        })
        .unwrap_or(default)
}

/// Get an optional string value from a section.
fn get_optional_string(section: &HashMap<String, YamlValue>, key: &str) -> Option<String> {
    section.get(key).and_then(|v| match v {
        YamlValue::String(s) => Some(s.clone()),
        _ => None,
    })
}

/// Parse the tracker kind from the tracker section.
fn parse_tracker_kind(
    tracker: &HashMap<String, YamlValue>,
) -> Result<TrackerKind, ServiceConfigError> {
    let kind_str = get_string_or_default(tracker, "kind", "linear".to_string());
    match kind_str.to_lowercase().as_str() {
        "linear" => Ok(TrackerKind::Linear),
        "github" => Ok(TrackerKind::GitHub),
        "gitlab" => Ok(TrackerKind::GitLab),
        "gitea" => Ok(TrackerKind::Gitea),
        other => Err(ServiceConfigError::UnsupportedTrackerKind(
            other.to_string(),
        )),
    }
}

/// Get the default endpoint for a tracker kind.
fn default_endpoint_for_kind(kind: &TrackerKind) -> String {
    match kind {
        TrackerKind::Linear => "https://api.linear.app/graphql".to_string(),
        TrackerKind::GitHub => "https://api.github.com".to_string(),
        TrackerKind::GitLab => "https://gitlab.com/api/v4".to_string(),
        TrackerKind::Gitea => String::new(),
    }
}

/// Resolve the tracker API key, supporting $VAR indirection.
fn resolve_tracker_api_key(
    tracker: &HashMap<String, YamlValue>,
    kind: &TrackerKind,
) -> Result<String, ServiceConfigError> {
    let raw = get_optional_string(tracker, "api_key");

    match raw {
        Some(value) => resolve_env_var(&value),
        None => {
            // Try canonical environment variable based on tracker kind
            let canonical_var = match kind {
                TrackerKind::Linear => "LINEAR_API_KEY",
                TrackerKind::GitHub => "GITHUB_TOKEN",
                TrackerKind::GitLab => "GITLAB_TOKEN",
                TrackerKind::Gitea => "GITEA_TOKEN",
            };
            match std::env::var(canonical_var) {
                Ok(v) if !v.is_empty() => Ok(v),
                _ => Ok(String::new()), // Will fail validation later
            }
        }
    }
}

/// Resolve $VAR_NAME references in a string value.
///
/// If the value starts with `$`, treat the rest as an environment variable name.
/// If the env var is not set or empty, return an error.
pub fn resolve_env_var(value: &str) -> Result<String, ServiceConfigError> {
    if let Some(var_name) = value.strip_prefix('$') {
        match std::env::var(var_name) {
            Ok(v) if !v.is_empty() => Ok(v),
            _ => Err(ServiceConfigError::MissingEnvVar(var_name.to_string())),
        }
    } else {
        Ok(value.to_string())
    }
}

/// Resolve workspace root path with ~ expansion and relative path resolution.
fn resolve_workspace_root(workspace: &HashMap<String, YamlValue>, workflow_dir: &Path) -> PathBuf {
    let raw = get_optional_string(workspace, "root");

    match raw {
        Some(value) => {
            // Try $VAR resolution first
            let resolved = if value.starts_with('$') {
                resolve_env_var(&value).unwrap_or(value.clone())
            } else {
                value.clone()
            };

            // Expand ~
            let expanded = expand_tilde(&resolved);

            // Resolve relative paths against workflow_dir
            if expanded.is_relative() {
                workflow_dir.join(expanded)
            } else {
                expanded
            }
        }
        None => {
            // Default: <system-temp>/symphony_workspaces
            std::env::temp_dir().join("symphony_workspaces")
        }
    }
}

fn parse_workspace_gc(section: &HashMap<String, YamlValue>) -> WorkspaceGcConfig {
    let defaults = WorkspaceGcConfig::default();
    WorkspaceGcConfig {
        gc_interval_ms: get_u64_or_default(section, "gc_interval_ms", defaults.gc_interval_ms),
        gc_retention_ms: get_u64_or_default(section, "gc_retention_ms", defaults.gc_retention_ms),
        gc_batch_size: get_u64_or_default(section, "gc_batch_size", defaults.gc_batch_size as u64)
            as usize,
        gc_cycle_timeout_ms: get_u64_or_default(
            section,
            "gc_cycle_timeout_ms",
            defaults.gc_cycle_timeout_ms,
        ),
    }
}

/// Expand ~ to the user's home directory.
fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        dirs_or_temp()
    } else if let Some(rest) = path.strip_prefix("~/") {
        dirs_or_temp().join(rest)
    } else {
        PathBuf::from(path)
    }
}

/// Get the home directory or fall back to temp dir.
fn dirs_or_temp() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
}

/// Parse hooks configuration from the hooks section.
fn parse_hooks(section: &HashMap<String, YamlValue>) -> HooksConfig {
    HooksConfig {
        after_create: get_optional_string(section, "after_create"),
        before_run: get_optional_string(section, "before_run"),
        after_run: get_optional_string(section, "after_run"),
        before_remove: get_optional_string(section, "before_remove"),
        timeout_ms: get_u64_or_default(section, "timeout_ms", 60_000),
    }
}

/// Parse the harness settings from the `agent` section.
fn parse_harness_config(agent: &HashMap<String, YamlValue>) -> HarnessConfig {
    let d = HarnessConfig::default();
    HarnessConfig {
        command: get_string_or_default(agent, "command", d.command),
        stall_timeout_ms: get_i64_or_default(agent, "stall_timeout_ms", d.stall_timeout_ms),
        max_tool_runtime_ms: get_u64_or_default(
            agent,
            "max_tool_runtime_ms",
            d.max_tool_runtime_ms,
        ),
        handshake_timeout_ms: get_u64_or_default(
            agent,
            "handshake_timeout_ms",
            d.handshake_timeout_ms,
        ),
        max_consecutive_failures: get_u64_or_default(
            agent,
            "max_consecutive_failures",
            d.max_consecutive_failures as u64,
        ) as u32,
        max_no_progress_runs: get_u64_or_default(
            agent,
            "max_no_progress_runs",
            d.max_no_progress_runs as u64,
        ) as u32,
        login_check_command: get_string_or_default(
            agent,
            "login_check_command",
            d.login_check_command,
        ),
        mcp_servers: parse_mcp_servers(agent),
    }
}

/// `agent.mcp_servers`: a list of ACP `McpServer` objects with a `name`.
fn parse_mcp_servers(agent: &HashMap<String, YamlValue>) -> Vec<serde_json::Value> {
    let Some(YamlValue::Sequence(items)) = agent.get("mcp_servers") else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match serde_json::to_value(item) {
            Ok(v)
                if v.get("name")
                    .and_then(|n| n.as_str())
                    .is_some_and(|n| !n.is_empty()) =>
            {
                Some(v)
            }
            _ => {
                tracing::warn!("agent.mcp_servers: entry without a name ignored");
                None
            }
        })
        .collect()
}

/// Parse per-state concurrency map from the agent section.
/// State keys are normalized to lowercase. Invalid entries are ignored.
fn parse_state_concurrency_map(agent: &HashMap<String, YamlValue>) -> HashMap<String, usize> {
    let mut result = HashMap::new();

    if let Some(YamlValue::Mapping(mapping)) = agent.get("max_concurrent_agents_by_state") {
        for (k, v) in mapping {
            if let (YamlValue::String(state), YamlValue::Number(n)) = (k, v) {
                if let Some(limit) = n.as_u64() {
                    if limit > 0 {
                        // Same key as the scheduler's `normalize_state`.
                        result.insert(crate::models::normalize_state(state), limit as usize);
                    }
                }
            }
        }
    }

    result
}

/// Resolve a value that may contain $VAR references.
/// Alias for `resolve_env_var` for backward compatibility.
pub fn resolve_value(value: &str) -> Result<String, ServiceConfigError> {
    resolve_env_var(value)
}

/// Resolve a path, expanding ~ to home directory and resolving relative paths.
pub fn resolve_path(path_str: &str) -> Result<PathBuf, ServiceConfigError> {
    if path_str.starts_with('~') {
        let home = std::env::var("HOME")
            .map_err(|_| ServiceConfigError::MissingEnvVar("HOME".to_string()))?;
        let rest = path_str.strip_prefix('~').unwrap_or("");
        let rest = rest.strip_prefix('/').unwrap_or(rest);
        Ok(PathBuf::from(home).join(rest))
    } else if path_str.starts_with('/') {
        Ok(PathBuf::from(path_str))
    } else if path_str.starts_with('$') {
        let resolved = resolve_value(path_str)?;
        Ok(PathBuf::from(resolved))
    } else {
        // Relative path — resolve against cwd
        Ok(std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path_str))
    }
}

/// Sanitize a workspace key from an issue identifier.
///
/// Delegates to the canonical implementation in `crate::workspace::sanitize_workspace_key`.
/// This wrapper returns a String (never errors) for backward compatibility:
/// - Empty string returns "_default"
/// - Unsafe identifiers (., ..) return "_default"
/// - All other characters not in [A-Za-z0-9._-] are replaced with '_'
pub fn sanitize_workspace_key(identifier: &str) -> String {
    if identifier.is_empty() {
        return "_default".to_string();
    }

    match crate::workspace::sanitize_workspace_key(identifier) {
        Ok(key) => key,
        Err(_) => "_default".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::workflow_loader::parse_workflow;

    #[test]
    fn test_from_workflow_defaults() {
        let content = "---\ntracker:\n  kind: linear\n  api_key: test-key\n  project_slug: my-project\n---\nPrompt here.\n";
        let workflow = parse_workflow(content).unwrap();
        let config = ServiceConfig::from_workflow(&workflow, Path::new("/tmp")).unwrap();

        assert_eq!(config.tracker_kind, TrackerKind::Linear);
        assert_eq!(config.tracker_endpoint, "https://api.linear.app/graphql");
        assert_eq!(config.tracker_api_key, "test-key");
        assert_eq!(config.tracker_project_slug, "my-project");
        assert_eq!(config.workflow_labels, vec!["Backlog", "Human Review"]);
        assert_eq!(config.poll_interval_ms, 30_000);
        assert_eq!(config.max_concurrent_agents, 10);
        assert_eq!(config.max_retry_backoff_ms, 300_000);
        assert_eq!(config.harness, HarnessConfig::default());
        assert_eq!(
            config.harness.command,
            "kiro-cli acp --agent-engine v3 --auth-method cli"
        );
        assert_eq!(config.harness.stall_timeout_ms, 300_000);
        assert_eq!(config.harness.max_tool_runtime_ms, 14_400_000);
        assert_eq!(config.harness.handshake_timeout_ms, 120_000);
        assert_eq!(config.harness.max_consecutive_failures, 3);
        assert_eq!(config.harness.max_no_progress_runs, 3);
        assert_eq!(config.hooks.timeout_ms, 60_000);
        assert!(config.hooks.after_create.is_none());
    }

    #[test]
    fn test_project_mcp_servers_go_to_the_session() {
        // Rendered by web-platform as a JSON flow sequence (design §5.1).
        let content = "---\ntracker:\n  kind: gitlab\n  api_key: k\n  project_slug: a/b\nagent:\n  mcp_servers: [{\"name\": \"docs\", \"command\": \"docs-mcp\", \"args\": [\"--ro\"], \"env\": []}, {\"command\": \"nameless\"}, \"bad\"]\n---\np\n";
        let workflow = parse_workflow(content).unwrap();
        let config = ServiceConfig::from_workflow(&workflow, Path::new("/tmp")).unwrap();
        assert_eq!(
            config.harness.mcp_servers,
            vec![
                serde_json::json!({"name": "docs", "command": "docs-mcp", "args": ["--ro"], "env": []})
            ]
        );
        let opts =
            crate::agent::acp_client::AcpOptions::new(&config.harness, Path::new("/w"), vec![]);
        assert_eq!(opts.mcp_servers, config.harness.mcp_servers);
    }

    #[test]
    fn test_gate_section() {
        let content = "---\ntracker:\n  kind: gitlab\n  api_key: k\n  project_slug: a/b\ngate:\n  enforce: false\n  fast_labels: [hotfix]\n  protected_paths: [scripts/verify.sh]\n---\np\n";
        let workflow = parse_workflow(content).unwrap();
        let config = ServiceConfig::from_workflow(&workflow, Path::new("/tmp")).unwrap();
        assert!(!config.gate.enforce);
        assert_eq!(config.gate.fast_labels, vec!["hotfix"]);
        assert_eq!(config.gate.protected_paths, vec!["scripts/verify.sh"]);
        assert_eq!(config.verify_command, None);
    }

    #[test]
    fn test_verify_command_feeds_the_fallback_rules() {
        let content = "---\ntracker:\n  kind: gitlab\n  api_key: k\n  project_slug: a/b\nverify:\n  command: \"make verify\"\n---\np\n";
        let workflow = parse_workflow(content).unwrap();
        let config = ServiceConfig::from_workflow(&workflow, Path::new("/tmp")).unwrap();
        assert_eq!(config.verify_command.as_deref(), Some("make verify"));
        let blank = content.replace("\"make verify\"", "\"  \"");
        let config =
            ServiceConfig::from_workflow(&parse_workflow(&blank).unwrap(), Path::new("/tmp"))
                .unwrap();
        assert_eq!(config.verify_command, None);
    }

    #[test]
    fn test_gitlab_uses_fixed_stage_labels() {
        let content = r#"---
tracker:
  kind: gitlab
  api_key: k
  project_slug: acme/app
  active_states: [Todo, In Progress, Rework]
  workflow_labels: [Human Review]
agent:
  max_concurrent_agents_by_state:
    In Progress: 2
    doc:spec: 1
---
p
"#;
        let workflow = parse_workflow(content).unwrap();
        let config = ServiceConfig::from_workflow(&workflow, Path::new("/tmp")).unwrap();
        assert_eq!(
            config.active_states,
            vec!["doc:spec", "doc:plan", "Todo", "In Progress", "Merging"]
        );
        for label in [
            "Human Review",
            "doc:intent",
            "doc:intent-review",
            "doc:spec-review",
            "doc:plan-review",
            "Merge Review",
        ] {
            assert!(config.workflow_labels.iter().any(|l| l == label), "{label}");
        }
        assert!(!config
            .workflow_labels
            .iter()
            .any(|l| l.starts_with("symphony/")));
        assert_eq!(config.gate, GateConfig::default());
        // Keys match the scheduler's normalized state names.
        assert_eq!(
            config.max_concurrent_agents_by_state.get("in_progress"),
            Some(&2)
        );
        assert_eq!(
            config.max_concurrent_agents_by_state.get("doc:spec"),
            Some(&1)
        );
    }

    #[test]
    fn test_from_workflow_custom_values() {
        let content = r#"---
tracker:
  kind: linear
  api_key: my-key
  project_slug: slug
  endpoint: https://custom.endpoint/graphql
  active_states:
    - Todo
    - Working
  terminal_states:
    - Done
  workflow_labels:
    - Backlog
    - Human Review
polling:
  interval_ms: 10000
agent:
  max_concurrent_agents: 5
  command: my-kiro acp
  stall_timeout_ms: 600000
  max_tool_runtime_ms: 7200000
  handshake_timeout_ms: 30000
  max_consecutive_failures: 5
  max_no_progress_runs: 4
  max_retry_backoff_ms: 60000
hooks:
  after_create: "git clone repo ."
  before_run: "git pull"
  timeout_ms: 30000
---
Custom prompt.
"#;
        let workflow = parse_workflow(content).unwrap();
        let config = ServiceConfig::from_workflow(&workflow, Path::new("/tmp")).unwrap();

        assert_eq!(config.tracker_endpoint, "https://custom.endpoint/graphql");
        assert_eq!(config.active_states, vec!["Todo", "Working"]);
        assert_eq!(config.terminal_states, vec!["Done"]);
        assert_eq!(config.workflow_labels, vec!["Backlog", "Human Review"]);
        assert_eq!(config.poll_interval_ms, 10_000);
        assert_eq!(config.max_concurrent_agents, 5);
        assert_eq!(config.max_retry_backoff_ms, 60_000);
        assert_eq!(
            config.harness,
            HarnessConfig {
                command: "my-kiro acp".to_string(),
                stall_timeout_ms: 600_000,
                max_tool_runtime_ms: 7_200_000,
                handshake_timeout_ms: 30_000,
                max_consecutive_failures: 5,
                max_no_progress_runs: 4,
                login_check_command: DEFAULT_LOGIN_CHECK_COMMAND.to_string(),
                mcp_servers: Vec::new(),
            }
        );
        assert_eq!(
            config.hooks.after_create,
            Some("git clone repo .".to_string())
        );
        assert_eq!(config.hooks.before_run, Some("git pull".to_string()));
        assert_eq!(config.hooks.timeout_ms, 30_000);
    }

    #[test]
    fn test_validate_for_dispatch_missing_api_key() {
        let content = "---\ntracker:\n  kind: linear\n  project_slug: slug\n---\nPrompt.\n";
        let workflow = parse_workflow(content).unwrap();
        let config = ServiceConfig::from_workflow(&workflow, Path::new("/tmp")).unwrap();

        let result = config.validate_for_dispatch();
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_for_dispatch_missing_project_slug() {
        let content = "---\ntracker:\n  kind: linear\n  api_key: key\n---\nPrompt.\n";
        let workflow = parse_workflow(content).unwrap();
        let config = ServiceConfig::from_workflow(&workflow, Path::new("/tmp")).unwrap();

        let result = config.validate_for_dispatch();
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_for_dispatch_success() {
        let content =
            "---\ntracker:\n  kind: linear\n  api_key: key\n  project_slug: slug\n---\nPrompt.\n";
        let workflow = parse_workflow(content).unwrap();
        let config = ServiceConfig::from_workflow(&workflow, Path::new("/tmp")).unwrap();

        let result = config.validate_for_dispatch();
        assert!(result.is_ok());
    }

    #[test]
    fn test_resolve_env_var_literal() {
        let result = resolve_env_var("literal-value").unwrap();
        assert_eq!(result, "literal-value");
    }

    #[test]
    fn test_resolve_env_var_reference() {
        std::env::set_var("TEST_SYMPHONY_KEY_SC", "resolved-value");
        let result = resolve_env_var("$TEST_SYMPHONY_KEY_SC").unwrap();
        assert_eq!(result, "resolved-value");
        std::env::remove_var("TEST_SYMPHONY_KEY_SC");
    }

    #[test]
    fn test_resolve_env_var_missing() {
        let result = resolve_env_var("$NONEXISTENT_SYMPHONY_VAR_12345");
        assert!(matches!(result, Err(ServiceConfigError::MissingEnvVar(_))));
    }

    #[test]
    fn test_workspace_root_tilde_expansion() {
        let content = "---\ntracker:\n  kind: linear\n  api_key: k\n  project_slug: s\nworkspace:\n  root: ~/my_workspaces\n---\nP\n";
        let workflow = parse_workflow(content).unwrap();
        let config = ServiceConfig::from_workflow(&workflow, Path::new("/tmp")).unwrap();

        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
        let expected = PathBuf::from(home).join("my_workspaces");
        assert_eq!(config.workspace_root, expected);
    }

    #[test]
    fn test_workspace_root_relative_path() {
        let content = "---\ntracker:\n  kind: linear\n  api_key: k\n  project_slug: s\nworkspace:\n  root: ./workspaces\n---\nP\n";
        let workflow = parse_workflow(content).unwrap();
        let config = ServiceConfig::from_workflow(&workflow, Path::new("/project/dir")).unwrap();

        assert_eq!(
            config.workspace_root,
            PathBuf::from("/project/dir/./workspaces")
        );
    }

    #[test]
    fn test_unsupported_tracker_kind() {
        let content = "---\ntracker:\n  kind: jira\n  api_key: k\n  project_slug: s\n---\nP\n";
        let workflow = parse_workflow(content).unwrap();
        let result = ServiceConfig::from_workflow(&workflow, Path::new("/tmp"));

        assert!(matches!(
            result,
            Err(ServiceConfigError::UnsupportedTrackerKind(_))
        ));
    }

    #[test]
    fn test_per_state_concurrency_map() {
        let content = r#"---
tracker:
  kind: linear
  api_key: k
  project_slug: s
agent:
  max_concurrent_agents_by_state:
    Todo: 3
    In Progress: 5
---
P
"#;
        let workflow = parse_workflow(content).unwrap();
        let config = ServiceConfig::from_workflow(&workflow, Path::new("/tmp")).unwrap();

        assert_eq!(config.max_concurrent_agents_by_state.get("todo"), Some(&3));
        // Same key as the scheduler's normalize_state ("In Progress" -> "in_progress").
        assert_eq!(
            config.max_concurrent_agents_by_state.get("in_progress"),
            Some(&5)
        );
    }

    #[test]
    fn test_validate_rejects_zero_harness_limits() {
        let base = ServiceConfig {
            tracker_api_key: "k".to_string(),
            tracker_project_slug: "s".to_string(),
            ..ServiceConfig::default()
        };
        assert!(base.validate_for_dispatch().is_ok());
        let mut c = base.clone();
        c.harness.command = "  ".to_string();
        assert!(c.validate_for_dispatch().is_err());
        let mut c = base.clone();
        c.harness.max_tool_runtime_ms = 0;
        assert!(matches!(
            c.validate_for_dispatch(),
            Err(ServiceConfigError::InvalidValue { field, .. }) if field == "agent.max_tool_runtime_ms"
        ));
    }
}

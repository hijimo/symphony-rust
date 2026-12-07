//! Agent Module — kiro-cli harness integration and worker lifecycle.
//!
//! This module contains:
//! - `acp_client`: the harness process and its ACP session (design §5.2)
//! - `terminal`: client-side terminals, one process group per command (§5.4)
//! - `runner`: Full worker lifecycle (workspace + prompt + harness run + cleanup)
//!
//! SPEC reference: Section 10

pub mod acp_client;
pub mod change_docs;
pub mod harness_env;
pub mod org_rules;
pub mod plan_check;
pub mod post_run;
pub mod repo_instructions;
pub mod run_record;
pub mod runner;
pub mod stage_guard;
pub mod terminal;
pub mod validation;

pub use crate::models::{CodexEventUpdate, TokenUsage};
pub use acp_client::{AcpClient, AcpError, AcpOptions, RunUsage, StopReason};
pub use runner::{
    AgentBlockerRef, AgentError, AgentIssue, AgentRunner, IssueStateRefresher, RunOutcome,
    RunReport,
};

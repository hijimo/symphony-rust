//! AI-native SDLC P1: document gates, workbench workspace and agent sessions.
//! Design: docs/方案/ai-native-sdlc-flow-design.md,
//!         docs/方案/ai-doc-workbench-design.md.

pub mod agent;
pub mod content;
pub mod doc_templates;
pub mod kanban;
pub mod metrics;
pub mod model;
pub mod org_config;
pub mod platform;
pub mod requirement;
pub mod service;
pub mod state;
pub mod store;
pub mod symphony_issues;
pub mod templates;
pub mod workspace;

use std::sync::Arc;

use crate::db::DbPool;

/// Shared state of the SDLC feature.
#[derive(Clone)]
pub struct SdlcState {
    pub store: store::SdlcStore,
    /// External signals (P3 §3).
    pub signals: crate::signals::SignalStore,
    /// Organization rules repository (P3 §4).
    pub org_config: org_config::OrgConfigService,
    pub workspaces: workspace::WorkspaceService,
    pub agents: Arc<agent::AgentManager>,
    pub platforms: Arc<dyn platform::PlatformFactory>,
    /// Per-flow lock serializing state transitions and git operations.
    pub flow_locks: Arc<dashmap::DashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
    /// Draft generation per (flow, doc): bumped on every start / manual
    /// takeover so stale retry loops stop (verify C #4).
    pub draft_gen: Arc<dashmap::DashMap<(i64, model::DocType), u64>>,
    /// Per-flow change notifications for WebSocket subscribers.
    pub flow_events: Arc<dashmap::DashMap<i64, tokio::sync::broadcast::Sender<serde_json::Value>>>,
}

impl SdlcState {
    pub fn new(
        pool: DbPool,
        workspace_root: &str,
        agents: Arc<agent::AgentManager>,
        platforms: Arc<dyn platform::PlatformFactory>,
    ) -> Self {
        let signals = crate::signals::SignalStore::new(pool.clone());
        let org_config = org_config::OrgConfigService::new(
            workspace_root,
            workspace::WorkspaceService::new(workspace_root),
            pool.clone(),
        );
        let store = store::SdlcStore::new(pool);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<agent::TokenUsageRecord>();
        agents.set_usage_sink(tx);
        let writer = store.clone();
        tokio::spawn(async move {
            while let Some(u) = rx.recv().await {
                // Template trial sessions have no flow row.
                if u.flow_id <= 0 {
                    continue;
                }
                if let Err(e) = writer.insert_token_usage(u).await {
                    tracing::warn!("failed to record agent token usage: {e}");
                }
            }
        });
        Self {
            signals,
            org_config,
            store,
            workspaces: workspace::WorkspaceService::new(workspace_root),
            agents,
            platforms,
            flow_locks: Arc::new(dashmap::DashMap::new()),
            draft_gen: Arc::new(dashmap::DashMap::new()),
            flow_events: Arc::new(dashmap::DashMap::new()),
        }
    }

    pub fn flow_lock(&self, flow_id: i64) -> Arc<tokio::sync::Mutex<()>> {
        self.flow_locks
            .entry(flow_id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub fn flow_channel(&self, flow_id: i64) -> tokio::sync::broadcast::Sender<serde_json::Value> {
        self.flow_events
            .entry(flow_id)
            .or_insert_with(|| tokio::sync::broadcast::channel(256).0)
            .clone()
    }

    /// Start a new draft generation; returns its number.
    pub fn bump_draft(&self, flow_id: i64, doc: model::DocType) -> u64 {
        let mut e = self.draft_gen.entry((flow_id, doc)).or_insert(0);
        *e += 1;
        *e
    }

    pub fn draft_current(&self, flow_id: i64, doc: model::DocType, gen: u64) -> bool {
        self.draft_gen
            .get(&(flow_id, doc))
            .map(|g| *g == gen)
            .unwrap_or(false)
    }

    pub fn notify(&self, flow_id: i64, event: serde_json::Value) {
        let _ = self.flow_channel(flow_id).send(event);
    }
}

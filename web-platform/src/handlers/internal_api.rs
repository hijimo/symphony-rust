//! `/internal/v1/*`: called by rust-platform with `SYMPHONY_INTERNAL_TOKEN`
//! (appendix D.2). No JWT; each project has its own bearer token.

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::WebPlatformError;
use crate::sdlc::requirement::internal::{self, ApprovalRecords};
use crate::sdlc::requirement::Gate;
use crate::AppState;

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
}

#[derive(Debug, Deserialize)]
pub struct ApprovalsQuery {
    pub project: String,
    pub iid: u64,
}

/// `GET /internal/v1/approvals?project=<path>&iid=<iid>`
pub async fn approvals(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ApprovalsQuery>,
) -> Result<Json<ApprovalRecords>, WebPlatformError> {
    let project_id = internal::authorize(&state, &q.project, bearer(&headers))?;
    Ok(Json(internal::records(&state, project_id, q.iid).await?))
}

#[derive(Debug, Deserialize)]
pub struct InvalidateBody {
    pub project: String,
    pub iid: u64,
    pub from_gate: String,
    #[serde(default)]
    pub reason: String,
}

/// `POST /internal/v1/approvals/invalidate`
pub async fn invalidate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<InvalidateBody>,
) -> Result<Json<Value>, WebPlatformError> {
    let project_id = internal::authorize(&state, &body.project, bearer(&headers))?;
    let gate = Gate::parse(&body.from_gate)
        .ok_or_else(|| WebPlatformError::BadRequest(format!("未知关卡：{}", body.from_gate)))?;
    let reason = if body.reason.trim().is_empty() {
        "rust-platform 发现审批内容已变化".to_string()
    } else {
        body.reason.chars().take(500).collect()
    };
    let n = internal::invalidate(&state, project_id, body.iid, gate, &reason)?;
    Ok(Json(json!({"invalidated": n})))
}

//! `/api/projects/{id}/requirements/*`: the requirement flow carried by
//! GitLab issues (docs/方案/harness-runner-refactor-design.md §3, §4).

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::Json;
use serde::Deserialize;
use serde_json::Value;

use crate::auth::jwt::Claims;
use crate::error::WebPlatformError;
use crate::models::ResponseData;
use crate::sdlc::requirement::context::Ctx;
use crate::sdlc::requirement::{gates, Gate};
use crate::AppState;

pub type ApiResult = Result<Json<ResponseData<Value>>, WebPlatformError>;

pub fn ok<T: serde::Serialize>(v: T) -> ApiResult {
    Ok(Json(ResponseData::success(
        serde_json::to_value(v).map_err(|e| WebPlatformError::Internal(e.to_string()))?,
    )))
}

fn gate(s: &str) -> Result<Gate, WebPlatformError> {
    Gate::parse(s).ok_or_else(|| WebPlatformError::BadRequest(format!("未知关卡：{s}")))
}

pub async fn review(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(gates::review(&ctx, iid).await?)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApproveBody {
    pub gate: String,
    pub content_hash: String,
}

pub async fn approve(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
    Json(b): Json<ApproveBody>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(gates::approve(&ctx, iid, gate(&b.gate)?, &b.content_hash).await?)
}

#[derive(Debug, Deserialize)]
pub struct OpinionBody {
    pub gate: String,
    #[serde(default)]
    pub opinion: String,
}

pub async fn request_changes(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
    Json(b): Json<OpinionBody>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(gates::request_changes(&ctx, iid, gate(&b.gate)?, &b.opinion).await?)
}

#[derive(Debug, Deserialize)]
pub struct ReasonBody {
    #[serde(default)]
    pub reason: String,
}

pub async fn reject(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
    Json(b): Json<ReasonBody>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(gates::reject(&ctx, iid, &b.reason).await?)
}

#[derive(Debug, Deserialize)]
pub struct AcceptBody {
    #[serde(default)]
    pub hashes: BTreeMap<String, String>,
}

pub async fn accept_change(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
    Json(b): Json<AcceptBody>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(gates::accept_change(&ctx, iid, &b.hashes).await?)
}

#[derive(Debug, Deserialize)]
pub struct SendBackBody {
    pub to: String,
    #[serde(default)]
    pub reason: String,
}

pub async fn send_back(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
    Json(b): Json<SendBackBody>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(gates::send_back(&ctx, iid, &b.to, &b.reason).await?)
}

pub async fn cancel(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
    Json(b): Json<ReasonBody>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(gates::cancel(&ctx, iid, &b.reason).await?)
}

pub async fn delete_integration_branch(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(gates::delete_integration_branch(&ctx, iid).await?)
}

#[derive(Debug, Deserialize)]
pub struct HeadsBody {
    #[serde(default)]
    pub heads: Vec<String>,
}

pub async fn merge_confirm(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
    Json(b): Json<HeadsBody>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(gates::merge_confirm(&ctx, iid, &b.heads).await?)
}

pub async fn merge_send_back(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
    Json(b): Json<ReasonBody>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(gates::merge_send_back(&ctx, iid, &b.reason).await?)
}

pub async fn retry(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(gates::retry(&ctx, iid).await?)
}

#[derive(Debug, Deserialize)]
pub struct AnswerBody {
    #[serde(default)]
    pub answer: String,
}

pub async fn answer(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
    Json(b): Json<AnswerBody>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(gates::answer(&ctx, iid, &b.answer).await?)
}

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


#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub state: Option<String>,
}

/// `GET /api/projects/{id}/requirements?state=opened|closed`
pub async fn list(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path(project_id): Path<i64>,
    axum::extract::Query(q): axum::extract::Query<ListQuery>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(crate::sdlc::requirement::detail::list(&ctx, q.state.as_deref()).await?)
}

/// `GET /api/projects/{id}/requirements/{iid}`
pub async fn detail(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(crate::sdlc::requirement::detail::detail(&ctx, iid).await?)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxQuery {
    pub project_id: Option<i64>,
}

/// `GET /api/inbox?projectId=`
pub async fn inbox(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    axum::extract::Query(q): axum::extract::Query<InboxQuery>,
) -> ApiResult {
    ok(crate::sdlc::requirement::inbox::inbox(&state, &claims, q.project_id).await?)
}

/// `POST /api/projects/{id}/resume-dispatch`: the inbox's "恢复" after the
/// kiro-cli login was fixed (appendix D.3). Project owners only.
pub async fn resume_dispatch(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path(project_id): Path<i64>,
) -> ApiResult {
    crate::middleware::project_access::require_project_owner(&claims, project_id, &state.repo)
        .await?;
    let port = crate::services::runtime_state::RuntimeStateCache::dev_port(
        &state.process_manager,
        project_id,
    )
    .ok_or_else(|| WebPlatformError::Conflict("项目的 Symphony 服务没有运行".into()))?;
    state
        .runtime_state
        .resume(port)
        .await
        .map_err(|e| WebPlatformError::ExternalService(format!("恢复派发失败：{e}")))?;
    ok(serde_json::json!({"resumed": true}))
}

// ---------------------------------------------------------- new requirement

use crate::sdlc::requirement::intent;

/// `GET .../requirements/new/context`: architecture document (cached by
/// blob id), milestones, templates (design §4.2).
pub async fn new_context(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path(project_id): Path<i64>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(intent::page_context(&ctx).await?)
}

#[derive(Debug, Deserialize)]
pub struct SimilarQuery {
    #[serde(default)]
    pub q: String,
    pub exclude: Option<u64>,
}

/// `GET .../requirements/new/similar?q=` (the page debounces by 2 s).
pub async fn similar(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path(project_id): Path<i64>,
    axum::extract::Query(q): axum::extract::Query<SimilarQuery>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(intent::similar(&ctx, &q.q, q.exclude).await?)
}

pub async fn chat(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path(project_id): Path<i64>,
    Json(b): Json<intent::ChatRequest>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(intent::chat(&ctx, b).await?)
}

#[derive(Debug, Deserialize)]
pub struct UploadQuery {
    #[serde(default)]
    pub filename: String,
}

pub async fn upload(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path(project_id): Path<i64>,
    axum::extract::Query(q): axum::extract::Query<UploadQuery>,
    body: axum::body::Bytes,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(intent::upload(&ctx, &q.filename, body.to_vec()).await?)
}

pub async fn submit(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path(project_id): Path<i64>,
    Json(b): Json<intent::SubmitRequest>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(intent::submit(&ctx, b).await?)
}

pub async fn resubmit(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
    Json(b): Json<intent::ResubmitRequest>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(intent::resubmit(&ctx, iid, b).await?)
}

pub async fn admission(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path((project_id, iid)): Path<(i64, u64)>,
) -> ApiResult {
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(intent::refresh_admission(&ctx, iid).await?)
}

// ---------------------------------------------------------- harness settings

use crate::sdlc::requirement::settings;

/// `GET /api/projects/{id}/harness-settings` (members; never the token).
pub async fn get_harness_settings(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path(project_id): Path<i64>,
) -> ApiResult {
    crate::middleware::project_access::require_project_member(&claims, project_id, &state.repo)
        .await?;
    ok(settings::load(&state.repo.pool(), project_id)?)
}

/// `PUT /api/projects/{id}/harness-settings` (project owners).
pub async fn put_harness_settings(
    State(state): State<AppState>,
    claims: axum::Extension<Claims>,
    Path(project_id): Path<i64>,
    Json(b): Json<settings::SettingsUpdate>,
) -> ApiResult {
    crate::middleware::project_access::require_project_owner(&claims, project_id, &state.repo)
        .await?;
    let ctx = Ctx::new(&state, &claims, project_id).await?;
    ok(settings::save(&ctx, b).await?)
}

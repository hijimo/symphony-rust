//! Gate decisions and the other things people do to a requirement
//! (design §3.1, §3.4, §3.5, §6.2). Every change is made on GitLab with the
//! project token and recorded in `requirement_events`; approvals are
//! recorded in `gate_approvals` (the only authority, §3.4).

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{json, Value};

use super::anchor::{self, APPROVAL_BLOCKED_MARKER, SPEC_MARKER, TASKS_MARKER};
use super::context::{lock, Ctx};
use super::gitlab::{Issue, MergeRequest, TaskNode};
use super::store::{self, NewApproval, NewRequirement};
use super::{
    has_label, stage_labels, template, Gate, Kind, Stage, Track, GATES, LABEL_BLOCKED,
    LABEL_CANCELLED, LABEL_FAILED,
};
use crate::error::WebPlatformError;

type Result<T> = std::result::Result<T, WebPlatformError>;

const MAX_TEXT: usize = 20_000;

/// Content a gate anchors, as it is on GitLab now.
#[derive(Debug, Clone)]
pub struct Anchor {
    pub text: String,
    pub hash: String,
}

pub fn kind_of(issue: &Issue) -> Kind {
    if has_label(&issue.labels, super::LABEL_BUG) {
        Kind::Bug
    } else {
        Kind::Feature
    }
}

/// Current anchor of `gate`; `None` when there is nothing to approve.
pub async fn current_anchor(ctx: &Ctx, issue: &Issue, gate: Gate) -> Result<Option<Anchor>> {
    let text = match gate {
        Gate::G1 => Some(issue.description.clone()).filter(|d| !d.trim().is_empty()),
        Gate::G2 => {
            let notes = ctx.gl.notes(issue.iid).await?;
            anchor::marked_note(&notes, SPEC_MARKER).map(|n| n.body.clone())
        }
        Gate::G3 => {
            let notes = ctx.gl.notes(issue.iid).await?;
            match anchor::marked_note(&notes, TASKS_MARKER) {
                Some(n) => {
                    let tasks = ctx.gl.child_tasks(issue.iid).await?;
                    let children: Vec<_> = tasks.iter().map(TaskNode::child).collect();
                    Some(anchor::g3_text(&n.body, &children))
                }
                None => None,
            }
        }
    };
    Ok(text.map(|text| Anchor {
        hash: anchor::hash(&text),
        text,
    }))
}

/// Keep people from planting Symphony markers (anchors, notices) in text
/// that Symphony writes to GitLab on their behalf.
pub fn defuse(text: &str) -> String {
    text.replace("<!-- symphony:", "<!-- (quoted) symphony:")
}

fn fence_for(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}

fn now_text() -> String {
    chrono::Utc::now().format("%Y-%m-%d %H:%M UTC").to_string()
}

/// Snapshot comment of an approval (§3.4): the full approved content.
fn snapshot(ctx: &Ctx, gate: Gate, a: &Anchor) -> String {
    let body = defuse(&a.text);
    let fence = fence_for(&body);
    format!(
        "<!-- symphony:approved gate={} hash={} -->\n**{} 已批准**：{}（审批人 {}，{}）\n\n<details><summary>被批准的内容</summary>\n\n{fence}markdown\n{body}\n{fence}\n\n</details>",
        gate.as_str(),
        a.hash,
        gate.as_str(),
        gate.content_name(),
        ctx.actor.mention(),
        now_text(),
    )
}

fn required_text(field: &str, value: &str) -> Result<String> {
    let v = value.trim();
    if v.is_empty() {
        return Err(WebPlatformError::BadRequest(format!("请填写{field}")));
    }
    if v.chars().count() > MAX_TEXT {
        return Err(WebPlatformError::BadRequest(format!("{field}太长")));
    }
    Ok(v.to_string())
}

fn quote(text: &str) -> String {
    defuse(text)
        .lines()
        .map(|l| format!("> {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

async fn open_issue(ctx: &Ctx, iid: u64) -> Result<Issue> {
    let issue = ctx.gl.issue(iid).await?;
    if issue.issue_type != "issue" {
        return Err(WebPlatformError::BadRequest(format!(
            "#{iid} 是子 Task，不是需求"
        )));
    }
    if issue.closed() {
        return Err(WebPlatformError::Conflict(format!("#{iid} 已关闭")));
    }
    Ok(issue)
}

fn stage(issue: &Issue) -> Option<Stage> {
    Stage::from_labels(&issue.labels)
}

fn ensure_stage(issue: &Issue, allowed: &[Stage]) -> Result<Stage> {
    match stage(issue) {
        Some(s) if allowed.contains(&s) => Ok(s),
        other => Err(WebPlatformError::Conflict(format!(
            "需求当前状态是 {}，不能进行这个操作",
            other.map_or("（无状态 label）", |s| s.label())
        ))),
    }
}

fn ensure_record(ctx: &Ctx, issue: &Issue) -> Result<()> {
    store::insert(
        &ctx.pool(),
        &NewRequirement {
            project_id: ctx.project.id,
            issue_iid: issue.iid,
            track: Track::Full,
            kind: kind_of(issue),
            created_by: None,
            signal_id: None,
        },
    )
}

fn event(ctx: &Ctx, iid: u64, kind: &str, gate: Option<Gate>, detail: Option<&str>) -> Result<()> {
    store::add_event(
        &ctx.pool(),
        ctx.project.id,
        iid,
        kind,
        gate,
        Some(ctx.actor.user_id),
        detail,
    )
}

async fn record_approval(ctx: &Ctx, issue: &Issue, gate: Gate, a: &Anchor) -> Result<()> {
    let note = ctx
        .gl
        .create_note(issue.iid, &snapshot(ctx, gate, a))
        .await?;
    ensure_record(ctx, issue)?;
    store::record_approval(
        &ctx.pool(),
        &NewApproval {
            project_id: ctx.project.id,
            issue_iid: issue.iid,
            gate,
            content_hash: &a.hash,
            snapshot_note_id: Some(note.id),
            approved_by: Some(ctx.actor.user_id),
            approver_name: &ctx.actor.username,
        },
    )?;
    event(ctx, issue.iid, "approved", Some(gate), Some(&a.hash))
}

/// A gate whose approval no longer matches GitLab.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub gate: Gate,
    pub approved_hash: Option<String>,
    pub approved_by: Option<String>,
    pub snapshot_note_id: Option<u64>,
    pub current_hash: Option<String>,
    pub current_text: Option<String>,
}

/// Gates G1–G3 (not waived by the track) whose approval is missing or no
/// longer matches the content (design §3.4, development stages).
pub async fn changes(ctx: &Ctx, issue: &Issue) -> Result<Vec<Change>> {
    let track = super::internal::track_of(&ctx.app, ctx.project.id, issue.iid)?;
    let valid = store::valid_approvals(&ctx.pool(), ctx.project.id, issue.iid)?;
    let mut out = Vec::new();
    for gate in GATES {
        if track.exempt().contains(&gate) {
            continue;
        }
        let approval = valid.iter().find(|a| a.gate == gate);
        let now = current_anchor(ctx, issue, gate).await?;
        if approval.map(|a| &a.content_hash) == now.as_ref().map(|n| &n.hash) && approval.is_some()
        {
            continue;
        }
        out.push(Change {
            gate,
            approved_hash: approval.map(|a| a.content_hash.clone()),
            approved_by: approval.map(|a| a.approver_name.clone()),
            snapshot_note_id: approval.and_then(|a| a.snapshot_note_id),
            current_hash: now.as_ref().map(|n| n.hash.clone()),
            current_text: now.map(|n| n.text),
        });
    }
    Ok(out)
}

/// `symphony/blocked` was added because approved content changed: the
/// latest add of the label has an approval-blocked notice next to it.
pub async fn approval_blocked(ctx: &Ctx, issue: &Issue) -> Result<bool> {
    if !has_label(&issue.labels, LABEL_BLOCKED) {
        return Ok(false);
    }
    let Some(at) = ctx.gl.label_added_at(issue.iid, LABEL_BLOCKED).await? else {
        return Ok(false);
    };
    let window = at - chrono::Duration::seconds(60);
    let notes = ctx.gl.notes(issue.iid).await?;
    Ok(notes
        .iter()
        .any(|n| n.created_at >= window && n.body.contains(APPROVAL_BLOCKED_MARKER)))
}

/// What the approval page shows (§4.1).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub iid: u64,
    pub title: String,
    pub web_url: String,
    pub stage: Option<Stage>,
    pub labels: Vec<String>,
    /// Gate decided in the current review stage.
    pub gate: Option<Gate>,
    pub content: Option<String>,
    pub content_hash: Option<String>,
    pub can_decide: bool,
    pub approvers: Vec<String>,
    /// G1: the latest admission check comment (§4.3).
    pub admission: Option<String>,
    /// G2: the spec's "架构影响" section (§4.1).
    pub architecture_impact: Option<String>,
    /// G3: the child Tasks.
    pub tasks: Vec<TaskNode>,
    pub approval_blocked: bool,
    /// Development stages: gates whose approval does not match.
    pub changes: Vec<Change>,
}

fn section(text: &str, title: &str) -> Option<String> {
    crate::sdlc::content::sections(text)
        .into_iter()
        .find(|(t, _)| t.trim() == title)
        .map(|(_, b)| b.trim().to_string())
}

pub async fn review(ctx: &Ctx, iid: u64) -> Result<Review> {
    let issue = ctx.gl.issue(iid).await?;
    let st = stage(&issue);
    let gate = st.and_then(Stage::review_gate);
    let mut out = Review {
        iid,
        title: issue.title.clone(),
        web_url: issue.web_url.clone(),
        stage: st,
        labels: issue.labels.clone(),
        gate,
        content: None,
        content_hash: None,
        can_decide: false,
        approvers: Vec::new(),
        admission: None,
        architecture_impact: None,
        tasks: Vec::new(),
        approval_blocked: false,
        changes: Vec::new(),
    };
    if let Some(gate) = gate {
        let a = current_anchor(ctx, &issue, gate).await?;
        out.can_decide = ctx.may_decide(gate).await?;
        out.approvers = ctx.approvers(gate).await?;
        match gate {
            Gate::G1 => {
                let notes = ctx.gl.notes(iid).await?;
                out.admission =
                    anchor::latest_note(&notes, anchor::ADMISSION_MARKER).map(|n| n.body.clone());
            }
            Gate::G2 => {
                out.architecture_impact = a.as_ref().and_then(|a| section(&a.text, "架构影响"));
            }
            Gate::G3 => out.tasks = ctx.gl.child_tasks(iid).await?,
        }
        out.content_hash = a.as_ref().map(|a| a.hash.clone());
        out.content = a.map(|a| a.text);
    } else if st.is_some_and(Stage::is_development) && !issue.closed() {
        out.approval_blocked = approval_blocked(ctx, &issue).await?;
        if out.approval_blocked || has_label(&issue.labels, LABEL_BLOCKED) {
            out.changes = changes(ctx, &issue).await?;
        }
    }
    Ok(out)
}

fn done(issue: &Issue, stage: Option<Stage>) -> Value {
    json!({"iid": issue.iid, "stage": stage})
}

pub async fn approve(ctx: &Ctx, iid: u64, gate: Gate, content_hash: &str) -> Result<Value> {
    let _g = lock(ctx.project.id, iid).await;
    let issue = open_issue(ctx, iid).await?;
    ensure_stage(&issue, &[gate.review_stage()])?;
    ctx.require_decider(gate).await?;
    let a = current_anchor(ctx, &issue, gate).await?.ok_or_else(|| {
        WebPlatformError::Conflict(format!("没有可审批的 {}", gate.content_name()))
    })?;
    if a.hash != content_hash.trim() {
        return Err(WebPlatformError::Conflict(format!(
            "{} 在你审阅之后变了，请刷新后重新审阅",
            gate.content_name()
        )));
    }
    if gate == Gate::G1 {
        let problems = template::check(kind_of(&issue), &a.text);
        if !problems.is_empty() {
            return Err(WebPlatformError::BadRequest(problems.join("；")));
        }
    }
    record_approval(ctx, &issue, gate, &a).await?;
    let next = gate.approved_stage();
    ctx.gl.set_stage(iid, next, &[]).await?;
    Ok(done(&issue, Some(next)))
}

pub async fn request_changes(ctx: &Ctx, iid: u64, gate: Gate, opinion: &str) -> Result<Value> {
    let opinion = required_text("修改意见", opinion)?;
    let _g = lock(ctx.project.id, iid).await;
    let issue = open_issue(ctx, iid).await?;
    ensure_stage(&issue, &[gate.review_stage()])?;
    ctx.require_decider(gate).await?;
    let body = format!(
        "<!-- symphony:changes-requested gate={} -->\n**{} 要求修改**（{}，{}）\n\n{}",
        gate.as_str(),
        gate.as_str(),
        ctx.actor.mention(),
        now_text(),
        quote(&opinion)
    );
    ctx.gl.create_note(iid, &body).await?;
    ensure_record(ctx, &issue)?;
    store::invalidate_from(&ctx.pool(), ctx.project.id, iid, gate, "要求修改")?;
    let back = gate.changes_stage();
    ctx.gl.set_stage(iid, back, &[]).await?;
    event(ctx, iid, "changes_requested", Some(gate), Some(&opinion))?;
    Ok(done(&issue, Some(back)))
}

/// Close as cancelled: stage and marker labels off, `symphony/cancelled` on.
async fn close_cancelled(ctx: &Ctx, iid: u64) -> Result<()> {
    let mut remove = stage_labels();
    remove.extend([LABEL_BLOCKED.to_string(), LABEL_FAILED.to_string()]);
    ctx.gl
        .edit_labels(iid, &[LABEL_CANCELLED.to_string()], &remove)
        .await?;
    ctx.gl.close_issue(iid).await
}

pub async fn reject(ctx: &Ctx, iid: u64, reason: &str) -> Result<Value> {
    let reason = required_text("拒绝理由", reason)?;
    let _g = lock(ctx.project.id, iid).await;
    let issue = open_issue(ctx, iid).await?;
    ensure_stage(&issue, &[Stage::IntentReview])?;
    ctx.require_decider(Gate::G1).await?;
    let body = format!(
        "<!-- symphony:rejected gate=G1 -->\n**G1 拒绝**（{}，{}）\n\n{}",
        ctx.actor.mention(),
        now_text(),
        quote(&reason)
    );
    ctx.gl.create_note(iid, &body).await?;
    ensure_record(ctx, &issue)?;
    close_cancelled(ctx, iid).await?;
    event(ctx, iid, "rejected", Some(Gate::G1), Some(&reason))?;
    Ok(done(&issue, None))
}

/// "接受变更" (§3.4): approve the current content of every changed gate.
pub async fn accept_change(
    ctx: &Ctx,
    iid: u64,
    hashes: &BTreeMap<String, String>,
) -> Result<Value> {
    let _g = lock(ctx.project.id, iid).await;
    let issue = open_issue(ctx, iid).await?;
    let st = ensure_stage(
        &issue,
        &[
            Stage::Todo,
            Stage::InProgress,
            Stage::Merging,
            Stage::MergeReview,
        ],
    )?;
    let changed = changes(ctx, &issue).await?;
    if changed.is_empty() {
        return Err(WebPlatformError::Conflict("审批过的内容没有变化".into()));
    }
    let mut anchors = Vec::new();
    for c in &changed {
        ctx.require_decider(c.gate).await?;
        let (Some(text), Some(hash)) = (&c.current_text, &c.current_hash) else {
            return Err(WebPlatformError::Conflict(format!(
                "{} 已不存在，只能退回",
                c.gate.content_name()
            )));
        };
        if hashes.get(c.gate.as_str()).map(|h| h.trim()) != Some(hash.as_str()) {
            return Err(WebPlatformError::Conflict(format!(
                "{} 的内容和你审阅的不一致，请刷新后重新审阅",
                c.gate.as_str()
            )));
        }
        anchors.push((
            c.gate,
            Anchor {
                text: text.clone(),
                hash: hash.clone(),
            },
        ));
    }
    if c_is_g1(&anchors) {
        let problems = template::check(kind_of(&issue), &anchors[0].1.text);
        if !problems.is_empty() {
            return Err(WebPlatformError::BadRequest(problems.join("；")));
        }
    }
    for (gate, a) in &anchors {
        record_approval(ctx, &issue, *gate, a).await?;
    }
    ctx.gl
        .edit_labels(iid, &[], &[LABEL_BLOCKED.to_string()])
        .await?;
    let gates: Vec<&str> = anchors.iter().map(|(g, _)| g.as_str()).collect();
    event(ctx, iid, "change_accepted", None, Some(&gates.join(",")))?;
    Ok(done(&issue, Some(st)))
}

fn c_is_g1(anchors: &[(Gate, Anchor)]) -> bool {
    anchors.first().is_some_and(|(g, _)| *g == Gate::G1)
}

/// Send a requirement in development back to Spec or Plan (§3.5).
pub async fn send_back(ctx: &Ctx, iid: u64, to: &str, reason: &str) -> Result<Value> {
    let (target, from_gate) = match to.trim() {
        "spec" => (Stage::Spec, Gate::G2),
        "plan" => (Stage::Plan, Gate::G3),
        other => {
            return Err(WebPlatformError::BadRequest(format!(
                "只能退回到 spec 或 plan，不能退回到 {other}"
            )))
        }
    };
    let reason = required_text("退回理由", reason)?;
    let _g = lock(ctx.project.id, iid).await;
    let issue = open_issue(ctx, iid).await?;
    ensure_stage(
        &issue,
        &[
            Stage::Todo,
            Stage::InProgress,
            Stage::Merging,
            Stage::MergeReview,
        ],
    )?;
    ctx.require_decider(from_gate).await?;
    let body = format!(
        "<!-- symphony:sent-back to={} -->\n**退回到 {}**（{}，{}）\n\n{}\n\n{} 及之后的审批已失效。集成分支和已合入的 Task 保留；plan 阶段核对已有 Task（保留、关闭或新增）并更新 Task 清单。",
        to.trim(),
        target.label(),
        ctx.actor.mention(),
        now_text(),
        quote(&reason),
        from_gate.as_str()
    );
    ctx.gl.create_note(iid, &body).await?;
    ensure_record(ctx, &issue)?;
    store::invalidate_from(
        &ctx.pool(),
        ctx.project.id,
        iid,
        from_gate,
        &format!("退回到 {}", target.label()),
    )?;
    // Record first: rust-platform's post-run check asks whether a person
    // moved the issue (the label change is made with the same token).
    event(ctx, iid, "sent_back", Some(from_gate), Some(&reason))?;
    ctx.gl
        .set_stage(iid, target, &[LABEL_BLOCKED, LABEL_FAILED])
        .await?;
    Ok(done(&issue, Some(target)))
}

/// Project owners, the person who submitted the requirement and G1
/// deciders may cancel or rewrite it.
pub async fn may_edit(ctx: &Ctx, iid: u64) -> Result<()> {
    if ctx.is_owner().await? || ctx.may_decide(Gate::G1).await? {
        return Ok(());
    }
    let creator = store::get(&ctx.pool(), ctx.project.id, iid)?.and_then(|r| r.created_by);
    if creator == Some(ctx.actor.user_id) {
        return Ok(());
    }
    Err(WebPlatformError::ForbiddenWithReason(
        "只有项目 owner、提需求的人或 G1 审批人可以修改或取消需求".into(),
    ))
}

/// Cancel (§3.5): close unmerged Task MRs and open child Tasks, label
/// `symphony/cancelled`, close the issue. The integration branch is kept.
pub async fn cancel(ctx: &Ctx, iid: u64, reason: &str) -> Result<Value> {
    let reason = required_text("取消理由", reason)?;
    let _g = lock(ctx.project.id, iid).await;
    let issue = open_issue(ctx, iid).await?;
    may_edit(ctx, iid).await?;
    let notes = ctx.gl.notes(iid).await?;
    let branch = anchor::integration_branch(&notes);
    let tasks = ctx.gl.child_tasks(iid).await?;

    let mut mrs: BTreeMap<u64, MergeRequest> = BTreeMap::new();
    for mr in ctx.gl.related_mrs(iid).await? {
        mrs.insert(mr.iid, mr);
    }
    for t in tasks.iter().filter(|t| !t.closed) {
        for mr in ctx.gl.related_mrs(t.iid).await? {
            mrs.insert(mr.iid, mr);
        }
    }
    if let Some(b) = &branch {
        for mr in ctx.gl.open_mrs_into(b).await? {
            mrs.insert(mr.iid, mr);
        }
    }
    let mut closed_mrs = Vec::new();
    for mr in mrs.values().filter(|m| m.state == "opened") {
        ctx.gl.close_mr(mr.iid).await?;
        closed_mrs.push(format!("!{}", mr.iid));
    }
    let mut closed_tasks = Vec::new();
    for t in tasks.iter().filter(|t| !t.closed) {
        ctx.gl.close_issue(t.iid).await?;
        closed_tasks.push(format!("#{}", t.iid));
    }
    let list = |v: &[String]| {
        if v.is_empty() {
            "无".to_string()
        } else {
            v.join("、")
        }
    };
    let branch_line = branch.as_ref().map_or(String::new(), |b| {
        format!("\n\n集成分支 `{b}` 保留，需要删除时在 Symphony 的需求详情页确认。")
    });
    let body = format!(
        "<!-- symphony:cancelled -->\n**需求已取消**（{}，{}）\n\n{}\n\n关闭的 MR：{}\n关闭的子 Task：{}{branch_line}",
        ctx.actor.mention(),
        now_text(),
        quote(&reason),
        list(&closed_mrs),
        list(&closed_tasks),
    );
    ctx.gl.create_note(iid, &body).await?;
    ensure_record(ctx, &issue)?;
    event(ctx, iid, "cancelled", None, Some(&reason))?;
    close_cancelled(ctx, iid).await?;
    Ok(
        json!({"iid": iid, "closedMrs": closed_mrs, "closedTasks": closed_tasks, "integrationBranch": branch}),
    )
}

/// Delete the integration branch of a cancelled requirement.
pub async fn delete_integration_branch(ctx: &Ctx, iid: u64) -> Result<Value> {
    let _g = lock(ctx.project.id, iid).await;
    let issue = ctx.gl.issue(iid).await?;
    if !(issue.closed() && has_label(&issue.labels, LABEL_CANCELLED)) {
        return Err(WebPlatformError::Conflict(
            "只有已取消的需求可以删除集成分支".into(),
        ));
    }
    may_edit(ctx, iid).await?;
    let notes = ctx.gl.notes(iid).await?;
    let branch = anchor::integration_branch(&notes)
        .ok_or_else(|| WebPlatformError::NotFound("这个需求没有登记集成分支".into()))?;
    if ctx.gl.branch_exists(&branch).await? {
        ctx.gl.delete_branch(&branch).await?;
    }
    ctx.gl
        .create_note(
            iid,
            &format!(
                "<!-- symphony:branch-deleted -->\n集成分支 `{branch}` 已删除（{}，{}）",
                ctx.actor.mention(),
                now_text()
            ),
        )
        .await?;
    event(ctx, iid, "branch_deleted", None, Some(&branch))?;
    Ok(json!({"iid": iid, "deleted": branch}))
}

/// Open final MRs of a requirement: open MRs mentioning it that do not
/// target its integration branch.
pub async fn final_mrs(ctx: &Ctx, iid: u64) -> Result<Vec<MergeRequest>> {
    let notes = ctx.gl.notes(iid).await?;
    let branch = anchor::integration_branch(&notes);
    Ok(ctx
        .gl
        .related_mrs(iid)
        .await?
        .into_iter()
        .filter(|m| m.state == "opened")
        .filter(|m| branch.as_deref() != Some(m.target_branch.as_str()))
        .collect())
}

/// Merge Review confirmation (§6.2): a Maintainer confirms the heads they
/// reviewed; the merger skips item 9 for exactly these heads.
pub async fn merge_confirm(ctx: &Ctx, iid: u64, heads: &[String]) -> Result<Value> {
    let _g = lock(ctx.project.id, iid).await;
    let issue = open_issue(ctx, iid).await?;
    ensure_stage(&issue, &[Stage::MergeReview])?;
    ctx.require_maintainer().await?;
    let mrs = final_mrs(ctx, iid).await?;
    if mrs.is_empty() {
        return Err(WebPlatformError::Conflict("没有找到待合并的最终 MR".into()));
    }
    let seen: Vec<&str> = heads.iter().map(|h| h.trim()).collect();
    for mr in &mrs {
        let sha = mr.sha.as_deref().unwrap_or_default();
        if !seen.iter().any(|h| h.len() >= 7 && sha.starts_with(h)) {
            return Err(WebPlatformError::Conflict(format!(
                "!{} 有新的提交，请刷新后重新确认",
                mr.iid
            )));
        }
    }
    let mut lines = Vec::new();
    for mr in &mrs {
        let sha = mr.sha.clone().unwrap_or_default();
        store::add_merge_confirmation(
            &ctx.pool(),
            ctx.project.id,
            iid,
            &sha,
            Some(ctx.actor.user_id),
            &ctx.actor.username,
        )?;
        lines.push(format!("- !{} `{}`", mr.iid, &sha[..sha.len().min(12)]));
    }
    ctx.gl
        .create_note(
            iid,
            &format!(
                "<!-- symphony:merge-confirmed -->\n**确认合并**（{}，{}）：受保护路径的改动已由人确认。\n{}",
                ctx.actor.mention(),
                now_text(),
                lines.join("\n")
            ),
        )
        .await?;
    ensure_record(ctx, &issue)?;
    event(ctx, iid, "merge_confirmed", None, Some(&lines.join(" ")))?;
    ctx.gl.set_stage(iid, Stage::Merging, &[]).await?;
    Ok(done(&issue, Some(Stage::Merging)))
}

pub async fn merge_send_back(ctx: &Ctx, iid: u64, reason: &str) -> Result<Value> {
    let reason = required_text("退回理由", reason)?;
    let _g = lock(ctx.project.id, iid).await;
    let issue = open_issue(ctx, iid).await?;
    ensure_stage(&issue, &[Stage::MergeReview])?;
    ctx.require_maintainer().await?;
    ctx.gl
        .create_note(
            iid,
            &format!(
                "<!-- symphony:merge-sent-back -->\n**合并退回**（{}，{}）\n\n{}",
                ctx.actor.mention(),
                now_text(),
                quote(&reason)
            ),
        )
        .await?;
    ensure_record(ctx, &issue)?;
    event(ctx, iid, "merge_sent_back", None, Some(&reason))?;
    ctx.gl.set_stage(iid, Stage::InProgress, &[]).await?;
    Ok(done(&issue, Some(Stage::InProgress)))
}

/// "重试" on a failed requirement: removing `symphony/failed` resets
/// rust-platform's failure counters (§3.1, §5.6).
pub async fn retry(ctx: &Ctx, iid: u64) -> Result<Value> {
    let _g = lock(ctx.project.id, iid).await;
    let issue = open_issue(ctx, iid).await?;
    if !has_label(&issue.labels, LABEL_FAILED) {
        return Err(WebPlatformError::Conflict("需求没有失败".into()));
    }
    ctx.gl
        .create_note(
            iid,
            &format!(
                "<!-- symphony:retry -->\n**重试**（{}，{}）：失败计数清零。",
                ctx.actor.mention(),
                now_text()
            ),
        )
        .await?;
    ensure_record(ctx, &issue)?;
    event(ctx, iid, "retried", None, None)?;
    ctx.gl
        .edit_labels(iid, &[], &[LABEL_FAILED.to_string()])
        .await?;
    Ok(done(&issue, stage(&issue)))
}

/// Answer the agent's question from the inbox (§3.1): the answer goes to
/// the issue as a comment naming the person, then `symphony/blocked` is
/// removed. Approval blocks only lift through accept or send back.
pub async fn answer(ctx: &Ctx, iid: u64, text: &str) -> Result<Value> {
    let text = required_text("回答", text)?;
    let _g = lock(ctx.project.id, iid).await;
    let issue = open_issue(ctx, iid).await?;
    if !has_label(&issue.labels, LABEL_BLOCKED) {
        return Err(WebPlatformError::Conflict("需求没有在等待回答".into()));
    }
    if approval_blocked(ctx, &issue).await? {
        return Err(WebPlatformError::Conflict(
            "审批内容变化引起的阻塞只能接受变更或退回".into(),
        ));
    }
    ctx.gl
        .create_note(
            iid,
            &format!(
                "**回答**（{} 通过 Symphony 收件箱，{}）\n\n{}\n\n<!-- symphony:answer -->",
                ctx.actor.mention(),
                now_text(),
                defuse(&text)
            ),
        )
        .await?;
    ensure_record(ctx, &issue)?;
    event(ctx, iid, "answered", None, Some(&text))?;
    ctx.gl
        .edit_labels(iid, &[], &[LABEL_BLOCKED.to_string()])
        .await?;
    Ok(done(&issue, stage(&issue)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_in_people_text_are_defused_and_fences_outgrow_content() {
        assert_eq!(
            defuse("a <!-- symphony:spec --> b"),
            "a <!-- (quoted) symphony:spec --> b"
        );
        assert_eq!(fence_for("no code"), "```");
        assert_eq!(fence_for("```rust\nx\n```"), "````");
        assert_eq!(quote("a\nb"), "> a\n> b");
    }
}

//! Kanban stage columns (flow design §9): a pure label → (column, sub-state)
//! mapping. Display only: labels are never written here.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum StageColumn {
    Plan,
    Design,
    Build,
    Deploy,
    Maintain,
}

impl StageColumn {
    pub const ALL: [StageColumn; 5] = [
        StageColumn::Plan,
        StageColumn::Design,
        StageColumn::Build,
        StageColumn::Deploy,
        StageColumn::Maintain,
    ];

    pub fn title(self) -> &'static str {
        match self {
            StageColumn::Plan => "计划",
            StageColumn::Design => "设计",
            StageColumn::Build => "构建与测试",
            StageColumn::Deploy => "部署",
            StageColumn::Maintain => "运维",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            StageColumn::Plan => "intent",
            StageColumn::Design => "spec",
            StageColumn::Build => "plan → 实现 → 测试",
            StageColumn::Deploy => "代码审查与合并",
            StageColumn::Maintain => "近期完成 · 待分诊",
        }
    }
}

/// Ordered mapping; later stages win when several labels are present
/// (§9.4 "越靠后的阶段越优先").
const MAP: &[(&str, StageColumn, &str)] = &[
    ("Backlog", StageColumn::Plan, "待启动"),
    ("doc:intent", StageColumn::Plan, "起草 intent"),
    ("doc:intent-review", StageColumn::Plan, "待审 intent"),
    ("doc:spec", StageColumn::Design, "AI 写 spec"),
    ("doc:spec-review", StageColumn::Design, "待审 spec"),
    ("doc:plan", StageColumn::Build, "AI 拆 Task"),
    ("doc:plan-review", StageColumn::Build, "待审 plan"),
    ("Todo", StageColumn::Build, "排队"),
    ("symphony-claimed", StageColumn::Build, "实现中"),
    ("In Progress", StageColumn::Build, "实现中"),
    ("Rework", StageColumn::Build, "返工"),
    ("Testing", StageColumn::Build, "测试中"),
    ("Human Review", StageColumn::Deploy, "待审 MR"),
    ("Merging", StageColumn::Deploy, "合并中"),
    ("Merge Review", StageColumn::Deploy, "待确认合并"),
];

/// Labels the runner adds when an agent hands off on a blocker
/// (rust-platform `agent::validation`); they override the sub-state.
const BLOCKED: &[(&str, &str)] = &[
    ("blocked-access", "阻塞：缺工具或权限"),
    ("validation-blocked", "阻塞：验证未通过"),
    // Requirement flow (harness refactor §3.1).
    ("symphony/failed", "失败：等待处理"),
    ("symphony/blocked", "阻塞：等待回答"),
];

/// Labels that mark a status (used to detect label anomalies).
pub fn flow_labels() -> impl Iterator<Item = &'static str> {
    MAP.iter().map(|(l, _, _)| *l)
}

/// Labels the board must fetch explicitly (open issues).
pub fn query_labels() -> Vec<&'static str> {
    MAP.iter()
        .map(|(l, _, _)| *l)
        .filter(|l| *l != "Backlog")
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    pub column: StageColumn,
    pub sub_state: String,
    /// More than one status label on the issue.
    pub anomaly: bool,
    /// Waiting on a human (review states).
    pub waiting_human: bool,
    /// Why the labels look wrong (several status labels, or labels that
    /// disagree with the document state).
    pub anomaly_reason: Option<String>,
}

/// Place an open issue. Unlabeled issues are "待启动" in 计划.
pub fn place_open(labels: &[String]) -> Placement {
    let hits: Vec<&(&str, StageColumn, &str)> = MAP
        .iter()
        .filter(|(l, _, _)| labels.iter().any(|x| x == l))
        .collect();
    let anomaly = hits.iter().filter(|(l, _, _)| *l != "Backlog").count() > 1;
    let mut p = place_by_status(&hits, anomaly);
    if let Some((_, sub)) = BLOCKED.iter().find(|(l, _)| labels.iter().any(|x| x == l)) {
        p.sub_state = sub.to_string();
        p.waiting_human = true;
    }
    p
}

fn place_by_status(hits: &[&(&str, StageColumn, &str)], anomaly: bool) -> Placement {
    match hits.iter().max_by_key(|(_, c, _)| *c) {
        // Within the winning column take the last (most advanced) mapping.
        Some((_, col, _)) => {
            let (label, _, sub) = hits.iter().rev().find(|(_, c, _)| c == col).unwrap();
            Placement {
                column: *col,
                sub_state: sub.to_string(),
                anomaly,
                waiting_human: label.ends_with("-review")
                    || matches!(*label, "Human Review" | "Merge Review" | "doc:intent"),
                anomaly_reason: anomaly.then(|| "Issue 同时带有多个状态 label".to_string()),
            }
        }
        None => Placement {
            column: StageColumn::Plan,
            sub_state: "待启动".to_string(),
            anomaly: false,
            waiting_human: false,
            anomaly_reason: None,
        },
    }
}

/// Closed issues: "运维" unless rejected in the document flow.
pub fn place_closed() -> Placement {
    Placement {
        column: StageColumn::Maintain,
        sub_state: "已上线".to_string(),
        anomaly: false,
        waiting_human: false,
        anomaly_reason: None,
    }
}

/// Closed issues by their labels: cancelled requirements are "已取消".
pub fn place_closed_with(labels: &[String]) -> Placement {
    let mut p = place_closed();
    if labels.iter().any(|l| l == "symphony/cancelled") {
        p.sub_state = "已取消".to_string();
    }
    p
}

/// Labels of the implementation phase (a person moving a document-phase
/// issue to one of these bypasses the remaining gates).
const IMPL_STATUS: [&str; 7] = [
    "Todo",
    "symphony-claimed",
    "In Progress",
    "Rework",
    "Testing",
    "Human Review",
    "Merging",
];

/// Why the issue labels disagree with the document state (§4.1: shown, never
/// auto-corrected). `None` when they agree.
pub fn label_mismatch(state: crate::sdlc::model::FlowState, labels: &[String]) -> Option<String> {
    use crate::sdlc::model::{FlowState, DOC_LABELS};
    let has = |l: &str| labels.iter().any(|x| x == l);
    let doc_labels: Vec<&str> = DOC_LABELS.iter().copied().filter(|l| has(l)).collect();
    match state {
        FlowState::Rejected => None,
        FlowState::Todo => (!doc_labels.is_empty()).then(|| {
            format!(
                "label 与文档状态不一致：文档已合入，但 Issue 还带着 {}",
                doc_labels.join("、")
            )
        }),
        other => {
            let expected = other.doc_label()?;
            if IMPL_STATUS.iter().any(|l| has(l)) {
                return Some(format!(
                    "label 与文档状态不一致：文档处于 {expected}，Issue 已被手动改为实现阶段，按 track:fast 处理"
                ));
            }
            (!has(expected))
                .then(|| format!("label 与文档状态不一致：应为 {expected}，当前没有这个 label"))
        }
    }
}

/// Sub-state details only the flow knows (§9.2 已批准待合并).
pub fn refine_for_flow(
    p: &mut Placement,
    state: crate::sdlc::model::FlowState,
    waiting_for_ci: bool,
    merge_failed: bool,
) {
    if state == crate::sdlc::model::FlowState::PlanApprovedPendingMerge {
        p.sub_state = if merge_failed {
            "合并失败"
        } else if waiting_for_ci {
            "等待 CI"
        } else {
            "已批准待合并"
        }
        .to_string();
        p.waiting_human = false;
    }
}

/// `track:*` label shown on the card.
pub fn track_of(labels: &[String]) -> Option<String> {
    labels
        .iter()
        .find(|l| l.starts_with("track:"))
        .map(|l| l.trim_start_matches("track:").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn mapping() {
        assert_eq!(place_open(&l(&[])).column, StageColumn::Plan);
        assert_eq!(place_open(&l(&["Backlog"])).sub_state, "待启动");
        assert_eq!(
            place_open(&l(&["doc:intent-review"])).column,
            StageColumn::Plan
        );
        assert!(place_open(&l(&["doc:intent-review"])).waiting_human);
        assert_eq!(place_open(&l(&["doc:spec"])).column, StageColumn::Design);
        assert_eq!(
            place_open(&l(&["doc:plan-review"])).column,
            StageColumn::Build
        );
        assert_eq!(place_open(&l(&["Todo", "track:fast"])).sub_state, "排队");
        assert_eq!(place_open(&l(&["Testing"])).sub_state, "测试中");
        assert_eq!(
            place_open(&l(&["Human Review"])).column,
            StageColumn::Deploy
        );
        assert!(place_open(&l(&["Human Review"])).waiting_human);
        assert_eq!(place_closed().column, StageColumn::Maintain);
    }

    #[test]
    fn blocked_hand_off_is_shown_as_blocked() {
        let p = place_open(&l(&["Human Review", "blocked-access", "track:full"]));
        assert_eq!(p.column, StageColumn::Deploy);
        assert_eq!(p.sub_state, "阻塞：缺工具或权限");
        assert!(p.waiting_human);
        let p = place_open(&l(&["Human Review", "validation-blocked"]));
        assert_eq!(p.sub_state, "阻塞：验证未通过");
        assert!(p.waiting_human);
        assert_eq!(place_open(&l(&["Human Review"])).sub_state, "待审 MR");
    }

    #[test]
    fn later_stage_wins_and_flags_anomaly() {
        let p = place_open(&l(&["doc:spec", "In Progress"]));
        assert_eq!(p.column, StageColumn::Build);
        assert!(p.anomaly);
        let p = place_open(&l(&["Backlog", "Todo"]));
        assert!(!p.anomaly);
        assert_eq!(p.column, StageColumn::Build);
    }

    #[test]
    fn requirement_flow_labels() {
        // Harness refactor §3.1: Merge Review, blocked, failed, cancelled.
        let p = place_open(&l(&["Merge Review", "track:full"]));
        assert_eq!(p.column, StageColumn::Deploy);
        assert_eq!(p.sub_state, "待确认合并");
        assert!(p.waiting_human);
        assert!(!place_open(&l(&["Merging"])).waiting_human);
        assert!(place_open(&l(&["doc:intent"])).waiting_human);
        assert_eq!(place_open(&l(&["doc:spec"])).sub_state, "AI 写 spec");
        assert_eq!(place_open(&l(&["doc:plan"])).sub_state, "AI 拆 Task");
        let p = place_open(&l(&["In Progress", "symphony/blocked"]));
        assert_eq!(p.column, StageColumn::Build);
        assert_eq!(p.sub_state, "阻塞：等待回答");
        assert!(p.waiting_human);
        let p = place_open(&l(&["doc:plan", "symphony/failed"]));
        assert_eq!(p.sub_state, "失败：等待处理");
        assert!(p.waiting_human);
        assert_eq!(
            place_closed_with(&l(&["symphony/cancelled"])).sub_state,
            "已取消"
        );
        assert_eq!(place_closed_with(&l(&[])).sub_state, "已上线");
        assert!(query_labels().contains(&"Merge Review"));
    }

    #[test]
    fn track_label() {
        assert_eq!(track_of(&l(&["track:full", "x"])), Some("full".into()));
        assert_eq!(track_of(&l(&["x"])), None);
        assert!(!query_labels().contains(&"Backlog"));
    }

    #[test]
    fn label_mismatch_against_flow_state() {
        use crate::sdlc::model::FlowState;
        // Labels in sync with the document state.
        assert_eq!(
            label_mismatch(
                FlowState::PlanReview,
                &l(&["doc:plan-review", "track:plan"])
            ),
            None
        );
        assert_eq!(
            label_mismatch(
                FlowState::PlanApprovedPendingMerge,
                &l(&["doc:plan-review"])
            ),
            None
        );
        assert_eq!(
            label_mismatch(FlowState::Todo, &l(&["Todo", "track:plan"])),
            None
        );
        assert_eq!(label_mismatch(FlowState::Todo, &l(&["In Progress"])), None);
        // A person replaced the doc label by hand.
        let m = label_mismatch(FlowState::SpecReview, &l(&["doc:intent"])).unwrap();
        assert!(m.contains("doc:spec-review"), "{m}");
        // Manually moved to Todo during the document phase: treated as fast.
        let m = label_mismatch(FlowState::PlanReview, &l(&["Todo"])).unwrap();
        assert!(m.contains("按 track:fast 处理"), "{m}");
        // Merged documents but a doc label is left.
        let m = label_mismatch(FlowState::Todo, &l(&["doc:plan-review", "Todo"])).unwrap();
        assert!(m.contains("doc:plan-review"), "{m}");
        assert_eq!(label_mismatch(FlowState::Rejected, &l(&[])), None);
    }

    #[test]
    fn pending_merge_sub_state() {
        use crate::sdlc::model::FlowState;
        let mut p = place_open(&l(&["doc:plan-review"]));
        refine_for_flow(&mut p, FlowState::PlanApprovedPendingMerge, false, false);
        assert_eq!(p.sub_state, "已批准待合并");
        assert!(!p.waiting_human, "approved: no human gate left");
        refine_for_flow(&mut p, FlowState::PlanApprovedPendingMerge, true, false);
        assert_eq!(p.sub_state, "等待 CI");
        refine_for_flow(&mut p, FlowState::PlanApprovedPendingMerge, false, true);
        assert_eq!(p.sub_state, "合并失败");
        let mut q = place_open(&l(&["doc:plan-review"]));
        refine_for_flow(&mut q, FlowState::PlanReview, false, false);
        assert_eq!(q.sub_state, "待审 plan");
    }
}

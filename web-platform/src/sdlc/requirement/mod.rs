//! Requirement flow carried by GitLab issues
//! (docs/方案/harness-runner-refactor-design.md §3, §4).
//!
//! The parent issue's label is its stage; the issue description, the
//! `symphony:spec` note and the `symphony:tasks` note are the reviewed
//! content. Approvals live only in this database (§3.4) and are read by
//! rust-platform through the internal API (appendix D.2). Only GitLab
//! projects use this flow.

pub mod anchor;
pub mod context;
pub mod detail;
pub mod gates;
pub mod gitlab;
pub mod inbox;
pub mod intent;
pub mod internal;
pub mod runs;
pub mod settings;
pub mod signal;
pub mod store;
pub mod template;

use serde::{Deserialize, Serialize};

/// Added by the harness when it needs a human decision.
pub const LABEL_BLOCKED: &str = "symphony/blocked";
/// Added by rust-platform when a stage group failed too often.
pub const LABEL_FAILED: &str = "symphony/failed";
/// Added when a requirement was cancelled (with the issue closed).
pub const LABEL_CANCELLED: &str = "symphony/cancelled";
pub const LABEL_FEATURE: &str = "type/feature";
pub const LABEL_BUG: &str = "type/bug";

/// Stages in resolution priority (design §3.1): with several stage labels
/// on an issue the first one in this list wins.
pub const PRIORITY: [Stage; 10] = [
    Stage::MergeReview,
    Stage::Merging,
    Stage::InProgress,
    Stage::Todo,
    Stage::PlanReview,
    Stage::Plan,
    Stage::SpecReview,
    Stage::Spec,
    Stage::IntentReview,
    Stage::Intent,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Intent,
    IntentReview,
    Spec,
    SpecReview,
    Plan,
    PlanReview,
    Todo,
    InProgress,
    Merging,
    MergeReview,
}

fn normalize_label(label: &str) -> String {
    label.trim().to_lowercase().replace([' ', '-'], "_")
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Intent => "doc:intent",
            Self::IntentReview => "doc:intent-review",
            Self::Spec => "doc:spec",
            Self::SpecReview => "doc:spec-review",
            Self::Plan => "doc:plan",
            Self::PlanReview => "doc:plan-review",
            Self::Todo => "Todo",
            Self::InProgress => "In Progress",
            Self::Merging => "Merging",
            Self::MergeReview => "Merge Review",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let n = normalize_label(s);
        PRIORITY
            .into_iter()
            .find(|st| normalize_label(st.label()) == n)
    }

    /// Stage of an issue from its labels, by [`PRIORITY`].
    pub fn from_labels<S: AsRef<str>>(labels: &[S]) -> Option<Self> {
        Self::all_in_labels(labels).first().copied()
    }

    /// Every stage label present, in priority order.
    pub fn all_in_labels<S: AsRef<str>>(labels: &[S]) -> Vec<Self> {
        PRIORITY
            .into_iter()
            .filter(|st| {
                labels
                    .iter()
                    .any(|l| normalize_label(l.as_ref()) == normalize_label(st.label()))
            })
            .collect()
    }

    /// Stages a person has to act on (design §3.1 "人工").
    pub fn is_human(self) -> bool {
        matches!(
            self,
            Self::Intent
                | Self::IntentReview
                | Self::SpecReview
                | Self::PlanReview
                | Self::MergeReview
        )
    }

    /// Development stages: send-back to Spec or Plan starts from here (§3.5).
    pub fn is_development(self) -> bool {
        matches!(
            self,
            Self::Todo | Self::InProgress | Self::Merging | Self::MergeReview
        )
    }

    /// Gate decided in this review stage.
    pub fn review_gate(self) -> Option<Gate> {
        match self {
            Self::IntentReview => Some(Gate::G1),
            Self::SpecReview => Some(Gate::G2),
            Self::PlanReview => Some(Gate::G3),
            _ => None,
        }
    }
}

/// Every stage label, for replacing the current one.
pub fn stage_labels() -> Vec<String> {
    PRIORITY.iter().map(|s| s.label().to_string()).collect()
}

/// Whether `labels` contains `label` (case-insensitive, as GitLab compares).
pub fn has_label<S: AsRef<str>>(labels: &[S], label: &str) -> bool {
    labels
        .iter()
        .any(|l| l.as_ref().eq_ignore_ascii_case(label))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Gate {
    G1,
    G2,
    G3,
}

pub const GATES: [Gate; 3] = [Gate::G1, Gate::G2, Gate::G3];

impl Gate {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::G1 => "G1",
            Self::G2 => "G2",
            Self::G3 => "G3",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_uppercase().as_str() {
            "G1" => Some(Self::G1),
            "G2" => Some(Self::G2),
            "G3" => Some(Self::G3),
            _ => None,
        }
    }

    pub fn review_stage(self) -> Stage {
        match self {
            Self::G1 => Stage::IntentReview,
            Self::G2 => Stage::SpecReview,
            Self::G3 => Stage::PlanReview,
        }
    }

    /// Stage after approval.
    pub fn approved_stage(self) -> Stage {
        match self {
            Self::G1 => Stage::Spec,
            Self::G2 => Stage::Plan,
            Self::G3 => Stage::Todo,
        }
    }

    /// Stage after "要求修改" (design §3.4).
    pub fn changes_stage(self) -> Stage {
        match self {
            Self::G1 => Stage::Intent,
            Self::G2 => Stage::Spec,
            Self::G3 => Stage::Plan,
        }
    }

    /// What the gate anchors, for people.
    pub fn content_name(self) -> &'static str {
        match self {
            Self::G1 => "intent",
            Self::G2 => "spec",
            Self::G3 => "Task 清单",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Track {
    Full,
    Plan,
    Fast,
}

impl Track {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Plan => "plan",
            Self::Fast => "fast",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "full" => Some(Self::Full),
            "plan" => Some(Self::Plan),
            "fast" => Some(Self::Fast),
            _ => None,
        }
    }

    pub fn label(self) -> String {
        format!("track:{}", self.as_str())
    }

    /// Gates waived by the track, recorded by Symphony (design §3.1).
    pub fn exempt(self) -> &'static [Gate] {
        match self {
            Self::Full => &[],
            Self::Plan => &[Gate::G1, Gate::G2],
            Self::Fast => &[Gate::G1, Gate::G2, Gate::G3],
        }
    }

    /// First stage of a new requirement on this track.
    pub fn start_stage(self) -> Stage {
        match self {
            Self::Full => Stage::IntentReview,
            Self::Plan => Stage::Plan,
            Self::Fast => Stage::Todo,
        }
    }
}

/// Requirement kind: feature request or defect (design §4.4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Feature,
    Bug,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Feature => "feature",
            Self::Bug => "bug",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "feature" => Some(Self::Feature),
            "bug" => Some(Self::Bug),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Feature => LABEL_FEATURE,
            Self::Bug => LABEL_BUG,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_resolution_follows_priority_and_ignores_case() {
        assert_eq!(
            Stage::from_labels(&["doc:spec", "merging", "type/bug"]),
            Some(Stage::Merging)
        );
        assert_eq!(
            Stage::from_labels(&["in progress"]),
            Some(Stage::InProgress)
        );
        assert_eq!(Stage::from_labels(&["type/bug"]), None);
        assert_eq!(Stage::parse("doc:plan-review"), Some(Stage::PlanReview));
        assert_eq!(
            Stage::all_in_labels(&["Todo", "doc:plan-review"]),
            vec![Stage::Todo, Stage::PlanReview]
        );
    }

    #[test]
    fn gates_move_issues_between_stages() {
        assert_eq!(Gate::G1.approved_stage(), Stage::Spec);
        assert_eq!(Gate::G3.approved_stage(), Stage::Todo);
        assert_eq!(Gate::G2.changes_stage(), Stage::Spec);
        assert_eq!(Stage::PlanReview.review_gate(), Some(Gate::G3));
        assert!(Gate::G1 < Gate::G3);
        assert_eq!(Track::Plan.exempt(), &[Gate::G1, Gate::G2]);
        assert_eq!(Track::Fast.start_stage(), Stage::Todo);
    }
}

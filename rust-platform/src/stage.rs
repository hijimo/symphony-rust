//! Requirement lifecycle stages of a parent issue (design §3.1).
//!
//! Every stage is a fixed GitLab label. Harness stages are dispatched to
//! kiro-cli, `Merging` is handled by the merger, the rest wait for people.

/// Label added by the harness when it needs a human decision.
pub const LABEL_BLOCKED: &str = "symphony/blocked";
/// Label added by Symphony when a stage group failed too often.
pub const LABEL_FAILED: &str = "symphony/failed";
/// Label added when a requirement was cancelled.
pub const LABEL_CANCELLED: &str = "symphony/cancelled";

/// Stages in resolution priority: when an issue carries several stage
/// labels, the first one in this list wins (design §3.1).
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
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

/// Failure counters are kept per stage group (design §5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StageGroup {
    Spec,
    Plan,
    Dev,
}

/// A harness run of the requirement flow, as its prompt sees it (design §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageRun {
    pub stage: Stage,
    /// 1-based: the n-th run of this stage group for the issue.
    pub run_index: u32,
    /// Failures the stage group counted before this run.
    pub failure_count: u32,
}

impl StageRun {
    /// Prompt section of the run: `spec`, `plan` or `dev`.
    pub fn prompt_key(&self) -> Option<&'static str> {
        self.stage.group().map(StageGroup::as_str)
    }
}

impl StageGroup {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spec => "spec",
            Self::Plan => "plan",
            Self::Dev => "dev",
        }
    }
}

/// Approval gates (design §3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Gate {
    G1,
    G2,
    G3,
}

impl Gate {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::G1 => "G1",
            Self::G2 => "G2",
            Self::G3 => "G3",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "G1" => Some(Self::G1),
            "G2" => Some(Self::G2),
            "G3" => Some(Self::G3),
            _ => None,
        }
    }

    /// Review stage an issue returns to when this gate's approval is lost.
    pub fn review_stage(self) -> Stage {
        match self {
            Self::G1 => Stage::IntentReview,
            Self::G2 => Stage::SpecReview,
            Self::G3 => Stage::PlanReview,
        }
    }
}

/// `state` key used by trackers: lowercase, spaces and `-` as `_`
/// (same rule as `models::normalize_state`).
pub fn normalize(label: &str) -> String {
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

    /// Stage of a label or normalized state key (`doc:spec-review`,
    /// `doc:spec_review`, `In Progress`, `in_progress`).
    pub fn parse(s: &str) -> Option<Self> {
        let n = normalize(s);
        PRIORITY.into_iter().find(|st| normalize(st.label()) == n)
    }

    /// Stage of an issue from its labels, by [`PRIORITY`]. Labels compare
    /// case-insensitively.
    pub fn from_labels<S: AsRef<str>>(labels: &[S]) -> Option<Self> {
        PRIORITY.into_iter().find(|st| {
            labels
                .iter()
                .any(|l| normalize(l.as_ref()) == normalize(st.label()))
        })
    }

    /// Stage labels present on an issue (used to report conflicts).
    pub fn all_in_labels<S: AsRef<str>>(labels: &[S]) -> Vec<Self> {
        PRIORITY
            .into_iter()
            .filter(|st| {
                labels
                    .iter()
                    .any(|l| normalize(l.as_ref()) == normalize(st.label()))
            })
            .collect()
    }

    /// Stages started as a harness run.
    pub fn is_harness(self) -> bool {
        matches!(
            self,
            Self::Spec | Self::Plan | Self::Todo | Self::InProgress
        )
    }

    /// Spec and Plan runs must not change code (design §5.5).
    pub fn is_read_only(self) -> bool {
        matches!(self, Self::Spec | Self::Plan)
    }

    pub fn group(self) -> Option<StageGroup> {
        match self {
            Self::Spec => Some(StageGroup::Spec),
            Self::Plan => Some(StageGroup::Plan),
            Self::Todo | Self::InProgress | Self::Merging => Some(StageGroup::Dev),
            _ => None,
        }
    }

    /// Gates that must hold before this stage may start (design §3.4).
    pub fn required_gates(self) -> &'static [Gate] {
        match self {
            Self::Spec => &[Gate::G1],
            Self::Plan => &[Gate::G1, Gate::G2],
            Self::Todo | Self::InProgress | Self::Merging => &[Gate::G1, Gate::G2, Gate::G3],
            _ => &[],
        }
    }

    /// Dispatch order: earlier stages first (design §5.7).
    pub fn dispatch_rank(self) -> u8 {
        match self {
            Self::Spec => 0,
            Self::Plan => 1,
            Self::Merging => 2,
            Self::Todo => 3,
            Self::InProgress => 4,
            _ => 9,
        }
    }

    /// Stage changes the harness may make in a run that started in `self`
    /// (design §3.2). Staying in the same stage is always allowed.
    pub fn harness_may_move_to(self, to: Stage) -> bool {
        to == self
            || matches!(
                (self, to),
                (Self::Spec, Self::SpecReview)
                    | (Self::Plan, Self::PlanReview)
                    | (Self::Todo, Self::InProgress)
                    | (Self::Todo, Self::Merging)
                    | (Self::InProgress, Self::Merging)
            )
    }

    /// Every stage label, in [`PRIORITY`] order.
    pub fn all_labels() -> Vec<&'static str> {
        PRIORITY.iter().map(|s| s.label()).collect()
    }
}

/// Labels of stages Symphony acts on (harness runs and the merger); the
/// tracker's candidate query uses them.
pub fn dispatch_labels() -> Vec<String> {
    [
        Stage::Spec,
        Stage::Plan,
        Stage::Todo,
        Stage::InProgress,
        Stage::Merging,
    ]
    .iter()
    .map(|s| s.label().to_string())
    .collect()
}

/// Stage labels where people act. Known to the tracker as workflow states,
/// so a stage change removes them.
pub fn waiting_labels() -> Vec<String> {
    PRIORITY
        .iter()
        .filter(|s| !dispatch_labels().iter().any(|d| d == s.label()))
        .map(|s| s.label().to_string())
        .collect()
}

/// Symphony's marker labels. They sit next to the stage label and are not
/// workflow states (a stage change keeps them).
pub const MARKER_LABELS: [&str; 3] = [LABEL_BLOCKED, LABEL_FAILED, LABEL_CANCELLED];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_round_trip_through_parse() {
        for st in PRIORITY {
            assert_eq!(Stage::parse(st.label()), Some(st));
            assert_eq!(Stage::parse(&normalize(st.label())), Some(st));
        }
        assert_eq!(Stage::parse("in_progress"), Some(Stage::InProgress));
        assert_eq!(Stage::parse("Human Review"), None);
    }

    #[test]
    fn several_labels_resolve_by_priority() {
        assert_eq!(
            Stage::from_labels(&["doc:spec", "todo", "doc:plan-review"]),
            Some(Stage::Todo)
        );
        assert_eq!(
            Stage::from_labels(&["Merge Review", "Merging"]),
            Some(Stage::MergeReview)
        );
        assert_eq!(Stage::from_labels(&["type/bug"]), None);
        assert_eq!(
            Stage::all_in_labels(&["doc:spec", "Todo"]),
            vec![Stage::Todo, Stage::Spec]
        );
    }

    #[test]
    fn harness_transitions_follow_the_design_table() {
        assert!(Stage::Spec.harness_may_move_to(Stage::SpecReview));
        assert!(Stage::Spec.harness_may_move_to(Stage::Spec));
        assert!(!Stage::Spec.harness_may_move_to(Stage::Todo));
        assert!(!Stage::Plan.harness_may_move_to(Stage::Todo));
        assert!(Stage::InProgress.harness_may_move_to(Stage::Merging));
        assert!(!Stage::InProgress.harness_may_move_to(Stage::Spec));
        assert!(!Stage::Merging.harness_may_move_to(Stage::InProgress));
    }

    #[test]
    fn groups_gates_and_order() {
        assert_eq!(Stage::Todo.group(), Some(StageGroup::Dev));
        assert_eq!(Stage::Merging.group(), Some(StageGroup::Dev));
        assert_eq!(Stage::SpecReview.group(), None);
        assert_eq!(Stage::Plan.required_gates(), &[Gate::G1, Gate::G2]);
        assert!(Stage::Spec.dispatch_rank() < Stage::InProgress.dispatch_rank());
        assert!(Stage::Spec.is_read_only() && !Stage::Todo.is_read_only());
        assert_eq!(Gate::G2.review_stage(), Stage::SpecReview);
    }
}

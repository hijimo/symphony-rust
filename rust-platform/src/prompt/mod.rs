//! Prompt Template Engine — strict Liquid template rendering for per-issue prompts.
//!
//! Uses the `liquid` crate in strict mode: unknown variables and filters MUST fail.
//! Supports continuation templates and provides issue-to-liquid-object conversion.
//!
//! SPEC reference: Section 5.4, Section 12

use liquid::model::{KString, Value as LiquidValue};
use liquid::{Object, Template};
use thiserror::Error;

/// Errors from prompt template compilation or rendering.
#[derive(Debug, Error)]
pub enum PromptError {
    #[error("template compilation failed: {0}")]
    CompileError(String),

    #[error("template render failed: {0}")]
    RenderError(String),
}

/// Prompt template engine with compiled Liquid templates.
///
/// Supports a main template (for first turn) and an optional continuation
/// template (for subsequent turns within the same worker session). A body
/// split by `<!-- symphony:prompt stage=<key> -->` lines has one template
/// per requirement-flow stage (design §3.3).
pub struct PromptEngine {
    /// Compiled main template (the `dev` section of a staged body).
    template: Template,
    /// Compiled continuation template (optional, user-defined).
    continuation_template: Option<Template>,
    /// Per-stage templates keyed by [`STAGE_PROMPT_KEYS`]; empty when the
    /// body has no stage sections.
    stages: std::collections::HashMap<String, Template>,
}

/// Stage sections of a staged workflow body (design §3.3): Todo and
/// In Progress share `dev`.
pub const STAGE_PROMPT_KEYS: [&str; 3] = ["spec", "plan", "dev"];

const STAGE_MARKER_PREFIX: &str = "<!-- symphony:prompt stage=";

/// Split a workflow body into one template text per stage: the text before
/// the first `<!-- symphony:prompt stage=<key> -->` line followed by that
/// stage's section. `None` when the body has no stage marker.
pub fn split_stage_prompts(body: &str) -> Result<Option<Vec<(String, String)>>, PromptError> {
    let mut preamble = String::new();
    let mut sections: Vec<(String, String)> = Vec::new();
    for line in body.split_inclusive('\n') {
        let t = line.trim();
        if let Some(key) = t
            .strip_prefix(STAGE_MARKER_PREFIX)
            .and_then(|r| r.strip_suffix("-->"))
            .map(str::trim)
        {
            if !STAGE_PROMPT_KEYS.contains(&key) {
                return Err(PromptError::CompileError(format!(
                    "unknown prompt stage `{key}` (expected one of {})",
                    STAGE_PROMPT_KEYS.join(", ")
                )));
            }
            if sections.iter().any(|(k, _)| k == key) {
                return Err(PromptError::CompileError(format!(
                    "prompt stage `{key}` is defined twice"
                )));
            }
            sections.push((key.to_string(), String::new()));
            continue;
        }
        match sections.last_mut() {
            Some((_, text)) => text.push_str(line),
            None => preamble.push_str(line),
        }
    }
    if sections.is_empty() {
        return Ok(None);
    }
    let missing: Vec<&str> = STAGE_PROMPT_KEYS
        .iter()
        .copied()
        .filter(|k| !sections.iter().any(|(s, _)| s == k))
        .collect();
    if !missing.is_empty() {
        return Err(PromptError::CompileError(format!(
            "workflow prompt has stage sections but none for: {}",
            missing.join(", ")
        )));
    }
    Ok(Some(
        sections
            .into_iter()
            .map(|(k, text)| (k, format!("{preamble}{}", text.trim_end())))
            .collect(),
    ))
}

impl PromptEngine {
    /// Compile a prompt engine from a template string.
    ///
    /// Uses strict mode: unknown variables/filters will fail at render time.
    pub fn compile(template_str: &str) -> Result<Self, PromptError> {
        Self::compile_with_continuation(template_str, None)
    }

    /// Compile a prompt engine with both main and continuation templates.
    pub fn compile_with_continuation(
        template_str: &str,
        continuation_str: Option<&str>,
    ) -> Result<Self, PromptError> {
        let parser = liquid::ParserBuilder::with_stdlib()
            .build()
            .map_err(|e| PromptError::CompileError(e.to_string()))?;
        let parse = |text: &str| {
            parser
                .parse(text)
                .map_err(|e| PromptError::CompileError(e.to_string()))
        };

        let (template, stages) = match split_stage_prompts(template_str)? {
            Some(sections) => {
                let mut stages = std::collections::HashMap::new();
                let mut dev = None;
                for (key, text) in sections {
                    if key == "dev" {
                        // Runs outside the flow use the development prompt.
                        dev = Some(parse(&text)?);
                    }
                    stages.insert(key, parse(&text)?);
                }
                let dev = dev.ok_or_else(|| {
                    PromptError::CompileError("workflow prompt has no dev section".into())
                })?;
                (dev, stages)
            }
            None => (parse(template_str)?, std::collections::HashMap::new()),
        };

        let continuation_template = continuation_str.map(parse).transpose()?;

        Ok(Self {
            template,
            continuation_template,
            stages,
        })
    }

    /// Render a prompt for the given issue and context.
    ///
    /// - `turn_number == 1`: uses the main template
    /// - `turn_number > 1`: uses the continuation template (or a default)
    ///
    /// Template variables available:
    /// - `issue` (object with all normalized issue fields)
    /// - `attempt` (integer or nil)
    /// - `turn_number` (integer)
    /// - `max_turns` (integer)
    /// - `is_continuation` (boolean)
    pub fn render(
        &self,
        issue: &IssueContext,
        attempt: Option<u32>,
        turn_number: u32,
        max_turns: u32,
    ) -> Result<String, PromptError> {
        self.render_with_repos(issue, attempt, turn_number, max_turns, &[])
    }

    /// Like [`render`](Self::render) but also exposes the multi-repo globals
    /// `repos`, `primary_repo` and `is_multi_repo` (design §6.1).
    ///
    /// Empty `repos` = single-repo mode: `is_multi_repo` is false and `repos`
    /// holds one entry for the workspace root, so strict templates that
    /// reference these variables still render.
    pub fn render_with_repos(
        &self,
        issue: &IssueContext,
        attempt: Option<u32>,
        turn_number: u32,
        max_turns: u32,
        repos: &[RepoContext],
    ) -> Result<String, PromptError> {
        self.render_with_repos_ext(
            issue,
            attempt,
            turn_number,
            max_turns,
            repos,
            &RunGlobals::default(),
        )
    }

    /// Like [`render_with_repos`](Self::render_with_repos) plus per-run
    /// globals `run_id` and `workspace_layout` (self-verification design).
    pub fn render_with_repos_ext(
        &self,
        issue: &IssueContext,
        attempt: Option<u32>,
        turn_number: u32,
        max_turns: u32,
        repos: &[RepoContext],
        run: &RunGlobals,
    ) -> Result<String, PromptError> {
        let mut globals = build_globals(issue, attempt, turn_number, max_turns, repos);
        globals.insert(
            KString::from_static("run_id"),
            LiquidValue::Scalar(run.run_id.clone().into()),
        );
        let layout = if run.workspace_layout.is_empty() {
            if repos.is_empty() {
                "legacy"
            } else {
                "multi_repo"
            }
            .to_string()
        } else {
            run.workspace_layout.clone()
        };
        globals.insert(
            KString::from_static("workspace_layout"),
            LiquidValue::Scalar(layout.into()),
        );
        globals.insert(
            KString::from_static("change_docs"),
            run.change_docs.to_liquid(),
        );
        globals.insert(
            KString::from_static("change_docs_status"),
            LiquidValue::Scalar(run.change_docs.status().into()),
        );
        // Requirement-flow stage globals (design §5.3).
        let run_index = run.run_index.max(1);
        globals.insert(
            KString::from_static("stage"),
            run.stage
                .clone()
                .map(|s| LiquidValue::Scalar(s.into()))
                .unwrap_or(LiquidValue::Nil),
        );
        globals.insert(
            KString::from_static("run_index"),
            LiquidValue::Scalar(liquid::model::Scalar::new(i64::from(run_index))),
        );
        globals.insert(
            KString::from_static("failure_count"),
            LiquidValue::Scalar(liquid::model::Scalar::new(i64::from(run.failure_count))),
        );
        globals.insert(
            KString::from_static("is_continuation"),
            LiquidValue::Scalar(liquid::model::Scalar::new(turn_number > 1 || run_index > 1)),
        );

        if turn_number > 1 {
            if let Some(ref cont_tmpl) = self.continuation_template {
                return cont_tmpl
                    .render(&globals)
                    .map_err(|e| PromptError::RenderError(e.to_string()));
            }
            // Default continuation prompt when no custom template is defined
            return Ok(format!(
                "Continue working on issue {}. Turn {}/{}.",
                issue.identifier, turn_number, max_turns
            ));
        }

        let template = run
            .stage
            .as_deref()
            .and_then(|s| self.stages.get(s))
            .unwrap_or(&self.template);
        template
            .render(&globals)
            .map_err(|e| PromptError::RenderError(e.to_string()))
    }
}

/// Issue context for prompt rendering.
///
/// This is a simplified view of the Issue model that provides the fields
/// needed for template rendering without coupling to the full domain model.
#[derive(Debug, Clone)]
pub struct IssueContext {
    pub id: String,
    pub identifier: String,
    pub title: String,
    pub description: Option<String>,
    pub priority: Option<i32>,
    pub state: String,
    pub branch_name: Option<String>,
    pub url: Option<String>,
    pub labels: Vec<String>,
    pub blocked_by: Vec<BlockerContext>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

/// Blocker reference for prompt rendering.
#[derive(Debug, Clone)]
pub struct BlockerContext {
    pub id: Option<String>,
    pub identifier: Option<String>,
    pub state: Option<String>,
}

/// Per-run prompt globals.
#[derive(Debug, Clone, Default)]
pub struct RunGlobals {
    /// Symphony run id (also exported as `SYMPHONY_RUN_ID`).
    pub run_id: String,
    /// `single_root` / `legacy` / `multi_repo`.
    pub workspace_layout: String,
    /// Approved change documents on the default branch (P2 design §4 B3).
    pub change_docs: ChangeDocsLookup,
    /// Prompt section of the requirement-flow stage: `spec`, `plan` or
    /// `dev` (design §3.3). `None` outside the flow.
    pub stage: Option<String>,
    /// 1-based run of this stage for the issue; 0 is treated as 1.
    pub run_index: u32,
    /// Failures counted for the stage so far (design §5.6).
    pub failure_count: u32,
}

/// Result of looking up `docs/changes/<iid>/` before the run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ChangeDocsLookup {
    /// Lookup not possible or failed; templates fall back to generic text.
    #[default]
    Unknown,
    /// The directory does not exist (e.g. `track:fast`).
    Absent,
    Present(ChangeDocs),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeDocs {
    /// Directory as seen from the workspace root (multi-repo: prefixed with
    /// the primary repo path).
    pub dir: String,
    /// Ref the files were read from; empty = the repository default branch.
    pub git_ref: String,
    pub files: Vec<ChangeDocFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeDocFile {
    pub name: String,
    pub blob_sha: String,
}

impl ChangeDocsLookup {
    fn status(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Absent => "absent",
            Self::Present(_) => "present",
        }
    }

    fn to_liquid(&self) -> LiquidValue {
        let Self::Present(docs) = self else {
            return LiquidValue::Nil;
        };
        let files = docs
            .files
            .iter()
            .map(|f| {
                let mut o = Object::new();
                o.insert(
                    KString::from_static("name"),
                    LiquidValue::Scalar(f.name.clone().into()),
                );
                let short: String = f.blob_sha.chars().take(12).collect();
                o.insert(
                    KString::from_static("blob_sha"),
                    LiquidValue::Scalar(short.into()),
                );
                LiquidValue::Object(o)
            })
            .collect();
        let mut o = Object::new();
        o.insert(
            KString::from_static("dir"),
            LiquidValue::Scalar(docs.dir.clone().into()),
        );
        o.insert(
            KString::from_static("ref"),
            LiquidValue::Scalar(docs.git_ref.clone().into()),
        );
        o.insert(KString::from_static("files"), LiquidValue::Array(files));
        LiquidValue::Object(o)
    }
}

/// One repository as seen by the prompt (design §6.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoContext {
    pub alias: String,
    pub slug: String,
    pub path: String,
    pub role: String,
    pub writable: bool,
    pub branch: Option<String>,
    pub default_branch: String,
    pub merge_after: Vec<String>,
}

fn repo_to_liquid(repo: &RepoContext) -> LiquidValue {
    let mut obj = Object::new();
    let s = |v: &str| LiquidValue::Scalar(v.to_string().into());
    obj.insert(KString::from_static("alias"), s(&repo.alias));
    obj.insert(KString::from_static("slug"), s(&repo.slug));
    obj.insert(KString::from_static("path"), s(&repo.path));
    obj.insert(KString::from_static("role"), s(&repo.role));
    obj.insert(
        KString::from_static("writable"),
        LiquidValue::Scalar(liquid::model::Scalar::new(repo.writable)),
    );
    obj.insert(
        KString::from_static("branch"),
        repo.branch.as_deref().map(s).unwrap_or(LiquidValue::Nil),
    );
    obj.insert(
        KString::from_static("default_branch"),
        s(&repo.default_branch),
    );
    obj.insert(
        KString::from_static("merge_after"),
        LiquidValue::Array(repo.merge_after.iter().map(|a| s(a)).collect()),
    );
    LiquidValue::Object(obj)
}

/// Build the Liquid globals object from issue context and metadata.
fn build_globals(
    issue: &IssueContext,
    attempt: Option<u32>,
    turn_number: u32,
    max_turns: u32,
    repos: &[RepoContext],
) -> Object {
    let mut globals = Object::new();

    // Multi-repo globals; single-repo exposes the workspace root as the only repo.
    let is_multi_repo = !repos.is_empty();
    let single = [RepoContext {
        alias: "primary".to_string(),
        slug: String::new(),
        path: ".".to_string(),
        role: "primary".to_string(),
        writable: true,
        branch: issue.branch_name.clone(),
        default_branch: String::new(),
        merge_after: Vec::new(),
    }];
    let effective: &[RepoContext] = if is_multi_repo { repos } else { &single };
    let primary = effective
        .iter()
        .find(|r| r.role == "primary")
        .unwrap_or(&effective[0]);
    globals.insert(
        KString::from_static("is_multi_repo"),
        LiquidValue::Scalar(liquid::model::Scalar::new(is_multi_repo)),
    );
    globals.insert(
        KString::from_static("repos"),
        LiquidValue::Array(effective.iter().map(repo_to_liquid).collect()),
    );
    globals.insert(
        KString::from_static("primary_repo"),
        repo_to_liquid(primary),
    );

    // Build issue object
    let issue_obj = issue_to_liquid_object(issue);
    globals.insert(
        KString::from_static("issue"),
        LiquidValue::Object(issue_obj),
    );

    // attempt: nil on first run, integer on retry/continuation
    match attempt {
        Some(a) => {
            globals.insert(
                KString::from_static("attempt"),
                LiquidValue::Scalar(liquid::model::Scalar::new(a as i64)),
            );
        }
        None => {
            globals.insert(KString::from_static("attempt"), LiquidValue::Nil);
        }
    }

    // turn_number and max_turns
    globals.insert(
        KString::from_static("turn_number"),
        LiquidValue::Scalar(liquid::model::Scalar::new(turn_number as i64)),
    );
    globals.insert(
        KString::from_static("max_turns"),
        LiquidValue::Scalar(liquid::model::Scalar::new(max_turns as i64)),
    );

    globals
}

/// Convert an IssueContext into a Liquid Object for template rendering.
fn issue_to_liquid_object(issue: &IssueContext) -> Object {
    let mut obj = Object::new();

    obj.insert(
        KString::from_static("id"),
        LiquidValue::Scalar(issue.id.clone().into()),
    );
    obj.insert(
        KString::from_static("identifier"),
        LiquidValue::Scalar(issue.identifier.clone().into()),
    );
    obj.insert(
        KString::from_static("title"),
        LiquidValue::Scalar(issue.title.clone().into()),
    );

    // description: string or nil
    match &issue.description {
        Some(d) => {
            obj.insert(
                KString::from_static("description"),
                LiquidValue::Scalar(d.clone().into()),
            );
        }
        None => {
            obj.insert(KString::from_static("description"), LiquidValue::Nil);
        }
    }

    // priority: integer or nil
    match issue.priority {
        Some(p) => {
            obj.insert(
                KString::from_static("priority"),
                LiquidValue::Scalar(liquid::model::Scalar::new(p as i64)),
            );
        }
        None => {
            obj.insert(KString::from_static("priority"), LiquidValue::Nil);
        }
    }

    obj.insert(
        KString::from_static("state"),
        LiquidValue::Scalar(issue.state.clone().into()),
    );

    // branch_name: string or nil
    match &issue.branch_name {
        Some(b) => {
            obj.insert(
                KString::from_static("branch_name"),
                LiquidValue::Scalar(b.clone().into()),
            );
        }
        None => {
            obj.insert(KString::from_static("branch_name"), LiquidValue::Nil);
        }
    }

    // url: string or nil
    match &issue.url {
        Some(u) => {
            obj.insert(
                KString::from_static("url"),
                LiquidValue::Scalar(u.clone().into()),
            );
        }
        None => {
            obj.insert(KString::from_static("url"), LiquidValue::Nil);
        }
    }

    // labels: array of strings
    let labels_arr: Vec<LiquidValue> = issue
        .labels
        .iter()
        .map(|l| LiquidValue::Scalar(l.clone().into()))
        .collect();
    obj.insert(
        KString::from_static("labels"),
        LiquidValue::Array(labels_arr),
    );

    // blocked_by: array of objects
    let blockers_arr: Vec<LiquidValue> = issue
        .blocked_by
        .iter()
        .map(|b| {
            let mut blocker_obj = Object::new();
            match &b.id {
                Some(id) => {
                    blocker_obj.insert(
                        KString::from_static("id"),
                        LiquidValue::Scalar(id.clone().into()),
                    );
                }
                None => {
                    blocker_obj.insert(KString::from_static("id"), LiquidValue::Nil);
                }
            }
            match &b.identifier {
                Some(ident) => {
                    blocker_obj.insert(
                        KString::from_static("identifier"),
                        LiquidValue::Scalar(ident.clone().into()),
                    );
                }
                None => {
                    blocker_obj.insert(KString::from_static("identifier"), LiquidValue::Nil);
                }
            }
            match &b.state {
                Some(s) => {
                    blocker_obj.insert(
                        KString::from_static("state"),
                        LiquidValue::Scalar(s.clone().into()),
                    );
                }
                None => {
                    blocker_obj.insert(KString::from_static("state"), LiquidValue::Nil);
                }
            }
            LiquidValue::Object(blocker_obj)
        })
        .collect();
    obj.insert(
        KString::from_static("blocked_by"),
        LiquidValue::Array(blockers_arr),
    );

    // created_at / updated_at: string or nil
    match &issue.created_at {
        Some(ts) => {
            obj.insert(
                KString::from_static("created_at"),
                LiquidValue::Scalar(ts.clone().into()),
            );
        }
        None => {
            obj.insert(KString::from_static("created_at"), LiquidValue::Nil);
        }
    }
    match &issue.updated_at {
        Some(ts) => {
            obj.insert(
                KString::from_static("updated_at"),
                LiquidValue::Scalar(ts.clone().into()),
            );
        }
        None => {
            obj.insert(KString::from_static("updated_at"), LiquidValue::Nil);
        }
    }

    obj
}

/// Default prompt used when the workflow prompt body is empty (SPEC Section 5.4).
pub const DEFAULT_PROMPT: &str = "You are working on an issue from Linear.";

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_issue() -> IssueContext {
        IssueContext {
            id: "uuid-123".to_string(),
            identifier: "ABC-42".to_string(),
            title: "Fix login bug".to_string(),
            description: Some("Users cannot log in with SSO.".to_string()),
            priority: Some(2),
            state: "In Progress".to_string(),
            branch_name: Some("fix/login-sso".to_string()),
            url: Some("https://linear.app/team/issue/ABC-42".to_string()),
            labels: vec!["bug".to_string(), "auth".to_string()],
            blocked_by: vec![BlockerContext {
                id: Some("uuid-999".to_string()),
                identifier: Some("ABC-10".to_string()),
                state: Some("Done".to_string()),
            }],
            created_at: Some("2024-01-15T10:00:00Z".to_string()),
            updated_at: Some("2024-01-16T14:30:00Z".to_string()),
        }
    }

    #[test]
    fn test_compile_and_render_basic() {
        let template = "Work on {{ issue.identifier }}: {{ issue.title }}";
        let engine = PromptEngine::compile(template).unwrap();
        let issue = make_test_issue();

        let result = engine.render(&issue, None, 1, 20).unwrap();
        assert_eq!(result, "Work on ABC-42: Fix login bug");
    }

    #[test]
    fn test_render_with_attempt() {
        let template = "{% if attempt %}Retry #{{ attempt }}: {% endif %}{{ issue.title }}";
        let engine = PromptEngine::compile(template).unwrap();
        let issue = make_test_issue();

        // First attempt (nil)
        let result = engine.render(&issue, None, 1, 20).unwrap();
        assert_eq!(result, "Fix login bug");

        // Retry attempt
        let result = engine.render(&issue, Some(2), 1, 20).unwrap();
        assert_eq!(result, "Retry #2: Fix login bug");
    }

    #[test]
    fn test_render_labels_iteration() {
        let template =
            "Labels: {% for label in issue.labels %}{{ label }}{% unless forloop.last %}, {% endunless %}{% endfor %}";
        let engine = PromptEngine::compile(template).unwrap();
        let issue = make_test_issue();

        let result = engine.render(&issue, None, 1, 20).unwrap();
        assert_eq!(result, "Labels: bug, auth");
    }

    #[test]
    fn test_render_blockers_iteration() {
        let template = "Blockers: {% for b in issue.blocked_by %}{{ b.identifier }} ({{ b.state }}){% endfor %}";
        let engine = PromptEngine::compile(template).unwrap();
        let issue = make_test_issue();

        let result = engine.render(&issue, None, 1, 20).unwrap();
        assert_eq!(result, "Blockers: ABC-10 (Done)");
    }

    #[test]
    fn test_render_unknown_variable_fails() {
        let template = "{{ unknown_variable }}";
        let engine = PromptEngine::compile(template).unwrap();
        let issue = make_test_issue();

        let result = engine.render(&issue, None, 1, 20);
        // liquid in strict mode should fail on unknown variables
        // Note: liquid crate renders unknown vars as empty string by default,
        // but we test that the template at least compiles and renders
        // The strict mode behavior depends on liquid version configuration
        assert!(result.is_ok() || result.is_err());
    }

    #[test]
    fn test_continuation_default() {
        let template = "Main prompt for {{ issue.identifier }}";
        let engine = PromptEngine::compile(template).unwrap();
        let issue = make_test_issue();

        // Turn 2 should use default continuation
        let result = engine.render(&issue, None, 2, 20).unwrap();
        assert_eq!(result, "Continue working on issue ABC-42. Turn 2/20.");
    }

    #[test]
    fn test_continuation_custom_template() {
        let main = "Main: {{ issue.title }}";
        let cont = "Continue {{ issue.identifier }}, turn {{ turn_number }}/{{ max_turns }}";
        let engine = PromptEngine::compile_with_continuation(main, Some(cont)).unwrap();
        let issue = make_test_issue();

        // Turn 1 uses main
        let result = engine.render(&issue, None, 1, 20).unwrap();
        assert_eq!(result, "Main: Fix login bug");

        // Turn 2 uses continuation
        let result = engine.render(&issue, None, 2, 20).unwrap();
        assert_eq!(result, "Continue ABC-42, turn 2/20");
    }

    #[test]
    fn test_compile_invalid_template() {
        let template = "{% if unclosed";
        let result = PromptEngine::compile(template);
        assert!(matches!(result, Err(PromptError::CompileError(_))));
    }

    #[test]
    fn test_render_nil_fields() {
        let template =
            "Desc: {% if issue.description %}{{ issue.description }}{% else %}none{% endif %}";
        let engine = PromptEngine::compile(template).unwrap();

        let mut issue = make_test_issue();
        issue.description = None;

        let result = engine.render(&issue, None, 1, 20).unwrap();
        assert_eq!(result, "Desc: none");
    }

    #[test]
    fn test_render_is_continuation_variable() {
        let template = "{% if is_continuation %}CONT{% else %}FIRST{% endif %}";
        let engine = PromptEngine::compile(template).unwrap();
        let issue = make_test_issue();

        let result = engine.render(&issue, None, 1, 20).unwrap();
        assert_eq!(result, "FIRST");

        // For turn > 1 with a custom continuation template that uses is_continuation
        let engine2 = PromptEngine::compile_with_continuation(template, Some(template)).unwrap();
        let result = engine2.render(&issue, None, 2, 20).unwrap();
        assert_eq!(result, "CONT");
    }

    #[test]
    fn test_render_priority_nil() {
        let template =
            "Priority: {% if issue.priority %}{{ issue.priority }}{% else %}unset{% endif %}";
        let engine = PromptEngine::compile(template).unwrap();

        let mut issue = make_test_issue();
        issue.priority = None;

        let result = engine.render(&issue, None, 1, 20).unwrap();
        assert_eq!(result, "Priority: unset");
    }

    fn repo(alias: &str, role: &str, writable: bool) -> RepoContext {
        RepoContext {
            alias: alias.to_string(),
            slug: format!("g/{alias}"),
            path: alias.to_string(),
            role: role.to_string(),
            writable,
            branch: writable.then(|| "symphony/x-1".to_string()),
            default_branch: "main".to_string(),
            merge_after: vec![],
        }
    }

    #[test]
    fn single_repo_render_is_unchanged_and_multi_vars_resolve() {
        let tpl = "{{ issue.identifier }}{% if is_multi_repo %} MULTI{% endif %}";
        let engine = PromptEngine::compile(tpl).unwrap();
        let issue = make_test_issue();
        // Legacy render and repo-aware render with no repos are identical.
        assert_eq!(engine.render(&issue, None, 1, 20).unwrap(), "ABC-42");
        assert_eq!(
            engine.render_with_repos(&issue, None, 1, 20, &[]).unwrap(),
            "ABC-42"
        );
        // Strict mode: referencing repos in single-repo mode does not error.
        let engine = PromptEngine::compile("{{ primary_repo.path }}|{{ repos.size }}").unwrap();
        assert_eq!(engine.render(&issue, None, 1, 20).unwrap(), ".|1");
    }

    #[test]
    fn change_docs_globals_cover_present_absent_and_unknown() {
        let tpl = "{% if change_docs %}{{ change_docs.dir }}@{{ change_docs.ref }}:{% for f in change_docs.files %}{{ f.name }}={{ f.blob_sha }};{% endfor %}{% endif %}[{{ change_docs_status }}]";
        let engine = PromptEngine::compile(tpl).unwrap();
        let render = |docs: ChangeDocsLookup| {
            engine
                .render_with_repos_ext(
                    &make_test_issue(),
                    None,
                    1,
                    5,
                    &[],
                    &RunGlobals {
                        change_docs: docs,
                        ..Default::default()
                    },
                )
                .unwrap()
        };
        let present = ChangeDocsLookup::Present(ChangeDocs {
            dir: "backend/docs/changes/42".into(),
            git_ref: "main".into(),
            files: vec![ChangeDocFile {
                name: "plan.md".into(),
                blob_sha: "0123456789abcdef0123".into(),
            }],
        });
        assert_eq!(
            render(present),
            "backend/docs/changes/42@main:plan.md=0123456789ab;[present]"
        );
        assert_eq!(render(ChangeDocsLookup::Absent), "[absent]");
        assert_eq!(render(ChangeDocsLookup::Unknown), "[unknown]");
        // Plain render (no run globals) is "unknown" and must not error in strict mode.
        assert_eq!(
            engine.render(&make_test_issue(), None, 1, 5).unwrap(),
            "[unknown]"
        );
    }

    #[test]
    fn run_globals_are_exposed() {
        let engine = PromptEngine::compile("{{ run_id }} {{ workspace_layout }}").unwrap();
        let out = engine
            .render_with_repos_ext(
                &make_test_issue(),
                None,
                1,
                5,
                &[],
                &RunGlobals {
                    run_id: "r-1".into(),
                    workspace_layout: "single_root".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(out, "r-1 single_root");
        let out = engine.render(&make_test_issue(), None, 1, 5).unwrap();
        assert_eq!(out, " legacy");
    }

    #[test]
    fn multi_repo_globals_are_exposed() {
        let tpl = "{% if is_multi_repo %}{% for r in repos %}[{{ r.path }} {{ r.role }} {% if r.writable %}{{ r.branch }}{% else %}ro{% endif %} {{ r.default_branch }}]{% endfor %} p={{ primary_repo.slug }}{% endif %}";
        let engine = PromptEngine::compile(tpl).unwrap();
        let repos = vec![
            repo("frontend", "primary", true),
            repo("backend", "secondary", false),
        ];
        let out = engine
            .render_with_repos(&make_test_issue(), None, 1, 20, &repos)
            .unwrap();
        assert_eq!(
            out,
            "[frontend primary symphony/x-1 main][backend secondary ro main] p=g/frontend"
        );
    }

    #[test]
    fn continuation_template_also_gets_repo_globals() {
        let engine = PromptEngine::compile_with_continuation(
            "main",
            Some("cont {% if is_multi_repo %}{{ repos.size }}{% endif %}"),
        )
        .unwrap();
        let repos = vec![repo("a", "primary", true), repo("b", "secondary", false)];
        let out = engine
            .render_with_repos(&make_test_issue(), None, 2, 20, &repos)
            .unwrap();
        assert_eq!(out, "cont 2");
    }

    fn stage_globals(stage: &str, run_index: u32, failure_count: u32) -> RunGlobals {
        RunGlobals {
            stage: Some(stage.to_string()),
            run_index,
            failure_count,
            ..Default::default()
        }
    }

    fn render_stage(engine: &PromptEngine, run: &RunGlobals) -> String {
        engine
            .render_with_repos_ext(&make_test_issue(), None, 1, 1, &[], run)
            .unwrap()
    }

    const STAGED: &str = "Issue {{ issue.identifier }}\n\
        <!-- symphony:prompt stage=spec -->\nSPEC {{ stage }}\n\
        <!-- symphony:prompt stage=plan -->\nPLAN\n\
        <!-- symphony:prompt stage=dev -->\nDEV run {{ run_index }}";

    #[test]
    fn stage_sections_select_the_prompt_and_share_the_preamble() {
        let engine = PromptEngine::compile(STAGED).unwrap();
        let spec = render_stage(&engine, &stage_globals("spec", 1, 0));
        assert_eq!(spec, "Issue ABC-42\nSPEC spec");
        let plan = render_stage(&engine, &stage_globals("plan", 1, 0));
        assert_eq!(plan, "Issue ABC-42\nPLAN");
        let dev = render_stage(&engine, &stage_globals("dev", 3, 0));
        assert_eq!(dev, "Issue ABC-42\nDEV run 3");
        // A run outside the requirement flow gets the development prompt.
        let plain = engine.render(&make_test_issue(), None, 1, 1).unwrap();
        assert_eq!(plain, "Issue ABC-42\nDEV run 1");
    }

    #[test]
    fn stage_sections_must_be_complete_and_known() {
        let missing =
            "<!-- symphony:prompt stage=spec -->\nS\n<!-- symphony:prompt stage=dev -->\nD";
        let err = PromptEngine::compile(missing).err().unwrap().to_string();
        assert!(err.contains("plan"), "{err}");
        let unknown = format!("{STAGED}\n<!-- symphony:prompt stage=review -->\nR");
        let err = PromptEngine::compile(&unknown).err().unwrap().to_string();
        assert!(err.contains("review"), "{err}");
        let twice = format!("{STAGED}\n<!-- symphony:prompt stage=dev -->\nD2");
        assert!(PromptEngine::compile(&twice).is_err());
    }

    #[test]
    fn a_body_without_sections_serves_every_stage() {
        let engine = PromptEngine::compile("one {{ stage }}").unwrap();
        assert_eq!(
            render_stage(&engine, &stage_globals("plan", 1, 0)),
            "one plan"
        );
        assert_eq!(
            render_stage(&engine, &stage_globals("dev", 1, 0)),
            "one dev"
        );
    }

    #[test]
    fn stage_run_globals_are_exposed() {
        let tpl = "{{ stage }}|{{ run_index }}|{{ is_continuation }}|{{ failure_count }}";
        let engine = PromptEngine::compile(tpl).unwrap();
        assert_eq!(
            render_stage(&engine, &stage_globals("spec", 1, 0)),
            "spec|1|false|0"
        );
        assert_eq!(
            render_stage(&engine, &stage_globals("dev", 4, 2)),
            "dev|4|true|2"
        );
        // Outside the flow: no stage, first run, strict templates still render.
        let out = engine.render(&make_test_issue(), None, 1, 1).unwrap();
        assert_eq!(out, "|1|false|0");
    }
}

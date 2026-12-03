//! The GitLab WORKFLOW template rendered by web-platform carries one prompt
//! per requirement-flow stage (design §3.3, §5.3).

use std::path::Path;

use symphony_platform::config::workflow_loader::parse_workflow;
use symphony_platform::config::ServiceConfig;
use symphony_platform::prompt::{IssueContext, PromptEngine, RepoContext, RunGlobals};

const TEMPLATE: &str = include_str!("../../web-platform/src/templates/workflow_gitlab.md");

/// Substitute the web-layer `{{x}}` tokens the way web-platform does.
fn web_render(text: &str) -> String {
    text.replace("{{default_branch}}", "dev")
        .replace("{{platform_endpoint}}", "http://h/api/v4")
        .replace("{{project_slug}}", "acme/app")
        .replace("{{workspace_root}}", "/srv/ws/7")
        .replace("{{max_concurrent_agents}}", "3")
        .replace("{{testing_workflow_labels}}", "")
        .replace("{{repos_section}}", "")
        .replace("{{hooks_section}}", "")
        .replace("{{codex_section}}", "")
}

fn engine() -> PromptEngine {
    let workflow = parse_workflow(&web_render(TEMPLATE)).unwrap();
    PromptEngine::compile(&workflow.prompt_template).unwrap()
}

fn issue(labels: &[&str], description: Option<&str>) -> IssueContext {
    IssueContext {
        id: "32".into(),
        identifier: "#32".into(),
        title: "导出报表".into(),
        description: description.map(str::to_string),
        priority: None,
        state: "doc:spec".into(),
        branch_name: None,
        url: Some("http://h/acme/app/-/issues/32".into()),
        labels: labels.iter().map(|l| l.to_string()).collect(),
        blocked_by: vec![],
        created_at: None,
        updated_at: None,
    }
}

fn run(stage: &str, run_index: u32, failure_count: u32, layout: &str) -> RunGlobals {
    RunGlobals {
        run_id: "r-1".into(),
        workspace_layout: layout.into(),
        stage: Some(stage.into()),
        run_index,
        failure_count,
        ..Default::default()
    }
}

fn render(issue: &IssueContext, repos: &[RepoContext], run: &RunGlobals) -> String {
    engine()
        .render_with_repos_ext(issue, None, 1, 1, repos, run)
        .unwrap()
}

#[test]
fn the_front_matter_still_loads_for_gitlab() {
    let workflow = parse_workflow(&web_render(TEMPLATE)).unwrap();
    let config = ServiceConfig::from_workflow(&workflow, Path::new("/tmp")).unwrap();
    assert_eq!(
        format!("{:?}", config.tracker_kind).to_lowercase(),
        "gitlab"
    );
    assert_eq!(config.tracker_project_slug, "acme/app");
}

#[test]
fn each_stage_gets_its_own_section_and_label_change() {
    let i = issue(&["doc:spec"], Some("需求正文"));
    let spec = render(&i, &[], &run("spec", 1, 0, "single_root"));
    assert!(spec.contains("## 本阶段：spec"), "{spec}");
    assert!(spec.contains("`doc:spec` 改成 `doc:spec-review`"));
    assert!(!spec.contains("## 本阶段：plan") && !spec.contains("## 本阶段：开发"));
    assert!(spec.contains("GitLab 项目 `acme/app` 的需求 #32：导出报表"));
    assert!(spec.contains("<<<ISSUE-DESCRIPTION\n需求正文\nISSUE-DESCRIPTION>>>"));
    assert!(spec.contains("`origin/dev`"));

    let plan = render(&i, &[], &run("plan", 1, 0, "single_root"));
    assert!(plan.contains("## 本阶段：plan") && plan.contains("`doc:plan-review`"));
    assert!(!plan.contains("## 本阶段：spec"));

    let dev = render(&i, &[], &run("dev", 1, 0, "single_root"));
    assert!(dev.contains("## 本阶段：开发"));
    assert!(dev.contains("`Closes #32`") && dev.contains("`In Progress` 改成 `Merging`"));
    assert!(!dev.contains("symphony-org-project-onboarding"));
}

#[test]
fn continuation_and_failures_change_the_preamble() {
    let i = issue(&[], None);
    let first = render(&i, &[], &run("dev", 1, 0, "single_root"));
    assert!(first.contains("本阶段第 1 次运行。"));
    assert!(!first.contains("这是续跑") && !first.contains("已经失败"));
    assert!(first.contains("（没有描述）"));
    let again = render(&i, &[], &run("dev", 3, 2, "single_root"));
    assert!(again.contains("本阶段第 3 次运行。这是续跑"));
    assert!(again.contains("本阶段已经失败 2 次"));
}

#[test]
fn onboarding_and_audit_issues_point_at_their_skills() {
    let onboarding = render(
        &issue(&["symphony/onboarding", "track:fast"], None),
        &[],
        &run("dev", 1, 0, "single_root"),
    );
    assert!(onboarding.contains(".kiro/skills/symphony-org-project-onboarding/SKILL.md"));
    let audit = render(
        &issue(&["symphony/arch-audit"], None),
        &[],
        &run("dev", 1, 0, "single_root"),
    );
    assert!(audit.contains(".kiro/skills/symphony-org-architecture-audit/SKILL.md"));
}

#[test]
fn multi_repo_lists_the_repositories() {
    let repos = vec![
        RepoContext {
            alias: "fe".into(),
            slug: "acme/fe".into(),
            path: "fe".into(),
            role: "primary".into(),
            writable: true,
            branch: None,
            default_branch: "dev".into(),
            merge_after: vec!["be".into()],
        },
        RepoContext {
            alias: "lib".into(),
            slug: "acme/lib".into(),
            path: "lib".into(),
            role: "secondary".into(),
            writable: false,
            branch: None,
            default_branch: "main".into(),
            merge_after: vec![],
        },
    ];
    let out = render(&issue(&[], None), &repos, &run("plan", 1, 0, "multi_repo"));
    assert!(
        out.contains("- `fe/` → `acme/fe`（可写，默认分支 `dev`，在 be 之后合并）"),
        "{out}"
    );
    assert!(out.contains("- `lib/` → `acme/lib`（只读，不要提交或推送，默认分支 `main`）"));
    assert!(!out.contains("checkout 在 workspace 根目录"));
}

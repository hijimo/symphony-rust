//! `deploy/org-config-template/` stays usable: it passes the organization
//! repository export checks, the requirement-flow templates, fallback rules
//! and skills have their sections (design §9.4), the old flow's
//! `config.toml` and eval tasks are valid and the CI workflows download the
//! asset the release publishes.

use std::path::{Path, PathBuf};

use web_platform::sdlc::org_config::{build_home, export_commit, filter_config};
use web_platform::sdlc::workspace::WorkspaceService;

const ASSET: &str = "symphony-eval-x86_64-unknown-linux-gnu.tar.gz";

fn template_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../deploy/org-config-template")
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(template_dir().join(rel)).unwrap()
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn template_passes_the_export_checks_and_builds_a_codex_home() {
    let tmp = tempfile::TempDir::new().unwrap();
    let repo = tmp.path().join("org");
    copy(&template_dir(), &repo);
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "template"]);
    let sha = git(&repo, &["rev-parse", "HEAD"]);
    let git_dir = PathBuf::from(git(&repo, &["rev-parse", "--absolute-git-dir"]));

    let root = tmp.path().join("org-config");
    let ws = WorkspaceService::new(tmp.path().to_str().unwrap());
    export_commit(&ws, &root, &git_dir, &sha).await.unwrap();
    // rust-platform reads these from the export (SYMPHONY_ORG_CONFIG_DIR).
    for f in [
        "AGENTS.md",
        "fallback/AGENTS.md",
        "templates/spec.md",
        "skills/project-onboarding/SKILL.md",
    ] {
        assert!(root.join(&sha).join(f).is_file(), "{f}");
    }
    let home = build_home(&root, &sha, &tmp.path().join("base")).unwrap();
    for f in [
        "AGENTS.md",
        "REVIEW.md",
        "config.toml",
        "skills/security-policy/SKILL.md",
    ] {
        assert!(home.join(f).is_file(), "{f}");
    }
}

#[test]
fn old_flow_config_and_eval_tasks_stay_valid() {
    let (_, dropped) = filter_config(&read("config.toml")).unwrap();
    assert!(dropped.is_empty(), "{dropped:?}");

    let tasks = web_platform::eval::load_tasks(&template_dir().join("evals/tasks")).unwrap();
    let docs: Vec<&str> = tasks.iter().map(|t| t.doc.as_str()).collect();
    assert_eq!(docs, ["intent.incident", "spec"]);
}

/// Requirement-flow templates, fallback rules and skills (design §4.4, §4.5,
/// §7.1, §8.1–§8.3, §9.4).
#[test]
fn requirement_flow_templates_have_their_sections() {
    let sections = |rel: &str, required: &[&str]| {
        let text = read(rel);
        for s in required {
            assert!(
                text.lines().any(|l| l.trim() == format!("## {s}")),
                "{rel}: missing ## {s}"
            );
        }
        text
    };
    let common = [
        "验收标准",
        "不做的事",
        "影响面（粗估）",
        "待 spec 确认的问题",
    ];
    let intent = ["背景", "证据", "目标"];
    sections(
        "templates/intent.md",
        &[intent.as_slice(), common.as_slice()].concat(),
    );
    let defect = [
        "现象",
        "复现步骤",
        "期望结果",
        "实际结果",
        "环境",
        "影响范围",
    ];
    sections(
        "templates/defect.md",
        &[defect.as_slice(), common.as_slice()].concat(),
    );
    let spec = sections("templates/spec.md", &["架构影响", "风险与关注点"]);
    assert!(spec.starts_with("<!-- symphony:spec -->\n"));
    sections(
        "templates/architecture.md",
        &[
            "1. 引言与目标",
            "2. 约束",
            "3. 上下文与范围",
            "5. 构建块视图",
            "8. 横切概念",
            "9. 架构决策",
            "11. 风险与技术债",
            "12. 术语表",
        ],
    );
    sections("templates/adr.md", &["背景与问题", "可选方案", "决策"]);

    let agents = read("AGENTS.md");
    for heading in [
        "## spec 阶段",
        "## plan 阶段：拆 Task",
        "## 开发阶段：集成分支",
        "## 开发阶段：验证与合并",
        "## 提交、推送与同步",
        "## 架构文档",
    ] {
        assert!(agents.contains(heading), "AGENTS.md: {heading}");
    }
    assert!(read("fallback/AGENTS.md").contains("## 验证入口"));

    for skill in [
        "project-onboarding",
        "architecture-audit",
        "security-policy",
    ] {
        let text = read(&format!("skills/{skill}/SKILL.md"));
        let (yaml, _) = text
            .strip_prefix("---\n")
            .and_then(|r| r.split_once("\n---\n"))
            .unwrap_or_else(|| panic!("{skill}: no front matter"));
        let fm: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(fm["name"].as_str(), Some(skill));
        assert!(fm["description"].as_str().is_some_and(|d| !d.is_empty()));
    }
}

#[test]
fn ci_workflows_download_the_released_asset() {
    let release = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../.github/workflows/release.yml"),
    )
    .unwrap();
    assert!(release.contains(ASSET), "release publishes {ASSET}");
    assert!(release.contains(&format!("{ASSET}.sha256")));
    for wf in [".github/workflows/eval.yml", ".gitlab-ci.yml"] {
        let text = read(wf);
        let _: serde_yaml::Value = serde_yaml::from_str(&text).unwrap();
        assert!(text.contains(ASSET), "{wf}");
        assert!(text.contains("sha256sum -c"), "{wf}");
        assert!(text.contains("--baseline evals/baseline.json"), "{wf}");
        assert!(text.contains("OPENAI_API_KEY"), "{wf}");
        assert!(!text.contains("sk-"), "{wf}: no credentials");
    }
}

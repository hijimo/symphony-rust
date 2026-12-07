//! Rules handed to the harness (design §5.1, §7.1).
//!
//! kiro-cli loads `<cwd>/.kiro/steering/*.md` as always-included steering.
//! In ACP mode it does not discover `<cwd>/.kiro/skills/` (tested with
//! kiro-cli 2.20.1), so the rules name each skill file by path. Before every
//! run Symphony writes, instead of touching the account's `~/.kiro`:
//!
//! - `symphony-org.md`: Symphony's dispatch rules and safety rules (shipped
//!   with Symphony, they match the markers and labels in the code), then the
//!   organization rules from the org-config repository;
//! - `symphony-fallback.md`: the fallback repository rules, only while a
//!   writable repository has no AGENTS.md on its default branch;
//! - organization skills under `.kiro/skills/symphony-org-<name>/` and
//!   templates under `.symphony/org/templates/`.
//!
//! The fallback is a steering file, not a workspace `AGENTS.md`, so the
//! onboarding issue can still commit the repository's own AGENTS.md. In
//! `single_root` all of these paths are in `.git/info/exclude`.

use std::path::{Path, PathBuf};

use super::post_run::SAFETY_RULES;
use crate::stage::Stage;

/// Location of the rules file inside a workspace.
pub const ORG_RULES_PATH: &str = ".kiro/steering/symphony-org.md";
/// Fallback repository rules (no AGENTS.md on the default branch).
pub const FALLBACK_RULES_PATH: &str = ".kiro/steering/symphony-fallback.md";
/// Organization skills go to `<SKILLS_DIR>/<SKILL_PREFIX><name>/`.
pub const SKILLS_DIR: &str = ".kiro/skills";
pub const SKILL_PREFIX: &str = "symphony-org-";
/// Organization templates (spec, architecture, ADR, ...).
pub const TEMPLATES_DIR: &str = ".symphony/org/templates";
/// Exported org-config version directory, set by web-platform.
pub const ORG_CONFIG_DIR_ENV: &str = "SYMPHONY_ORG_CONFIG_DIR";

const SYMPHONY_RULES: &str = include_str!("symphony_rules.md");

macro_rules! template_file {
    ($path:literal) => {
        include_str!(concat!("../../../deploy/org-config-template/", $path))
    };
}

const BUILTIN_AGENTS: &str = template_file!("AGENTS.md");
const BUILTIN_FALLBACK: &str = template_file!("fallback/AGENTS.md");
const BUILTIN_TEMPLATES: &[(&str, &str)] = &[
    ("intent.md", template_file!("templates/intent.md")),
    ("defect.md", template_file!("templates/defect.md")),
    ("spec.md", template_file!("templates/spec.md")),
    (
        "architecture.md",
        template_file!("templates/architecture.md"),
    ),
    ("adr.md", template_file!("templates/adr.md")),
];
const BUILTIN_SKILLS: &[(&str, &str)] = &[
    (
        "project-onboarding",
        template_file!("skills/project-onboarding/SKILL.md"),
    ),
    (
        "architecture-audit",
        template_file!("skills/architecture-audit/SKILL.md"),
    ),
    (
        "security-policy",
        template_file!("skills/security-policy/SKILL.md"),
    ),
];

/// One organization skill: files relative to its directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgSkill {
    pub name: String,
    pub files: Vec<(PathBuf, Vec<u8>)>,
}

/// Content of the organization rules repository (design §7.1, §9.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgConfig {
    /// Exported commit; `None` for the defaults shipped with Symphony.
    pub version: Option<String>,
    /// Organization rules (`AGENTS.md`).
    pub agents: String,
    /// Fallback repository rules (`fallback/AGENTS.md`).
    pub fallback: String,
    /// `templates/<name>.md`, by file name.
    pub templates: Vec<(String, String)>,
    pub skills: Vec<OrgSkill>,
}

/// What the rules of one run need besides the organization config.
#[derive(Debug, Clone, Default)]
pub struct RunRules<'a> {
    /// GitLab project of the issues (`group/app`).
    pub project: &'a str,
    pub stage: Option<Stage>,
    /// Writable repositories without AGENTS.md on their default branch,
    /// as workspace-relative paths (`.` is the workspace root).
    pub missing_agents: &'a [String],
    /// Project's standard verification entry (`verify.command`).
    pub verify_command: Option<&'a str>,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        && !name.starts_with('.')
}

/// Regular files under `dir`, relative to it (symbolic links skipped).
fn read_tree(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(dir.join(&rel)) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let child = rel.join(entry.file_name());
            if kind.is_dir() {
                stack.push(child);
            } else if kind.is_file() {
                if let Ok(bytes) = std::fs::read(entry.path()) {
                    out.push((child, bytes));
                }
            }
        }
    }
    out.sort();
    out
}

impl OrgConfig {
    /// The defaults shipped with Symphony (`deploy/org-config-template`).
    pub fn builtin() -> Self {
        Self {
            version: None,
            agents: BUILTIN_AGENTS.to_string(),
            fallback: BUILTIN_FALLBACK.to_string(),
            templates: BUILTIN_TEMPLATES
                .iter()
                .map(|(n, t)| (n.to_string(), t.to_string()))
                .collect(),
            skills: BUILTIN_SKILLS
                .iter()
                .map(|(n, t)| OrgSkill {
                    name: n.to_string(),
                    files: vec![(PathBuf::from("SKILL.md"), t.as_bytes().to_vec())],
                })
                .collect(),
        }
    }

    /// An exported version directory (`<root>/org-config/<sha>`). Files it
    /// does not have come from the defaults.
    pub fn load(dir: &Path) -> Self {
        let mut org = Self::builtin();
        org.version = dir.file_name().map(|n| n.to_string_lossy().to_string());
        let read = |rel: &str| std::fs::read_to_string(dir.join(rel)).ok();
        if let Some(text) = read("AGENTS.md") {
            org.agents = text;
        }
        if let Some(text) = read("fallback/AGENTS.md") {
            org.fallback = text;
        }
        if let Ok(entries) = std::fs::read_dir(dir.join("templates")) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let is_file = entry.file_type().is_ok_and(|t| t.is_file());
                if !is_file || !name.ends_with(".md") || !valid_name(&name) {
                    continue;
                }
                if let Ok(text) = std::fs::read_to_string(entry.path()) {
                    org.templates.retain(|(n, _)| *n != name);
                    org.templates.push((name, text));
                }
            }
            org.templates.sort();
        }
        if let Ok(entries) = std::fs::read_dir(dir.join("skills")) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
                if !is_dir || !valid_name(&name) {
                    continue;
                }
                let files = read_tree(&entry.path());
                if files.iter().any(|(p, _)| p == Path::new("SKILL.md")) {
                    org.skills.retain(|s| s.name != name);
                    org.skills.push(OrgSkill { name, files });
                }
            }
            org.skills.sort_by(|a, b| a.name.cmp(&b.name));
        }
        org
    }

    /// `$SYMPHONY_ORG_CONFIG_DIR` when it is a directory, else the defaults.
    pub fn from_env() -> Self {
        match std::env::var(ORG_CONFIG_DIR_ENV) {
            Ok(dir) if !dir.is_empty() && Path::new(&dir).is_dir() => Self::load(Path::new(&dir)),
            Ok(dir) if !dir.is_empty() => {
                tracing::warn!(
                    dir,
                    "organization rules directory not found; using the defaults"
                );
                Self::builtin()
            }
            _ => Self::builtin(),
        }
    }
}

fn stage_text(stage: Option<Stage>) -> String {
    match stage {
        Some(Stage::Spec) => "spec（`doc:spec`，本地仓库只读）".to_string(),
        Some(Stage::Plan) => "plan（`doc:plan`，本地仓库只读）".to_string(),
        Some(Stage::Todo | Stage::InProgress) => "开发（`In Progress`）".to_string(),
        Some(other) => format!("`{}`", other.label()),
        None => "未知".to_string(),
    }
}

/// Content of `symphony-org.md`.
pub fn org_rules_text(org: &OrgConfig, run: &RunRules) -> String {
    let project = if run.project.is_empty() {
        "<项目路径>"
    } else {
        run.project
    };
    let symphony = SYMPHONY_RULES
        .replace("{{project_encoded}}", &urlencoding::encode(project))
        .replace("{{project}}", project)
        .replace("{{stage}}", &stage_text(run.stage));
    // The organization file's own title is replaced by the section title
    // the Symphony rules refer to.
    let agents = org.agents.trim_start();
    let agents = match agents.lines().next() {
        Some(first) if first.starts_with("# ") => agents[first.len()..].trim_start(),
        _ => agents,
    };
    let source = match &org.version {
        Some(v) => format!("组织规则仓库 `{v}`"),
        None => "Symphony 自带的默认组织规则".to_string(),
    };
    format!(
        "{}\n\n# 安全规则\n\n{SAFETY_RULES}\n\n# 组织规则\n\n来源：{source}。\n\n{}\n",
        symphony.trim_end(),
        agents.trim_end()
    )
}

/// Content of `symphony-fallback.md`, `None` when every writable
/// repository has an AGENTS.md.
pub fn fallback_text(org: &OrgConfig, run: &RunRules) -> Option<String> {
    if run.missing_agents.is_empty() {
        return None;
    }
    let repos: Vec<String> = run
        .missing_agents
        .iter()
        .map(|p| {
            if p == "." {
                "workspace 根目录的仓库".to_string()
            } else {
                format!("`{p}/`")
            }
        })
        .collect();
    let verify = match run.verify_command {
        Some(cmd) => format!("`{cmd}`"),
        None => "项目设置中没有配置，按上文\"验证入口\"自行确定".to_string(),
    };
    Some(format!(
        "{}\n\n## 本项目的情况\n\n- 没有 AGENTS.md 的仓库：{}\n- 本项目的验证命令：{verify}\n",
        org.fallback.trim_end(),
        repos.join("、")
    ))
}

async fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    tokio::fs::write(path, bytes).await
}

/// Write the rules, skills and templates of one run into `workspace`,
/// replacing what an earlier run wrote.
pub async fn write_workspace_rules(
    workspace: &Path,
    org: &OrgConfig,
    run: &RunRules<'_>,
) -> std::io::Result<()> {
    write_file(
        &workspace.join(ORG_RULES_PATH),
        org_rules_text(org, run).as_bytes(),
    )
    .await?;

    let fallback = workspace.join(FALLBACK_RULES_PATH);
    match fallback_text(org, run) {
        Some(text) => write_file(&fallback, text.as_bytes()).await?,
        None => match tokio::fs::remove_file(&fallback).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        },
    }

    let skills = workspace.join(SKILLS_DIR);
    if let Ok(mut entries) = tokio::fs::read_dir(&skills).await {
        while let Some(entry) = entries.next_entry().await? {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(SKILL_PREFIX)
            {
                tokio::fs::remove_dir_all(entry.path()).await?;
            }
        }
    }
    for skill in &org.skills {
        let dir = skills.join(format!("{SKILL_PREFIX}{}", skill.name));
        for (rel, bytes) in &skill.files {
            write_file(&dir.join(rel), bytes).await?;
        }
    }

    let templates = workspace.join(TEMPLATES_DIR);
    match tokio::fs::remove_dir_all(&templates).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    for (name, text) in &org.templates {
        write_file(&templates.join(name), text.as_bytes()).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run<'a>(missing: &'a [String], verify: Option<&'a str>) -> RunRules<'a> {
        RunRules {
            project: "acme/app",
            stage: Some(Stage::Spec),
            missing_agents: missing,
            verify_command: verify,
        }
    }

    #[test]
    fn rules_put_symphony_rules_safety_and_the_organization_in_order() {
        let text = org_rules_text(&OrgConfig::builtin(), &run(&[], None));
        let symphony = text.find("# Symphony 调度规则").unwrap();
        let safety = text.find(SAFETY_RULES).unwrap();
        let org = text.find("\n# 组织规则\n").unwrap();
        assert!(symphony < safety && safety < org, "{text}");
        assert!(text.contains("-R acme/app"));
        assert!(text.contains("projects/acme%2Fapp/issues"));
        assert!(text.contains("本次阶段：spec（`doc:spec`，本地仓库只读）"));
        assert!(text.contains("Symphony 自带的默认组织规则"));
        assert!(text.contains("## 开发阶段：集成分支"));
        assert!(!text.contains("{{"), "unreplaced placeholder");
        // macOS /bin/bash 3.2 corrupts a multibyte character after `$VAR`.
        assert!(text.contains("`${VAR}`"));
        // The organization file's own title is not repeated.
        assert_eq!(text.matches("# 组织规则").count(), 1);
    }

    #[test]
    fn an_exported_version_overrides_files_and_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let v = dir.path().join("0123abcd");
        std::fs::create_dir_all(v.join("templates")).unwrap();
        std::fs::create_dir_all(v.join("skills/release/scripts")).unwrap();
        std::fs::create_dir_all(v.join("skills/no-skill-md")).unwrap();
        std::fs::write(v.join("AGENTS.md"), "# Org\n\nORG-MARKER-1\n").unwrap();
        std::fs::write(v.join("templates/spec.md"), "SPEC-X").unwrap();
        std::fs::write(v.join("skills/release/SKILL.md"), "REL").unwrap();
        std::fs::write(v.join("skills/release/scripts/a.sh"), "echo").unwrap();
        std::fs::write(v.join("skills/no-skill-md/x.md"), "x").unwrap();

        let org = OrgConfig::load(&v);
        assert_eq!(org.version.as_deref(), Some("0123abcd"));
        assert!(org.agents.contains("ORG-MARKER-1"));
        assert_eq!(org.fallback, BUILTIN_FALLBACK);
        let spec = org.templates.iter().find(|(n, _)| n == "spec.md").unwrap();
        assert_eq!(spec.1, "SPEC-X");
        assert!(org.templates.iter().any(|(n, _)| n == "architecture.md"));
        let names: Vec<&str> = org.skills.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"release") && names.contains(&"project-onboarding"));
        assert!(!names.contains(&"no-skill-md"));
        let release = org.skills.iter().find(|s| s.name == "release").unwrap();
        assert_eq!(release.files.len(), 2);

        let text = org_rules_text(&org, &run(&[], None));
        assert!(text.contains("组织规则仓库 `0123abcd`") && text.contains("ORG-MARKER-1"));
        assert!(!text.contains("# Org"));
    }

    #[tokio::test]
    async fn writes_rules_skills_templates_and_the_fallback_into_the_workspace() {
        let ws = tempfile::tempdir().unwrap();
        let ws = ws.path();
        std::fs::create_dir_all(ws.join(".kiro/skills/symphony-org-old")).unwrap();
        std::fs::create_dir_all(ws.join(".kiro/skills/mine")).unwrap();
        std::fs::write(ws.join(ORG_RULES_PATH), "old").ok();
        let missing = vec![".".to_string()];
        let org = OrgConfig::builtin();
        write_workspace_rules(ws, &org, &run(&missing, Some("make verify")))
            .await
            .unwrap();

        let rules = std::fs::read_to_string(ws.join(ORG_RULES_PATH)).unwrap();
        assert!(rules.contains(SAFETY_RULES) && !rules.contains("old"));
        let fallback = std::fs::read_to_string(ws.join(FALLBACK_RULES_PATH)).unwrap();
        assert!(fallback.contains("`make verify`"), "{fallback}");
        assert!(fallback.contains("workspace 根目录的仓库"));
        assert!(ws
            .join(".kiro/skills/symphony-org-project-onboarding/SKILL.md")
            .is_file());
        assert!(!ws.join(".kiro/skills/symphony-org-old").exists());
        assert!(
            ws.join(".kiro/skills/mine").is_dir(),
            "repository skills stay"
        );
        let spec = std::fs::read_to_string(ws.join(TEMPLATES_DIR).join("spec.md")).unwrap();
        assert!(spec.contains("## 架构影响"));

        // The repository got its AGENTS.md: no fallback any more.
        write_workspace_rules(ws, &org, &run(&[], None))
            .await
            .unwrap();
        assert!(!ws.join(FALLBACK_RULES_PATH).exists());
    }

    #[test]
    fn fallback_lists_the_repositories_and_says_when_no_command_is_set() {
        let missing = vec!["fe".to_string(), "be".to_string()];
        let text = fallback_text(&OrgConfig::builtin(), &run(&missing, None)).unwrap();
        assert!(text.contains("`fe/`、`be/`"), "{text}");
        assert!(text.contains("项目设置中没有配置"));
        assert!(fallback_text(&OrgConfig::builtin(), &run(&[], None)).is_none());
    }
}

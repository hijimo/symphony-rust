//! Intent and defect templates and their checks (design §4.4).
//!
//! Templates come from the project's organization rules version when it
//! has one, else from the defaults shipped with Symphony.

use std::path::Path;

use super::Kind;
use crate::sdlc::content::{find_secret, sections};

pub const BUILTIN_INTENT: &str =
    include_str!("../../../../deploy/org-config-template/templates/intent.md");
pub const BUILTIN_DEFECT: &str =
    include_str!("../../../../deploy/org-config-template/templates/defect.md");

const FEATURE_SECTIONS: [&str; 7] = [
    "背景",
    "证据",
    "目标",
    "验收标准",
    "不做的事",
    "影响面（粗估）",
    "待 spec 确认的问题",
];

const DEFECT_SECTIONS: [&str; 10] = [
    "现象",
    "复现步骤",
    "期望结果",
    "实际结果",
    "环境",
    "影响范围",
    "验收标准",
    "不做的事",
    "影响面（粗估）",
    "待 spec 确认的问题",
];

/// Sections that may stay empty.
const OPTIONAL_BODY: [&str; 1] = ["待 spec 确认的问题"];

pub fn required_sections(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::Feature => &FEATURE_SECTIONS,
        Kind::Bug => &DEFECT_SECTIONS,
    }
}

/// Template text for `kind`: `<org_dir>/templates/{intent,defect}.md` when
/// present, else the builtin one.
pub fn template(kind: Kind, org_dir: Option<&Path>) -> String {
    let name = match kind {
        Kind::Feature => "intent.md",
        Kind::Bug => "defect.md",
    };
    org_dir
        .map(|d| d.join("templates").join(name))
        .and_then(|p| std::fs::read_to_string(p).ok())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| match kind {
            Kind::Feature => BUILTIN_INTENT.to_string(),
            Kind::Bug => BUILTIN_DEFECT.to_string(),
        })
}

fn strip_comments(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start..].find("-->") {
            Some(end) => rest = &rest[start + end + 3..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Problems that block submitting or approving an intent: missing or empty
/// required sections, acceptance criteria without check items, secrets.
pub fn check(kind: Kind, description: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let found = sections(description);
    for name in required_sections(kind) {
        let body = found
            .iter()
            .find(|(t, _)| t.trim() == *name)
            .map(|(_, b)| strip_comments(b));
        match body {
            None => problems.push(format!("缺少章节「{name}」")),
            Some(b) if b.trim().is_empty() && !OPTIONAL_BODY.contains(name) => {
                problems.push(format!("章节「{name}」没有内容"))
            }
            Some(b)
                if *name == "验收标准" && !b.lines().any(|l| l.trim_start().starts_with("- [")) =>
            {
                problems.push("「验收标准」至少要有一条 `- [ ]` 条目".into())
            }
            _ => {}
        }
    }
    if let Some(s) = find_secret(description, &[]) {
        problems.push(format!("内容中疑似包含密钥（{s}），请删除后再提交"));
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = "## 背景\nb\n\n## 证据\n无，新功能\n\n## 目标\ng\n\n## 验收标准\n- [ ] a\n\n## 不做的事\nn\n\n## 影响面（粗估）\n§5.2\n\n## 待 spec 确认的问题\n";

    #[test]
    fn complete_intent_passes() {
        assert_eq!(check(Kind::Feature, OK), Vec::<String>::new());
    }

    #[test]
    fn missing_empty_and_secret_sections_are_reported() {
        let bad = OK
            .replace("## 目标\ng\n", "")
            .replace("## 背景\nb", "## 背景\n<!-- 要解决什么问题 -->")
            .replace("- [ ] a", "a")
            + "\ntoken glpat-abc\n";
        let p = check(Kind::Feature, &bad);
        assert!(p.iter().any(|m| m.contains("缺少章节「目标」")), "{p:?}");
        assert!(p.iter().any(|m| m.contains("「背景」没有内容")), "{p:?}");
        assert!(p.iter().any(|m| m.contains("验收标准")), "{p:?}");
        assert!(p.iter().any(|m| m.contains("密钥")), "{p:?}");
    }

    #[test]
    fn defects_have_their_own_sections_and_templates() {
        let p = check(Kind::Bug, OK);
        assert!(p.iter().any(|m| m.contains("现象")));
        assert!(template(Kind::Bug, None).contains("## 复现步骤"));
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("templates")).unwrap();
        std::fs::write(dir.path().join("templates/intent.md"), "## 自定义\n").unwrap();
        assert_eq!(template(Kind::Feature, Some(dir.path())), "## 自定义\n");
        assert!(template(Kind::Bug, Some(dir.path())).contains("## 现象"));
    }
}

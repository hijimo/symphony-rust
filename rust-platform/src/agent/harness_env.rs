//! Environment of the harness and its client-terminal commands (design §5.1).
//!
//! web-platform already starts rust-platform with a whitelisted environment.
//! On top of that, variables that change how kiro-cli authenticates or that
//! belong to the previous codex harness are dropped: a parent Kiro session's
//! `KIRO_*` variables make a child `kiro-cli acp` report "not logged in".

/// Prefixes of variables never passed to the harness.
const DROPPED_PREFIXES: &[&str] = &["KIRO_", "CODEX_", "Q_"];

/// Exact names never passed to the harness.
const DROPPED_NAMES: &[&str] = &[
    "SYMPHONY_ORG_CONFIG_SHA",
    // Symphony writes the organization rules into the workspace itself.
    "SYMPHONY_ORG_CONFIG_DIR",
    "RUST_LOG",
    // web-platform's internal API token (approval records).
    "SYMPHONY_INTERNAL_TOKEN",
    // The harness token reaches the harness as GITLAB_TOKEN (design §6.1).
    "SYMPHONY_HARNESS_TOKEN",
    "SYMPHONY_HARNESS_USER",
];

/// Token the harness uses for GitLab: `SYMPHONY_HARNESS_TOKEN` when set
/// (a Developer account, design §6.1), else the project token.
pub fn harness_token<I>(parent: I) -> Option<String>
where
    I: IntoIterator<Item = (String, String)>,
{
    let vars: Vec<(String, String)> = parent.into_iter().collect();
    let get = |name: &str| {
        vars.iter()
            .find(|(k, v)| k == name && !v.trim().is_empty())
            .map(|(_, v)| v.trim().to_string())
    };
    get("SYMPHONY_HARNESS_TOKEN").or_else(|| get("GITLAB_TOKEN"))
}

/// Git authentication of the harness's own git commands: only Symphony's
/// askpass helper with `token`, no personal credential helper (keychain),
/// no prompts.
pub fn git_credentials(askpass: &std::path::Path, token: &str) -> Vec<(String, String)> {
    [
        ("GIT_ASKPASS", askpass.to_string_lossy().to_string()),
        ("SYMPHONY_GIT_TOKEN", token.to_string()),
        ("GIT_TERMINAL_PROMPT", "0".to_string()),
        ("GIT_CONFIG_COUNT", "1".to_string()),
        ("GIT_CONFIG_KEY_0", "credential.helper".to_string()),
        ("GIT_CONFIG_VALUE_0", String::new()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

fn is_dropped(name: &str) -> bool {
    DROPPED_NAMES.contains(&name) || DROPPED_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Environment for one run: the parent environment without the dropped
/// variables, then `extra` (run-specific values such as `SYMPHONY_RUN_ID`),
/// which override inherited values of the same name.
pub fn harness_env<I>(parent: I, extra: &[(String, String)]) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (String, String)>,
{
    let parent: Vec<(String, String)> = parent.into_iter().collect();
    let harness = parent
        .iter()
        .find(|(k, v)| k == "SYMPHONY_HARNESS_TOKEN" && !v.trim().is_empty())
        .map(|(_, v)| v.trim().to_string());
    let mut env: Vec<(String, String)> = parent
        .into_iter()
        .filter(|(k, _)| !is_dropped(k))
        .filter(|(k, _)| !extra.iter().any(|(e, _)| e == k))
        .filter(|(k, _)| !(harness.is_some() && k == "GITLAB_TOKEN"))
        .collect();
    if let Some(token) = harness {
        if !extra.iter().any(|(e, _)| e == "GITLAB_TOKEN") {
            env.push(("GITLAB_TOKEN".to_string(), token));
        }
    }
    env.extend(extra.iter().cloned());
    // glab takes only the host from GITLAB_HOST and uses https unless
    // API_PROTOCOL says otherwise; the deploy machine has no glab config.
    let http_host = env
        .iter()
        .any(|(k, v)| k == "GITLAB_HOST" && v.trim().starts_with("http://"));
    if http_host && !env.iter().any(|(k, _)| k == "API_PROTOCOL") {
        env.push(("API_PROTOCOL".to_string(), "http".to_string()));
    }
    env.sort();
    env
}

/// [`harness_env`] over the current process environment.
pub fn current_harness_env(extra: &[(String, String)]) -> Vec<(String, String)> {
    harness_env(std::env::vars(), extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn drops_kiro_and_codex_variables() {
        let env = harness_env(
            kv(&[
                ("PATH", "/bin"),
                ("HOME", "/h"),
                ("KIRO_AGENT_ENGINE", "kas"),
                ("KIRO_GATEWAY_API_KEY", "secret"),
                ("CODEX_HOME", "/h/.codex"),
                ("SYMPHONY_ORG_CONFIG_SHA", "abc"),
                ("SYMPHONY_ORG_CONFIG_DIR", "/srv/org-config/abc"),
                ("SYMPHONY_INTERNAL_TOKEN", "svc"),
                ("GITLAB_TOKEN", "t"),
            ]),
            &[],
        );
        let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, vec!["GITLAB_TOKEN", "HOME", "PATH"]);
    }

    #[test]
    fn glab_gets_the_protocol_of_gitlab_host() {
        // glab ignores the scheme in GITLAB_HOST and uses https unless
        // API_PROTOCOL says otherwise (no glab config on the deploy machine).
        let env = harness_env(
            kv(&[("GITLAB_HOST", "http://gitlab.example.com:8081")]),
            &[],
        );
        assert!(env.contains(&("API_PROTOCOL".to_string(), "http".to_string())));

        let env = harness_env(
            kv(&[
                ("GITLAB_HOST", "http://gitlab.example.com:8081"),
                ("API_PROTOCOL", "https"),
            ]),
            &[],
        );
        assert!(env.contains(&("API_PROTOCOL".to_string(), "https".to_string())));

        for host in ["gitlab.example.com", "https://gitlab.example.com"] {
            let env = harness_env(kv(&[("GITLAB_HOST", host)]), &[]);
            let protocol = env.iter().find(|(k, _)| k == "API_PROTOCOL");
            assert!(protocol.is_none_or(|(_, v)| v == "https"), "{host}");
        }
    }

    #[test]
    fn extra_values_override_inherited_ones() {
        let env = harness_env(
            kv(&[("SYMPHONY_RUN_ID", "old"), ("PATH", "/bin")]),
            &kv(&[("SYMPHONY_RUN_ID", "run-1")]),
        );
        assert_eq!(env, kv(&[("PATH", "/bin"), ("SYMPHONY_RUN_ID", "run-1")]));
    }

    #[test]
    fn a_harness_token_replaces_the_project_token() {
        let parent = kv(&[
            ("GITLAB_TOKEN", "owner"),
            ("SYMPHONY_HARNESS_TOKEN", "dev-bot"),
            ("SYMPHONY_HARNESS_USER", "kiro-bot"),
        ]);
        let env = harness_env(parent.clone(), &[]);
        assert_eq!(env, kv(&[("GITLAB_TOKEN", "dev-bot")]));
        assert_eq!(harness_token(parent).as_deref(), Some("dev-bot"));
        assert_eq!(
            harness_token(kv(&[
                ("GITLAB_TOKEN", "owner"),
                ("SYMPHONY_HARNESS_TOKEN", " ")
            ]))
            .as_deref(),
            Some("owner")
        );
        assert_eq!(harness_token(Vec::new()), None);
    }

    #[test]
    fn git_uses_only_the_askpass_helper() {
        let env = git_credentials(
            std::path::Path::new("/ws/.symphony/askpass/git-askpass.sh"),
            "tok",
        );
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(
            get("GIT_ASKPASS"),
            Some("/ws/.symphony/askpass/git-askpass.sh")
        );
        assert_eq!(get("SYMPHONY_GIT_TOKEN"), Some("tok"));
        assert_eq!(get("GIT_TERMINAL_PROMPT"), Some("0"));
        // Personal credential helpers (keychain) are reset for the harness.
        assert_eq!(get("GIT_CONFIG_COUNT"), Some("1"));
        assert_eq!(get("GIT_CONFIG_KEY_0"), Some("credential.helper"));
        assert_eq!(get("GIT_CONFIG_VALUE_0"), Some(""));
    }
}

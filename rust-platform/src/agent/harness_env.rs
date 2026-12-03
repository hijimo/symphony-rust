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
    "RUST_LOG",
    // web-platform's internal API token (approval records).
    "SYMPHONY_INTERNAL_TOKEN",
];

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
    let mut env: Vec<(String, String)> = parent
        .into_iter()
        .filter(|(k, _)| !is_dropped(k))
        .filter(|(k, _)| !extra.iter().any(|(e, _)| e == k))
        .collect();
    env.extend(extra.iter().cloned());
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
                ("SYMPHONY_INTERNAL_TOKEN", "svc"),
                ("GITLAB_TOKEN", "t"),
            ]),
            &[],
        );
        let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, vec!["GITLAB_TOKEN", "HOME", "PATH"]);
    }

    #[test]
    fn extra_values_override_inherited_ones() {
        let env = harness_env(
            kv(&[("SYMPHONY_RUN_ID", "old"), ("PATH", "/bin")]),
            &kv(&[("SYMPHONY_RUN_ID", "run-1")]),
        );
        assert_eq!(env, kv(&[("PATH", "/bin"), ("SYMPHONY_RUN_ID", "run-1")]));
    }
}

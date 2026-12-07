//! Harness settings of a project (design §5.1, §6.1, §6.2): MCP servers,
//! the verification command, extra protected paths, the terminal command
//! limit, and an optional harness token with Developer role.

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::context::Ctx;
use crate::crypto;
use crate::db::DbPool;
use crate::error::WebPlatformError;

type Result<T> = std::result::Result<T, WebPlatformError>;

const MIN_TOOL_RUNTIME_MS: u64 = 60_000;
const MAX_TOOL_RUNTIME_MS: u64 = 86_400_000;
const DEVELOPER: u64 = 30;

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessSettings {
    /// ACP `McpServer` objects (`name` plus `command`/`args`/`env` or `url`).
    pub mcp_servers: Vec<Value>,
    pub verify_command: Option<String>,
    /// Paths besides the defaults whose change needs Merge Review.
    pub protected_paths: Vec<String>,
    pub max_tool_runtime_ms: Option<u64>,
    pub has_harness_token: bool,
    pub harness_user: Option<String>,
    /// No harness token: the agent and the merger share the project
    /// owner's identity (appendix B).
    pub same_identity: bool,
}

pub fn load(pool: &DbPool, project_id: i64) -> Result<HarnessSettings> {
    let c = pool.get()?;
    let row = c
        .query_row(
            "SELECT mcp_servers, verify_command, protected_paths, max_tool_runtime_ms, harness_token, harness_user
             FROM project_harness_settings WHERE project_id = ?1",
            params![project_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((mcp, verify, paths, runtime, token, user)) = row else {
        return Ok(HarnessSettings {
            same_identity: true,
            ..HarnessSettings::default()
        });
    };
    let has_token = token.is_some_and(|t| !t.is_empty());
    Ok(HarnessSettings {
        mcp_servers: serde_json::from_str(&mcp).unwrap_or_default(),
        verify_command: verify.filter(|v| !v.trim().is_empty()),
        protected_paths: serde_json::from_str(&paths).unwrap_or_default(),
        max_tool_runtime_ms: runtime.map(|v| v as u64),
        has_harness_token: has_token,
        harness_user: user.filter(|_| has_token),
        same_identity: !has_token,
    })
}

/// Decrypted harness token and its account, when configured.
pub fn harness_token(
    pool: &DbPool,
    key: &[u8; 32],
    project_id: i64,
) -> Result<Option<(String, String)>> {
    let c = pool.get()?;
    let row: Option<(Option<String>, Option<String>)> = c
        .query_row(
            "SELECT harness_token, harness_user FROM project_harness_settings WHERE project_id = ?1",
            params![project_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((Some(enc), Some(user))) if !enc.is_empty() => {
            Ok(Some((crypto::decrypt(&enc, key)?, user)))
        }
        _ => Ok(None),
    }
}

/// Store a verified harness token (or clear it with `None`).
pub fn store_token(
    pool: &DbPool,
    key: &[u8; 32],
    project_id: i64,
    token: Option<(&str, &str)>,
) -> Result<()> {
    let (enc, user) = match token {
        Some((t, u)) => (Some(crypto::encrypt(t, key)?), Some(u.to_string())),
        None => (None, None),
    };
    pool.get()?.execute(
        "INSERT INTO project_harness_settings (project_id, harness_token, harness_user, harness_checked_at)
         VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
         ON CONFLICT (project_id) DO UPDATE SET harness_token = excluded.harness_token,
           harness_user = excluded.harness_user, harness_checked_at = excluded.harness_checked_at,
           updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
        params![project_id, enc, user],
    )?;
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsUpdate {
    pub mcp_servers: Option<Vec<Value>>,
    pub verify_command: Option<String>,
    pub protected_paths: Option<Vec<String>>,
    /// `0` clears the value (the default of 4 hours applies).
    pub max_tool_runtime_ms: Option<u64>,
    /// New harness token; an empty string removes it.
    pub harness_token: Option<String>,
}

fn validate_mcp(servers: &[Value]) -> Result<()> {
    if servers.len() > 20 {
        return Err(WebPlatformError::BadRequest("MCP 服务器最多 20 个".into()));
    }
    let mut names = std::collections::HashSet::new();
    for s in servers {
        let name = s
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|n| !n.is_empty() && n.len() <= 64)
            .ok_or_else(|| {
                WebPlatformError::BadRequest(
                    "每个 MCP 服务器都需要 name（不超过 64 个字符）".into(),
                )
            })?;
        if !names.insert(name.to_string()) {
            return Err(WebPlatformError::BadRequest(format!(
                "MCP 服务器 {name} 重复"
            )));
        }
        let has_command = s
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(|c| !c.trim().is_empty());
        let has_url = s
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|u| u.starts_with("http"));
        if !has_command && !has_url {
            return Err(WebPlatformError::BadRequest(format!(
                "MCP 服务器 {name} 需要 command 或 url"
            )));
        }
    }
    Ok(())
}

fn one_line(field: &str, v: &str, max: usize) -> Result<String> {
    let v = v.trim();
    if v.contains('\n') || v.contains('\r') || v.chars().count() > max {
        return Err(WebPlatformError::BadRequest(format!(
            "{field}必须是一行，且不超过 {max} 个字符"
        )));
    }
    Ok(v.to_string())
}

/// Verify a harness token: its account must be a Developer of the project
/// (design §6.1: not able to merge, able to push).
async fn verify_token(ctx: &Ctx, token: &str) -> Result<String> {
    let user = ctx
        .gl
        .with_token(token)
        .current_user()
        .await
        .map_err(|e| WebPlatformError::BadRequest(format!("harness token 无效：{e}")))?;
    let level = ctx.gl.access_level(&user).await?;
    match level {
        Some(DEVELOPER) => Ok(user),
        Some(l) if l > DEVELOPER => Err(WebPlatformError::BadRequest(format!(
            "harness token 的账户 {user} 在项目中的角色（{l}）高于 Developer，agent 可以绕过合并器，请使用 Developer 账户"
        ))),
        Some(l) => Err(WebPlatformError::BadRequest(format!(
            "harness token 的账户 {user} 的角色（{l}）低于 Developer，无法推送分支"
        ))),
        None => Err(WebPlatformError::BadRequest(format!(
            "harness token 的账户 {user} 不是项目成员"
        ))),
    }
}

/// Save (project owners only; checked by the handler).
pub async fn save(ctx: &Ctx, update: SettingsUpdate) -> Result<HarnessSettings> {
    let pool = ctx.pool();
    let current = load(&pool, ctx.project.id)?;
    let mcp = update.mcp_servers.unwrap_or(current.mcp_servers);
    validate_mcp(&mcp)?;
    let verify = match update.verify_command {
        Some(v) => Some(one_line("验证命令", &v, 1000)?).filter(|v| !v.is_empty()),
        None => current.verify_command,
    };
    let paths = match update.protected_paths {
        Some(list) => {
            let mut out = Vec::new();
            for p in list {
                let p = one_line("受保护路径", &p, 200)?;
                if !p.is_empty() && !out.contains(&p) {
                    out.push(p);
                }
            }
            out
        }
        None => current.protected_paths,
    };
    let runtime = match update.max_tool_runtime_ms {
        Some(0) => None,
        Some(v) if (MIN_TOOL_RUNTIME_MS..=MAX_TOOL_RUNTIME_MS).contains(&v) => Some(v),
        Some(_) => {
            return Err(WebPlatformError::BadRequest(
                "单条命令上限需在 1 分钟到 24 小时之间".into(),
            ))
        }
        None => current.max_tool_runtime_ms,
    };
    let new_token = match update.harness_token.as_deref().map(str::trim) {
        Some("") => Some(None),
        Some(t) => Some(Some((t.to_string(), verify_token(ctx, t).await?))),
        None => None,
    };
    pool.get()?.execute(
        "INSERT INTO project_harness_settings (project_id, mcp_servers, verify_command, protected_paths, max_tool_runtime_ms, updated_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (project_id) DO UPDATE SET mcp_servers = excluded.mcp_servers,
           verify_command = excluded.verify_command, protected_paths = excluded.protected_paths,
           max_tool_runtime_ms = excluded.max_tool_runtime_ms, updated_by = excluded.updated_by,
           updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
        params![
            ctx.project.id,
            Value::Array(mcp).to_string(),
            verify,
            serde_json::to_string(&paths).unwrap_or_else(|_| "[]".into()),
            runtime.map(|v| v as i64),
            ctx.actor.user_id
        ],
    )?;
    if let Some(token) = new_token {
        store_token(
            &pool,
            &ctx.app.encryption_key,
            ctx.project.id,
            token.as_ref().map(|(t, u)| (t.as_str(), u.as_str())),
        )?;
    }
    load(&pool, ctx.project.id)
}

/// Front matter additions for the generated GitLab WORKFLOW.
#[derive(Debug, Clone, Default)]
pub struct RenderSettings {
    pub fast_labels: Vec<String>,
    pub protected_paths: Vec<String>,
    pub verify_command: Option<String>,
    pub max_tool_runtime_ms: Option<u64>,
    pub mcp_servers: Vec<Value>,
}

impl RenderSettings {
    pub fn of(project: &crate::models::Project, s: &HarnessSettings) -> Self {
        Self {
            fast_labels: project.fast_track_label_list(),
            protected_paths: s.protected_paths.clone(),
            verify_command: s.verify_command.clone(),
            max_tool_runtime_ms: s.max_tool_runtime_ms,
            mcp_servers: s.mcp_servers.clone(),
        }
    }

    pub fn for_project(pool: &DbPool, project: &crate::models::Project) -> Result<Self> {
        Ok(Self::of(project, &load(pool, project.id)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mcp_entries_need_a_unique_name_and_a_command_or_url() {
        assert!(validate_mcp(&[json!({"name": "docs", "command": "docs-mcp"})]).is_ok());
        assert!(
            validate_mcp(&[json!({"name": "web", "type": "http", "url": "https://m"})]).is_ok()
        );
        assert!(validate_mcp(&[json!({"command": "x"})]).is_err());
        assert!(validate_mcp(&[json!({"name": "x"})]).is_err());
        assert!(validate_mcp(&[
            json!({"name": "a", "command": "x"}),
            json!({"name": "a", "command": "y"})
        ])
        .is_err());
        assert!(one_line("x", "a\nb", 10).is_err());
    }
}

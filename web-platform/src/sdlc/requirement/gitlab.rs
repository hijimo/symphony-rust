//! GitLab REST v4 / GraphQL calls of the requirement flow (design §9.2).
//!
//! All calls use the project token (the project owner's token, design
//! §4.2 and appendix B) and are bound to the project's path: nothing here
//! accepts a project from callers, so tools exposed to the intent LLM cannot
//! reach other projects.

use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::{Client, Method, RequestBuilder, Response};
use serde::Serialize;
use serde_json::{json, Value};

use crate::error::WebPlatformError;
use crate::handlers::network_proxy::load_effective_proxy_config;
use crate::models::Project;
use crate::sdlc::service::project_token;
use crate::AppState;

const PAGE: usize = 100;
const MAX_PAGES: usize = 20;
const BODY_LIMIT: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Milestone {
    pub id: u64,
    pub iid: u64,
    pub title: String,
    pub state: String,
    pub due_date: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub iid: u64,
    pub title: String,
    pub description: String,
    /// `opened` or `closed`.
    pub state: String,
    pub labels: Vec<String>,
    pub web_url: String,
    pub author: String,
    pub assignees: Vec<String>,
    pub milestone: Option<Milestone>,
    pub issue_type: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub closed_at: Option<DateTime<Utc>>,
}

impl Issue {
    pub fn closed(&self) -> bool {
        self.state == "closed"
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    pub id: u64,
    pub body: String,
    pub author: String,
    pub system: bool,
    pub created_at: DateTime<Utc>,
}

/// Child Task of a parent issue (anchor input, same as rust-platform).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildTask {
    pub iid: u64,
    pub title: String,
    pub closed: bool,
}

/// Child Task with what the requirement detail page shows.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNode {
    pub iid: u64,
    pub title: String,
    pub closed: bool,
    pub web_url: Option<String>,
    pub labels: Vec<String>,
}

impl TaskNode {
    pub fn child(&self) -> ChildTask {
        ChildTask {
            iid: self.iid,
            title: self.title.clone(),
            closed: self.closed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelEvent {
    pub label: String,
    /// `add` or `remove`.
    pub action: String,
    pub user: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeRequest {
    pub iid: u64,
    pub title: String,
    /// `opened`, `closed`, `merged` or `locked`.
    pub state: String,
    pub source_branch: String,
    pub target_branch: String,
    pub web_url: String,
    pub sha: Option<String>,
    pub draft: bool,
    pub description: String,
    pub merged_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct RepoFile {
    pub blob_id: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Upload {
    pub markdown: String,
    pub url: String,
}

#[derive(Debug, Clone, Default)]
pub struct NewIssue {
    pub title: String,
    pub description: String,
    pub labels: Vec<String>,
    pub milestone_id: Option<u64>,
    pub assignee_ids: Vec<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct IssueQuery {
    pub labels: Vec<String>,
    /// `opened`, `closed` or `all`.
    pub state: Option<String>,
    /// Matches title and description.
    pub search: Option<String>,
    pub updated_after: Option<DateTime<Utc>>,
    pub per_page: usize,
}

/// GitLab access of the project bound at construction.
#[derive(Clone)]
pub struct ProjectGitLab {
    http: Client,
    host: String,
    token: String,
    project: String,
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

fn parse_time(v: &Value) -> Option<DateTime<Utc>> {
    v.as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc))
}

fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn milestone_of(v: &Value) -> Option<Milestone> {
    v.get("id")?.as_u64().map(|id| Milestone {
        id,
        iid: v["iid"].as_u64().unwrap_or_default(),
        title: str_of(&v["title"]),
        state: str_of(&v["state"]),
        due_date: v["due_date"].as_str().map(str::to_string),
    })
}

fn issue_of(v: &Value) -> Issue {
    Issue {
        iid: v["iid"].as_u64().unwrap_or_default(),
        title: str_of(&v["title"]),
        description: str_of(&v["description"]),
        state: str_of(&v["state"]),
        labels: v["labels"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|l| l.as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        web_url: str_of(&v["web_url"]),
        author: str_of(&v["author"]["username"]),
        assignees: v["assignees"]
            .as_array()
            .map(|a| a.iter().map(|u| str_of(&u["username"])).collect())
            .unwrap_or_default(),
        milestone: milestone_of(&v["milestone"]),
        issue_type: v["issue_type"].as_str().unwrap_or("issue").to_string(),
        created_at: parse_time(&v["created_at"]).unwrap_or_default(),
        updated_at: parse_time(&v["updated_at"]).unwrap_or_default(),
        closed_at: parse_time(&v["closed_at"]),
    }
}

fn note_of(v: &Value) -> Note {
    Note {
        id: v["id"].as_u64().unwrap_or_default(),
        body: str_of(&v["body"]),
        author: str_of(&v["author"]["username"]),
        system: v["system"].as_bool().unwrap_or(false),
        created_at: parse_time(&v["created_at"]).unwrap_or_default(),
    }
}

fn mr_of(v: &Value) -> MergeRequest {
    MergeRequest {
        iid: v["iid"].as_u64().unwrap_or_default(),
        title: str_of(&v["title"]),
        state: str_of(&v["state"]),
        source_branch: str_of(&v["source_branch"]),
        target_branch: str_of(&v["target_branch"]),
        web_url: str_of(&v["web_url"]),
        sha: v["sha"].as_str().map(str::to_string),
        draft: v["draft"].as_bool().unwrap_or(false)
            || v["work_in_progress"].as_bool().unwrap_or(false),
        description: str_of(&v["description"]),
        merged_at: parse_time(&v["merged_at"]),
    }
}

async fn error_of(method: &Method, path: &str, resp: Response) -> WebPlatformError {
    let status = resp.status().as_u16();
    let body: String = resp
        .text()
        .await
        .unwrap_or_default()
        .chars()
        .take(BODY_LIMIT)
        .collect();
    let what = format!("GitLab {method} {path} 返回 {status}：{body}");
    match status {
        401 => WebPlatformError::TokenInvalid(what),
        403 => WebPlatformError::ForbiddenWithReason(what),
        404 => WebPlatformError::NotFound(what),
        400 | 409 | 422 => WebPlatformError::BadRequest(what),
        _ => WebPlatformError::ExternalService(what),
    }
}

impl ProjectGitLab {
    pub fn new(host: &str, token: &str, project: &str, http: Client) -> Self {
        Self {
            http,
            host: host.trim_end_matches('/').to_string(),
            token: token.to_string(),
            project: project.to_string(),
        }
    }

    /// Client for a GitLab project with the project token and proxy.
    pub async fn for_project(app: &AppState, project: &Project) -> Result<Self, WebPlatformError> {
        if project.platform != "gitlab" {
            return Err(WebPlatformError::BadRequest(
                "需求流程只支持 GitLab 项目".into(),
            ));
        }
        let token = project_token(app, project).await?;
        let proxy = load_effective_proxy_config(&app.repo, &app.encryption_key).await?;
        let http = proxy
            .apply_to_reqwest_builder(Client::builder())?
            .timeout(Duration::from_secs(20))
            .user_agent("Symphony-WebPlatform")
            .build()
            .map_err(|e| WebPlatformError::Internal(e.to_string()))?;
        let host = crate::services::project_repos::effective_platform_host(project);
        Ok(Self::new(
            &host,
            &token,
            &format!("{}/{}", project.namespace, project.repo_name),
            http,
        ))
    }

    /// Same project and host with another token (harness token check).
    pub fn with_token(&self, token: &str) -> Self {
        Self {
            http: self.http.clone(),
            host: self.host.clone(),
            token: token.to_string(),
            project: self.project.clone(),
        }
    }

    pub fn project_path(&self) -> &str {
        &self.project
    }

    /// `<host>/<project path>`: identifies the project across instances.
    pub fn project_url(&self) -> String {
        format!("{}/{}", self.host, self.project)
    }

    fn project_api(&self, rest: &str) -> String {
        format!("/projects/{}{rest}", enc(&self.project))
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("{}/api/v4{path}", self.host))
            .header("PRIVATE-TOKEN", &self.token)
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Response, WebPlatformError> {
        let mut req = self.request(method.clone(), path).query(query);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.map_err(|e| {
            WebPlatformError::ExternalService(format!("GitLab {method} {path}：{e}"))
        })?;
        if resp.status().is_success() {
            Ok(resp)
        } else {
            Err(error_of(&method, path, resp).await)
        }
    }

    async fn json(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Value, WebPlatformError> {
        let resp = self.send(method.clone(), path, query, body).await?;
        resp.json()
            .await
            .map_err(|e| WebPlatformError::ExternalService(format!("GitLab {method} {path}：{e}")))
    }

    async fn pages(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Vec<Value>, WebPlatformError> {
        let mut out = Vec::new();
        for page in 1..=MAX_PAGES {
            let mut q: Vec<(&str, String)> = query.to_vec();
            q.push(("per_page", PAGE.to_string()));
            q.push(("page", page.to_string()));
            let v = self.json(Method::GET, path, &q, None).await?;
            let items = v.as_array().cloned().unwrap_or_default();
            let n = items.len();
            out.extend(items);
            if n < PAGE {
                break;
            }
        }
        Ok(out)
    }

    /// Username of the token's account.
    pub async fn current_user(&self) -> Result<String, WebPlatformError> {
        let v = self.json(Method::GET, "/user", &[], None).await?;
        Ok(str_of(&v["username"]))
    }

    pub async fn user_id(&self, username: &str) -> Result<Option<u64>, WebPlatformError> {
        let v = self
            .json(
                Method::GET,
                "/users",
                &[("username", username.to_string())],
                None,
            )
            .await?;
        Ok(v.as_array()
            .and_then(|a| a.first())
            .and_then(|u| u["id"].as_u64()))
    }

    /// Access level of `username` in the project (inherited included).
    pub async fn access_level(&self, username: &str) -> Result<Option<u64>, WebPlatformError> {
        let list = self
            .pages(
                &self.project_api("/members/all"),
                &[("query", username.to_string())],
            )
            .await?;
        Ok(list
            .iter()
            .filter(|m| m["username"].as_str() == Some(username))
            .filter_map(|m| m["access_level"].as_u64())
            .max())
    }

    pub async fn issue(&self, iid: u64) -> Result<Issue, WebPlatformError> {
        let v = self
            .json(
                Method::GET,
                &self.project_api(&format!("/issues/{iid}")),
                &[],
                None,
            )
            .await?;
        Ok(issue_of(&v))
    }

    pub async fn create_issue(&self, new: &NewIssue) -> Result<Issue, WebPlatformError> {
        let mut body = json!({
            "title": new.title,
            "description": new.description,
            "labels": new.labels.join(","),
        });
        if let Some(m) = new.milestone_id {
            body["milestone_id"] = json!(m);
        }
        if !new.assignee_ids.is_empty() {
            body["assignee_ids"] = json!(new.assignee_ids);
        }
        let v = self
            .json(Method::POST, &self.project_api("/issues"), &[], Some(body))
            .await?;
        Ok(issue_of(&v))
    }

    /// Replace the description.
    pub async fn set_description(
        &self,
        iid: u64,
        description: &str,
    ) -> Result<(), WebPlatformError> {
        self.send(
            Method::PUT,
            &self.project_api(&format!("/issues/{iid}")),
            &[],
            Some(json!({"description": description})),
        )
        .await
        .map(|_| ())
    }

    /// Replace title and description.
    pub async fn set_title_and_description(
        &self,
        iid: u64,
        title: &str,
        description: &str,
    ) -> Result<(), WebPlatformError> {
        self.send(
            Method::PUT,
            &self.project_api(&format!("/issues/{iid}")),
            &[],
            Some(json!({"title": title, "description": description})),
        )
        .await
        .map(|_| ())
    }

    pub async fn set_milestone(
        &self,
        iid: u64,
        milestone_id: Option<u64>,
    ) -> Result<(), WebPlatformError> {
        self.send(
            Method::PUT,
            &self.project_api(&format!("/issues/{iid}")),
            &[],
            Some(json!({"milestone_id": milestone_id.unwrap_or(0)})),
        )
        .await
        .map(|_| ())
    }

    /// Add and remove labels in one request.
    pub async fn edit_labels(
        &self,
        iid: u64,
        add: &[String],
        remove: &[String],
    ) -> Result<(), WebPlatformError> {
        let remove: Vec<&String> = remove
            .iter()
            .filter(|r| !add.iter().any(|a| a.eq_ignore_ascii_case(r)))
            .collect();
        let mut body = json!({});
        if !add.is_empty() {
            body["add_labels"] = json!(add.join(","));
        }
        if !remove.is_empty() {
            body["remove_labels"] = json!(remove
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(","));
        }
        self.send(
            Method::PUT,
            &self.project_api(&format!("/issues/{iid}")),
            &[],
            Some(body),
        )
        .await
        .map(|_| ())
    }

    /// Replace the stage label: every other stage label is removed.
    pub async fn set_stage(
        &self,
        iid: u64,
        stage: super::Stage,
        also_remove: &[&str],
    ) -> Result<(), WebPlatformError> {
        let mut remove: Vec<String> = super::stage_labels()
            .into_iter()
            .filter(|l| l != stage.label())
            .collect();
        remove.extend(also_remove.iter().map(|s| s.to_string()));
        self.edit_labels(iid, &[stage.label().to_string()], &remove)
            .await
    }

    pub async fn close_issue(&self, iid: u64) -> Result<(), WebPlatformError> {
        self.send(
            Method::PUT,
            &self.project_api(&format!("/issues/{iid}")),
            &[],
            Some(json!({"state_event": "close"})),
        )
        .await
        .map(|_| ())
    }

    pub async fn list_issues(&self, q: &IssueQuery) -> Result<Vec<Issue>, WebPlatformError> {
        let mut query: Vec<(&str, String)> = vec![
            ("state", q.state.clone().unwrap_or_else(|| "opened".into())),
            ("order_by", "updated_at".into()),
            ("sort", "desc".into()),
            ("issue_type", "issue".into()),
            ("per_page", q.per_page.clamp(1, PAGE).to_string()),
        ];
        if !q.labels.is_empty() {
            query.push(("labels", q.labels.join(",")));
        }
        if let Some(s) = q.search.as_ref().filter(|s| !s.trim().is_empty()) {
            query.push(("search", s.trim().to_string()));
            query.push(("in", "title,description".into()));
        }
        if let Some(t) = q.updated_after {
            query.push(("updated_after", t.to_rfc3339()));
        }
        let v = self
            .json(Method::GET, &self.project_api("/issues"), &query, None)
            .await?;
        Ok(v.as_array()
            .map(|a| a.iter().map(issue_of).collect())
            .unwrap_or_default())
    }

    /// All notes, oldest first.
    pub async fn notes(&self, iid: u64) -> Result<Vec<Note>, WebPlatformError> {
        let list = self
            .pages(
                &self.project_api(&format!("/issues/{iid}/notes")),
                &[("sort", "asc".into()), ("order_by", "created_at".into())],
            )
            .await?;
        let mut notes: Vec<Note> = list.iter().map(note_of).collect();
        notes.sort_by_key(|n| (n.created_at, n.id));
        Ok(notes)
    }

    pub async fn create_note(&self, iid: u64, body: &str) -> Result<Note, WebPlatformError> {
        let v = self
            .json(
                Method::POST,
                &self.project_api(&format!("/issues/{iid}/notes")),
                &[],
                Some(json!({"body": body})),
            )
            .await?;
        Ok(note_of(&v))
    }

    pub async fn edit_note(
        &self,
        iid: u64,
        note_id: u64,
        body: &str,
    ) -> Result<(), WebPlatformError> {
        self.send(
            Method::PUT,
            &self.project_api(&format!("/issues/{iid}/notes/{note_id}")),
            &[],
            Some(json!({"body": body})),
        )
        .await
        .map(|_| ())
    }

    pub async fn label_events(&self, iid: u64) -> Result<Vec<LabelEvent>, WebPlatformError> {
        let list = self
            .pages(
                &self.project_api(&format!("/issues/{iid}/resource_label_events")),
                &[],
            )
            .await?;
        let mut v: Vec<LabelEvent> = list
            .iter()
            .map(|e| LabelEvent {
                label: str_of(&e["label"]["name"]),
                action: str_of(&e["action"]),
                user: str_of(&e["user"]["username"]),
                created_at: parse_time(&e["created_at"]).unwrap_or_default(),
            })
            .collect();
        v.sort_by_key(|e| e.created_at);
        Ok(v)
    }

    /// When `label` was last added.
    pub async fn label_added_at(
        &self,
        iid: u64,
        label: &str,
    ) -> Result<Option<DateTime<Utc>>, WebPlatformError> {
        Ok(self
            .label_events(iid)
            .await?
            .iter()
            .rev()
            .find(|e| e.action == "add" && e.label.eq_ignore_ascii_case(label))
            .map(|e| e.created_at))
    }

    /// Child Tasks of a parent issue (GraphQL work item hierarchy).
    pub async fn child_tasks(&self, iid: u64) -> Result<Vec<TaskNode>, WebPlatformError> {
        let query = "query($path: ID!, $iid: String!) { project(fullPath: $path) { \
            workItems(iids: [$iid]) { nodes { widgets { \
            ... on WorkItemWidgetHierarchy { children(first: 100) { nodes { iid title state webUrl \
            widgets { ... on WorkItemWidgetLabels { labels { nodes { title } } } } } } } \
            } } } } }";
        let resp = self
            .http
            .post(format!("{}/api/graphql", self.host))
            .header("PRIVATE-TOKEN", &self.token)
            .json(&json!({"query": query, "variables": {"path": self.project, "iid": iid.to_string()}}))
            .send()
            .await
            .map_err(|e| WebPlatformError::ExternalService(format!("GitLab GraphQL：{e}")))?;
        if !resp.status().is_success() {
            return Err(error_of(&Method::POST, "/api/graphql", resp).await);
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| WebPlatformError::ExternalService(format!("GitLab GraphQL：{e}")))?;
        if body.get("errors").is_some_and(|e| !e.is_null()) {
            return Err(WebPlatformError::ExternalService(format!(
                "GitLab GraphQL：{}",
                body["errors"]
                    .to_string()
                    .chars()
                    .take(BODY_LIMIT)
                    .collect::<String>()
            )));
        }
        let mut tasks = Vec::new();
        let items = body["data"]["project"]["workItems"]["nodes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for item in items {
            for widget in item["widgets"].as_array().cloned().unwrap_or_default() {
                for child in widget["children"]["nodes"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                {
                    let Some(iid) = child["iid"].as_str().and_then(|s| s.parse().ok()) else {
                        continue;
                    };
                    let labels = child["widgets"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .flat_map(|w| w["labels"]["nodes"].as_array().cloned().unwrap_or_default())
                        .filter_map(|l| l["title"].as_str().map(str::to_string))
                        .collect();
                    tasks.push(TaskNode {
                        iid,
                        title: str_of(&child["title"]),
                        closed: child["state"].as_str() == Some("CLOSED"),
                        web_url: child["webUrl"].as_str().map(str::to_string),
                        labels,
                    });
                }
            }
        }
        tasks.sort_by_key(|t| t.iid);
        Ok(tasks)
    }

    /// Issue link ("依赖", design §4.4): `iid` is blocked by `blocked_by`.
    pub async fn link_blocked_by(&self, iid: u64, blocked_by: u64) -> Result<(), WebPlatformError> {
        self.send(
            Method::POST,
            &self.project_api(&format!("/issues/{blocked_by}/links")),
            &[],
            Some(json!({
                "target_project_id": self.project,
                "target_issue_iid": iid.to_string(),
                "link_type": "blocks",
            })),
        )
        .await
        .map(|_| ())
    }

    pub async fn milestones(&self) -> Result<Vec<Milestone>, WebPlatformError> {
        let list = self
            .pages(
                &self.project_api("/milestones"),
                &[("state", "active".into())],
            )
            .await?;
        Ok(list.iter().filter_map(milestone_of).collect())
    }

    /// Blob id of `path` on `git_ref`, `None` when the file does not exist.
    pub async fn blob_id(
        &self,
        path: &str,
        git_ref: &str,
    ) -> Result<Option<String>, WebPlatformError> {
        let api = self.project_api(&format!("/repository/files/{}", enc(path)));
        let resp = self
            .request(Method::HEAD, &api)
            .query(&[("ref", git_ref)])
            .send()
            .await
            .map_err(|e| WebPlatformError::ExternalService(format!("GitLab HEAD {api}：{e}")))?;
        if resp.status().as_u16() == 404 {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(error_of(&Method::HEAD, &api, resp).await);
        }
        Ok(resp
            .headers()
            .get("X-Gitlab-Blob-Id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string))
    }

    /// Content of `path` on `git_ref`, `None` when it does not exist.
    pub async fn file(
        &self,
        path: &str,
        git_ref: &str,
    ) -> Result<Option<RepoFile>, WebPlatformError> {
        let api = self.project_api(&format!("/repository/files/{}", enc(path)));
        match self
            .json(Method::GET, &api, &[("ref", git_ref.to_string())], None)
            .await
        {
            Ok(v) => {
                use base64::Engine;
                let raw = str_of(&v["content"]).replace(['\n', '\r'], "");
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(raw)
                    .map_err(|e| WebPlatformError::ExternalService(format!("{path}：{e}")))?;
                Ok(Some(RepoFile {
                    blob_id: str_of(&v["blob_id"]),
                    content: String::from_utf8_lossy(&bytes).into_owned(),
                }))
            }
            Err(WebPlatformError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub async fn default_branch(&self) -> Result<String, WebPlatformError> {
        let v = self
            .json(Method::GET, &self.project_api(""), &[], None)
            .await?;
        Ok(v["default_branch"].as_str().unwrap_or("main").to_string())
    }

    /// Upload a file to the project; the markdown links it from an issue.
    pub async fn upload(&self, filename: &str, bytes: Vec<u8>) -> Result<Upload, WebPlatformError> {
        let api = self.project_api("/uploads");
        let part = reqwest::multipart::Part::bytes(bytes).file_name(filename.to_string());
        let form = reqwest::multipart::Form::new().part("file", part);
        let resp = self
            .request(Method::POST, &api)
            .multipart(form)
            .send()
            .await
            .map_err(|e| WebPlatformError::ExternalService(format!("GitLab POST {api}：{e}")))?;
        if !resp.status().is_success() {
            return Err(error_of(&Method::POST, &api, resp).await);
        }
        let v: Value = resp
            .json()
            .await
            .map_err(|e| WebPlatformError::ExternalService(e.to_string()))?;
        Ok(Upload {
            markdown: str_of(&v["markdown"]),
            url: str_of(&v["url"]),
        })
    }

    /// MRs that mention or close the issue.
    pub async fn related_mrs(&self, iid: u64) -> Result<Vec<MergeRequest>, WebPlatformError> {
        let list = self
            .pages(
                &self.project_api(&format!("/issues/{iid}/related_merge_requests")),
                &[],
            )
            .await?;
        Ok(list.iter().map(mr_of).collect())
    }

    /// Open MRs whose target is `branch`.
    pub async fn open_mrs_into(&self, branch: &str) -> Result<Vec<MergeRequest>, WebPlatformError> {
        let list = self
            .pages(
                &self.project_api("/merge_requests"),
                &[
                    ("state", "opened".into()),
                    ("target_branch", branch.to_string()),
                ],
            )
            .await?;
        Ok(list.iter().map(mr_of).collect())
    }

    pub async fn mr(&self, iid: u64) -> Result<MergeRequest, WebPlatformError> {
        let v = self
            .json(
                Method::GET,
                &self.project_api(&format!("/merge_requests/{iid}")),
                &[],
                None,
            )
            .await?;
        Ok(mr_of(&v))
    }

    pub async fn close_mr(&self, iid: u64) -> Result<(), WebPlatformError> {
        self.send(
            Method::PUT,
            &self.project_api(&format!("/merge_requests/{iid}")),
            &[],
            Some(json!({"state_event": "close"})),
        )
        .await
        .map(|_| ())
    }

    /// Commits on `base` that `branch` does not have.
    pub async fn behind_count(&self, branch: &str, base: &str) -> Result<usize, WebPlatformError> {
        let v = self
            .json(
                Method::GET,
                &self.project_api("/repository/compare"),
                &[
                    ("from", branch.to_string()),
                    ("to", base.to_string()),
                    ("straight", "false".into()),
                ],
                None,
            )
            .await?;
        Ok(v["commits"].as_array().map_or(0, Vec::len))
    }

    pub async fn branch_exists(&self, branch: &str) -> Result<bool, WebPlatformError> {
        match self
            .send(
                Method::GET,
                &self.project_api(&format!("/repository/branches/{}", enc(branch))),
                &[],
                None,
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(WebPlatformError::NotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub async fn delete_branch(&self, branch: &str) -> Result<(), WebPlatformError> {
        self.send(
            Method::DELETE,
            &self.project_api(&format!("/repository/branches/{}", enc(branch))),
            &[],
            None,
        )
        .await
        .map(|_| ())
    }
}

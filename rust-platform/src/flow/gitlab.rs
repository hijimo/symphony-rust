//! [`FlowApi`] over GitLab REST v4 and GraphQL.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    ChildTask, Commit, FlowApi, FlowError, FlowIssue, LabelAction, LabelEvent, MergeRequest, Note,
    Pipeline, ProtectedBranch,
};
use crate::stage::Stage;

const PER_PAGE: &str = "100";
const MAX_PAGES: u32 = 50;
const BODY_LIMIT: usize = 500;

pub struct GitlabFlowApi {
    client: reqwest::Client,
    /// `<host>/api/v4`
    api_base: String,
    token: String,
    /// Project that holds the issues.
    project: String,
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

fn parse_time(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|t| t.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

#[derive(Deserialize)]
struct ApiIssue {
    iid: u64,
    title: String,
    description: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    state: String,
}

#[derive(Deserialize)]
struct ApiUser {
    username: String,
}

#[derive(Deserialize)]
struct ApiNote {
    id: u64,
    body: String,
    author: ApiUser,
    created_at: String,
    #[serde(default)]
    system: bool,
}

#[derive(Deserialize)]
struct ApiLabelRef {
    name: String,
}

#[derive(Deserialize)]
struct ApiLabelEvent {
    id: u64,
    action: String,
    label: Option<ApiLabelRef>,
    user: Option<ApiUser>,
    created_at: String,
}

#[derive(Deserialize)]
struct ApiAccess {
    access_level: u32,
}

#[derive(Deserialize)]
struct ApiProtected {
    #[serde(default)]
    push_access_levels: Vec<ApiAccess>,
}

#[derive(Deserialize)]
struct ApiCommitRef {
    id: String,
}

#[derive(Deserialize)]
struct ApiBranch {
    name: String,
    commit: ApiCommitRef,
}

#[derive(Deserialize)]
struct ApiPipeline {
    id: u64,
    sha: String,
    status: String,
}

#[derive(Deserialize)]
struct ApiMr {
    iid: u64,
    source_branch: String,
    target_branch: String,
    state: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    work_in_progress: bool,
    #[serde(default)]
    has_conflicts: bool,
    #[serde(default)]
    sha: Option<String>,
    description: Option<String>,
    web_url: String,
    head_pipeline: Option<ApiPipeline>,
}

#[derive(Deserialize)]
struct ApiCommit {
    id: String,
    #[serde(default)]
    parent_ids: Vec<String>,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct ApiDiff {
    old_path: String,
    new_path: String,
}

#[derive(Deserialize)]
struct ApiCompare {
    #[serde(default)]
    commits: Vec<Value>,
}

fn mr(project: &str, m: ApiMr) -> MergeRequest {
    MergeRequest {
        project: project.to_string(),
        iid: m.iid,
        source_branch: m.source_branch,
        target_branch: m.target_branch,
        state: m.state,
        draft: m.draft || m.work_in_progress,
        has_conflicts: m.has_conflicts,
        sha: m.sha.unwrap_or_default(),
        description: m.description.unwrap_or_default(),
        web_url: m.web_url,
        head_pipeline: m.head_pipeline.map(|p| Pipeline {
            id: p.id,
            sha: p.sha,
            status: p.status,
        }),
    }
}

fn paths(diffs: Vec<ApiDiff>) -> Vec<String> {
    let mut v: Vec<String> = diffs
        .into_iter()
        .flat_map(|d| [d.old_path, d.new_path])
        .collect();
    v.sort();
    v.dedup();
    v
}

impl GitlabFlowApi {
    /// `api_base` is `<host>/api/v4`; `project` holds the issues.
    pub fn new(api_base: &str, token: &str, project: &str) -> Result<Self, FlowError> {
        let client = crate::proxy::proxy_aware_client_builder()
            .map_err(|e| FlowError::Transport(e.to_string()))?
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| FlowError::Transport(e.to_string()))?;
        Ok(Self {
            client,
            api_base: api_base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            project: project.to_string(),
        })
    }

    fn issue_path(&self, iid: u64) -> String {
        format!("/projects/{}/issues/{iid}", enc(&self.project))
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<reqwest::Response, FlowError> {
        let mut req = self
            .client
            .request(method.clone(), format!("{}{}", self.api_base, path))
            .header("PRIVATE-TOKEN", &self.token)
            .query(query);
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| FlowError::Transport(e.to_string()))?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        Err(FlowError::Http {
            method: method.to_string(),
            path: path.to_string(),
            status,
            body: text.chars().take(BODY_LIMIT).collect(),
        })
    }

    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, FlowError> {
        self.send(Method::GET, path, query, None)
            .await?
            .json()
            .await
            .map_err(|e| FlowError::Decode(format!("{path}: {e}")))
    }

    async fn get_pages<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Vec<T>, FlowError> {
        let mut out = Vec::new();
        for page in 1..=MAX_PAGES {
            let page_s = page.to_string();
            let mut q: Vec<(&str, &str)> = query.to_vec();
            q.push(("per_page", PER_PAGE));
            q.push(("page", &page_s));
            let resp = self.send(Method::GET, path, &q, None).await?;
            let next = resp
                .headers()
                .get("x-next-page")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| !v.trim().is_empty());
            let items: Vec<T> = resp
                .json()
                .await
                .map_err(|e| FlowError::Decode(format!("{path}: {e}")))?;
            out.extend(items);
            if !next {
                break;
            }
        }
        Ok(out)
    }

    async fn put(&self, path: &str, body: Value) -> Result<(), FlowError> {
        self.send(Method::PUT, path, &[], Some(&body))
            .await
            .map(|_| ())
    }

    fn graphql_url(&self) -> String {
        let host = self
            .api_base
            .strip_suffix("/api/v4")
            .unwrap_or(&self.api_base);
        format!("{host}/api/graphql")
    }
}

#[async_trait]
impl FlowApi for GitlabFlowApi {
    async fn current_user(&self) -> Result<String, FlowError> {
        let u: ApiUser = self.get("/user", &[]).await?;
        Ok(u.username)
    }

    async fn issue(&self, iid: u64) -> Result<FlowIssue, FlowError> {
        let i: ApiIssue = self.get(&self.issue_path(iid), &[]).await?;
        Ok(FlowIssue {
            iid: i.iid,
            title: i.title,
            description: i.description.unwrap_or_default(),
            labels: i.labels,
            closed: i.state.eq_ignore_ascii_case("closed"),
        })
    }

    async fn set_stage(&self, iid: u64, stage: Stage) -> Result<(), FlowError> {
        let others: Vec<&str> = Stage::all_labels()
            .into_iter()
            .filter(|l| *l != stage.label())
            .collect();
        self.put(
            &self.issue_path(iid),
            json!({"add_labels": stage.label(), "remove_labels": others.join(",")}),
        )
        .await
    }

    async fn add_labels(&self, iid: u64, labels: &[&str]) -> Result<(), FlowError> {
        if labels.is_empty() {
            return Ok(());
        }
        self.put(
            &self.issue_path(iid),
            json!({"add_labels": labels.join(",")}),
        )
        .await
    }

    async fn remove_labels(&self, iid: u64, labels: &[&str]) -> Result<(), FlowError> {
        if labels.is_empty() {
            return Ok(());
        }
        self.put(
            &self.issue_path(iid),
            json!({"remove_labels": labels.join(",")}),
        )
        .await
    }

    async fn comment(&self, iid: u64, body: &str) -> Result<(), FlowError> {
        self.send(
            Method::POST,
            &format!("{}/notes", self.issue_path(iid)),
            &[],
            Some(&json!({ "body": body })),
        )
        .await
        .map(|_| ())
    }

    async fn notes(&self, iid: u64) -> Result<Vec<Note>, FlowError> {
        let notes: Vec<ApiNote> = self
            .get_pages(
                &format!("{}/notes", self.issue_path(iid)),
                &[("sort", "asc"), ("order_by", "created_at")],
            )
            .await?;
        Ok(notes
            .into_iter()
            .map(|n| Note {
                id: n.id,
                body: n.body,
                author: n.author.username,
                created_at: parse_time(&n.created_at),
                system: n.system,
            })
            .collect())
    }

    async fn label_events(&self, iid: u64) -> Result<Vec<LabelEvent>, FlowError> {
        let events: Vec<ApiLabelEvent> = self
            .get_pages(
                &format!("{}/resource_label_events", self.issue_path(iid)),
                &[],
            )
            .await?;
        let mut v: Vec<LabelEvent> = events
            .into_iter()
            .filter_map(|e| {
                Some(LabelEvent {
                    id: e.id,
                    label: e.label?.name,
                    action: if e.action == "add" {
                        LabelAction::Add
                    } else {
                        LabelAction::Remove
                    },
                    user: e.user.map(|u| u.username).unwrap_or_default(),
                    created_at: parse_time(&e.created_at),
                })
            })
            .collect();
        v.sort_by_key(|e| (e.created_at, e.id));
        Ok(v)
    }

    async fn child_tasks(&self, iid: u64) -> Result<Vec<ChildTask>, FlowError> {
        let query = "query($path: ID!, $iid: String!) { project(fullPath: $path) { \
            workItems(iids: [$iid]) { nodes { widgets { \
            ... on WorkItemWidgetHierarchy { children(first: 100) { nodes { iid title state } } } \
            } } } } }";
        let resp = self
            .client
            .post(self.graphql_url())
            .header("PRIVATE-TOKEN", &self.token)
            .json(&json!({"query": query, "variables": {"path": self.project, "iid": iid.to_string()}}))
            .send()
            .await
            .map_err(|e| FlowError::Transport(e.to_string()))?;
        let status = resp.status().as_u16();
        let body: Value = resp
            .json()
            .await
            .map_err(|e| FlowError::Decode(format!("graphql: {e}")))?;
        if status >= 400 || body.get("errors").is_some_and(|e| !e.is_null()) {
            return Err(FlowError::Http {
                method: "POST".into(),
                path: "/api/graphql".into(),
                status: if status >= 400 { status } else { 422 },
                body: body.to_string().chars().take(BODY_LIMIT).collect(),
            });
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
                    tasks.push(ChildTask {
                        iid,
                        title: child["title"].as_str().unwrap_or_default().to_string(),
                        closed: child["state"].as_str() == Some("CLOSED"),
                    });
                }
            }
        }
        tasks.sort_by_key(|t| t.iid);
        Ok(tasks)
    }

    async fn close_issue(&self, iid: u64) -> Result<(), FlowError> {
        self.put(&self.issue_path(iid), json!({"state_event": "close"}))
            .await
    }

    async fn default_branch(&self, project: &str) -> Result<String, FlowError> {
        #[derive(Deserialize)]
        struct P {
            default_branch: Option<String>,
        }
        let p: P = self
            .get(&format!("/projects/{}", enc(project)), &[])
            .await?;
        p.default_branch
            .ok_or_else(|| FlowError::Decode(format!("{project}: no default branch")))
    }

    async fn protected_branch(
        &self,
        project: &str,
        branch: &str,
    ) -> Result<Option<ProtectedBranch>, FlowError> {
        let path = format!(
            "/projects/{}/protected_branches/{}",
            enc(project),
            enc(branch)
        );
        match self.get::<ApiProtected>(&path, &[]).await {
            Ok(p) => Ok(Some(ProtectedBranch {
                push_access_levels: p
                    .push_access_levels
                    .into_iter()
                    .map(|a| a.access_level)
                    .collect(),
            })),
            Err(e) if e.is_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn member_access_level(
        &self,
        project: &str,
        username: &str,
    ) -> Result<Option<u32>, FlowError> {
        #[derive(Deserialize)]
        struct M {
            username: String,
            access_level: u32,
        }
        let path = format!("/projects/{}/members/all", enc(project));
        let members: Vec<M> = self.get_pages(&path, &[("query", username)]).await?;
        Ok(members
            .into_iter()
            .filter(|m| m.username == username)
            .map(|m| m.access_level)
            .max())
    }

    async fn branch_sha(&self, project: &str, branch: &str) -> Result<Option<String>, FlowError> {
        let path = format!(
            "/projects/{}/repository/branches/{}",
            enc(project),
            enc(branch)
        );
        match self.get::<ApiBranch>(&path, &[]).await {
            Ok(b) => Ok(Some(b.commit.id)),
            Err(e) if e.is_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn branches(
        &self,
        project: &str,
        search: &str,
    ) -> Result<Vec<(String, String)>, FlowError> {
        let branches: Vec<ApiBranch> = self
            .get_pages(
                &format!("/projects/{}/repository/branches", enc(project)),
                &[("search", search)],
            )
            .await?;
        Ok(branches
            .into_iter()
            .map(|b| (b.name, b.commit.id))
            .collect())
    }

    async fn open_merge_requests(
        &self,
        project: &str,
        target_branch: &str,
        source_branch: Option<&str>,
    ) -> Result<Vec<MergeRequest>, FlowError> {
        let mut q = vec![("state", "opened"), ("target_branch", target_branch)];
        if let Some(s) = source_branch {
            q.push(("source_branch", s));
        }
        let mrs: Vec<ApiMr> = self
            .get_pages(&format!("/projects/{}/merge_requests", enc(project)), &q)
            .await?;
        Ok(mrs.into_iter().map(|m| mr(project, m)).collect())
    }

    async fn merge_request(&self, project: &str, iid: u64) -> Result<MergeRequest, FlowError> {
        let m: ApiMr = self
            .get(
                &format!("/projects/{}/merge_requests/{iid}", enc(project)),
                &[],
            )
            .await?;
        Ok(mr(project, m))
    }

    async fn pipeline_for_sha(
        &self,
        project: &str,
        sha: &str,
    ) -> Result<Option<Pipeline>, FlowError> {
        // Newest first; `sha` must be the full SHA.
        let list: Vec<ApiPipeline> = self
            .get(
                &format!("/projects/{}/pipelines", enc(project)),
                &[("sha", sha), ("per_page", "1")],
            )
            .await?;
        Ok(list.into_iter().next().map(|p| Pipeline {
            id: p.id,
            sha: p.sha,
            status: p.status,
        }))
    }

    async fn pipeline_failure_reasons(
        &self,
        project: &str,
        pipeline_id: u64,
    ) -> Result<Vec<String>, FlowError> {
        #[derive(Deserialize)]
        struct Job {
            failure_reason: Option<String>,
        }
        let jobs: Vec<Job> = self
            .get_pages(
                &format!("/projects/{}/pipelines/{pipeline_id}/jobs", enc(project)),
                &[("scope[]", "failed")],
            )
            .await?;
        Ok(jobs.into_iter().filter_map(|j| j.failure_reason).collect())
    }

    async fn behind_count(&self, project: &str, sha: &str, target: &str) -> Result<u32, FlowError> {
        let c: ApiCompare = self
            .get(
                &format!("/projects/{}/repository/compare", enc(project)),
                &[("from", sha), ("to", target), ("straight", "false")],
            )
            .await?;
        Ok(c.commits.len() as u32)
    }

    async fn merge_request_commits(
        &self,
        project: &str,
        iid: u64,
    ) -> Result<Vec<Commit>, FlowError> {
        let commits: Vec<ApiCommit> = self
            .get_pages(
                &format!("/projects/{}/merge_requests/{iid}/commits", enc(project)),
                &[],
            )
            .await?;
        // GitLab lists newest first.
        Ok(commits
            .into_iter()
            .rev()
            .map(|c| Commit {
                sha: c.id,
                message: c.message,
                parents: c.parent_ids,
            })
            .collect())
    }

    async fn commit_files(&self, project: &str, sha: &str) -> Result<Vec<String>, FlowError> {
        let diffs: Vec<ApiDiff> = self
            .get_pages(
                &format!(
                    "/projects/{}/repository/commits/{}/diff",
                    enc(project),
                    enc(sha)
                ),
                &[],
            )
            .await?;
        Ok(paths(diffs))
    }

    async fn compare_files(
        &self,
        project: &str,
        from: &str,
        to: &str,
    ) -> Result<Vec<String>, FlowError> {
        #[derive(Deserialize)]
        struct Compare {
            #[serde(default)]
            diffs: Vec<ApiDiff>,
        }
        let c: Compare = self
            .get(
                &format!("/projects/{}/repository/compare", enc(project)),
                &[("from", from), ("to", to), ("straight", "true")],
            )
            .await?;
        Ok(paths(c.diffs))
    }

    async fn merge_request_files(&self, project: &str, iid: u64) -> Result<Vec<String>, FlowError> {
        let diffs: Vec<ApiDiff> = self
            .get_pages(
                &format!("/projects/{}/merge_requests/{iid}/diffs", enc(project)),
                &[],
            )
            .await?;
        Ok(paths(diffs))
    }

    async fn merge(&self, project: &str, iid: u64, sha: &str) -> Result<(), FlowError> {
        self.put(
            &format!("/projects/{}/merge_requests/{iid}/merge", enc(project)),
            json!({"sha": sha}),
        )
        .await
    }
}

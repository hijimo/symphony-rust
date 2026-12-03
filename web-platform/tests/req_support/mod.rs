//! Test harness for the requirement flow carried by GitLab issues
//! (docs/方案/harness-runner-refactor-design.md §3, §4):
//! - an in-process fake GitLab (REST v4 + the GraphQL child-Task query),
//! - a fake chat-completions LLM with scripted replies,
//! - a web-platform app with a GitLab project `team/app`.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{Path as AxPath, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use dashmap::DashMap;
use reqwest::Client;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

use web_platform::auth::password::hash_password;
use web_platform::auth::rate_limit::RateLimiter;
use web_platform::concurrency::ConcurrencyManager;
use web_platform::crypto;
use web_platform::db::init_pool;
use web_platform::process_manager::ProcessManager;
use web_platform::repository::{
    ProjectMemberRepository, SqliteRepository, UserConfigRepository, UserRepository,
};
use web_platform::router::create_router;
use web_platform::services::cache::ApiCache;
use web_platform::{AppState, Phase3RateLimiter, PlatformHostSemaphores};

pub const KEY: [u8; 32] = [0x42u8; 32];
pub const PROJECT: &str = "team/app";
/// Username of the project token's account (the project owner).
pub const TOKEN_USER: &str = "admin";

// ---------------------------------------------------------------- fake GitLab

#[derive(Debug, Clone)]
pub struct FIssue {
    pub iid: u64,
    pub title: String,
    pub description: String,
    pub labels: Vec<String>,
    pub state: String,
    pub issue_type: String,
    pub milestone_id: Option<u64>,
    pub assignee_ids: Vec<u64>,
    pub author: String,
    pub parent: Option<u64>,
    pub links: Vec<u64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct FNote {
    pub id: u64,
    pub body: String,
    pub author: String,
    pub system: bool,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct FEvent {
    pub label: String,
    pub action: String,
    pub user: String,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct FMr {
    pub iid: u64,
    pub title: String,
    pub description: String,
    pub state: String,
    pub source: String,
    pub target: String,
    pub sha: String,
    pub issues: Vec<u64>,
}

#[derive(Debug, Clone)]
pub struct FMilestone {
    pub id: u64,
    pub iid: u64,
    pub title: String,
    pub state: String,
}

pub struct FakeGitLab {
    pub issues: Mutex<BTreeMap<u64, FIssue>>,
    pub notes: Mutex<BTreeMap<u64, Vec<FNote>>>,
    pub events: Mutex<BTreeMap<u64, Vec<FEvent>>>,
    pub milestones: Mutex<Vec<FMilestone>>,
    /// username -> access level in the project.
    pub members: Mutex<BTreeMap<String, u64>>,
    /// username -> user id.
    pub users: Mutex<BTreeMap<String, u64>>,
    pub mrs: Mutex<BTreeMap<u64, FMr>>,
    pub branches: Mutex<BTreeSet<String>>,
    /// branch -> commits on the default branch it lacks.
    pub behind: Mutex<BTreeMap<String, usize>>,
    /// path -> content on the default branch.
    pub files: Mutex<BTreeMap<String, String>>,
    /// (file name, size) of uploads.
    pub uploads: Mutex<Vec<(String, usize)>>,
    /// "METHOD /path" of every request.
    pub requests: Mutex<Vec<String>>,
    /// Request paths (prefix) answered with 500.
    pub failing: Mutex<Vec<String>>,
    /// Extra tokens -> username of their account (`GET /user`).
    pub tokens: Mutex<BTreeMap<String, String>>,
    clock: AtomicU64,
    next_note: AtomicU64,
    /// Time of the first write; each write is 10 s later.
    pub clock_base: Mutex<chrono::DateTime<chrono::Utc>>,
}

impl Default for FakeGitLab {
    fn default() -> Self {
        let mut users = BTreeMap::new();
        users.insert(TOKEN_USER.to_string(), 1);
        let mut members = BTreeMap::new();
        members.insert(TOKEN_USER.to_string(), 50);
        Self {
            issues: Mutex::default(),
            notes: Mutex::default(),
            events: Mutex::default(),
            milestones: Mutex::default(),
            members: Mutex::new(members),
            users: Mutex::new(users),
            mrs: Mutex::default(),
            branches: Mutex::new(BTreeSet::from(["main".to_string()])),
            behind: Mutex::default(),
            files: Mutex::default(),
            uploads: Mutex::default(),
            requests: Mutex::default(),
            failing: Mutex::default(),
            tokens: Mutex::default(),
            clock: AtomicU64::new(0),
            next_note: AtomicU64::new(100),
            clock_base: Mutex::new(
                chrono::DateTime::parse_from_rfc3339("2026-11-01T00:00:00Z")
                    .unwrap()
                    .with_timezone(&chrono::Utc),
            ),
        }
    }
}

fn label_eq(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

impl FakeGitLab {
    /// Next timestamp; every write gets a later one.
    pub fn tick(&self) -> String {
        let n = self.clock.fetch_add(1, Ordering::SeqCst);
        let t = *self.clock_base.lock().unwrap() + chrono::Duration::seconds(n as i64 * 10);
        t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
    }

    pub fn add_issue(&self, title: &str, description: &str, labels: &[&str]) -> u64 {
        let at = self.tick();
        let mut m = self.issues.lock().unwrap();
        let iid = m.keys().max().copied().unwrap_or(0) + 1;
        m.insert(
            iid,
            FIssue {
                iid,
                title: title.into(),
                description: description.into(),
                labels: labels.iter().map(|s| s.to_string()).collect(),
                state: "opened".into(),
                issue_type: "issue".into(),
                milestone_id: None,
                assignee_ids: vec![],
                author: "alice".into(),
                parent: None,
                links: vec![],
                created_at: at.clone(),
                updated_at: at.clone(),
            },
        );
        drop(m);
        for l in labels {
            self.event(iid, l, "add", "alice");
        }
        iid
    }

    /// Child Task of `parent`.
    pub fn add_task(&self, parent: u64, title: &str, closed: bool) -> u64 {
        let iid = self.add_issue(title, "", &["status/todo"]);
        let mut m = self.issues.lock().unwrap();
        let t = m.get_mut(&iid).unwrap();
        t.issue_type = "task".into();
        t.parent = Some(parent);
        if closed {
            t.state = "closed".into();
        }
        iid
    }

    /// Later writes happen from `t` on (e.g. now, for fresh label events).
    pub fn start_clock_at(&self, t: chrono::DateTime<chrono::Utc>) {
        *self.clock_base.lock().unwrap() = t;
        self.clock.store(0, Ordering::SeqCst);
    }

    pub fn close(&self, iid: u64) {
        self.issues.lock().unwrap().get_mut(&iid).unwrap().state = "closed".into();
    }

    pub fn issue(&self, iid: u64) -> FIssue {
        self.issues.lock().unwrap().get(&iid).cloned().unwrap()
    }

    pub fn labels(&self, iid: u64) -> Vec<String> {
        self.issue(iid).labels
    }

    pub fn has_label(&self, iid: u64, label: &str) -> bool {
        self.labels(iid).iter().any(|l| label_eq(l, label))
    }

    pub fn set_description(&self, iid: u64, d: &str) {
        self.issues
            .lock()
            .unwrap()
            .get_mut(&iid)
            .unwrap()
            .description = d.into();
    }

    /// Label change made by `user` (with events).
    pub fn relabel(&self, iid: u64, add: &[&str], remove: &[&str], user: &str) {
        for r in remove {
            let had = {
                let mut m = self.issues.lock().unwrap();
                let i = m.get_mut(&iid).unwrap();
                let before = i.labels.len();
                i.labels.retain(|l| !label_eq(l, r));
                before != i.labels.len()
            };
            if had {
                self.event(iid, r, "remove", user);
            }
        }
        for a in add {
            let new = {
                let mut m = self.issues.lock().unwrap();
                let i = m.get_mut(&iid).unwrap();
                if i.labels.iter().any(|l| label_eq(l, a)) {
                    false
                } else {
                    i.labels.push(a.to_string());
                    true
                }
            };
            if new {
                self.event(iid, a, "add", user);
            }
        }
    }

    fn event(&self, iid: u64, label: &str, action: &str, user: &str) {
        let at = self.tick();
        self.events
            .lock()
            .unwrap()
            .entry(iid)
            .or_default()
            .push(FEvent {
                label: label.into(),
                action: action.into(),
                user: user.into(),
                created_at: at,
            });
    }

    pub fn add_note(&self, iid: u64, author: &str, body: &str) -> u64 {
        let id = self.next_note.fetch_add(1, Ordering::SeqCst);
        let at = self.tick();
        self.notes
            .lock()
            .unwrap()
            .entry(iid)
            .or_default()
            .push(FNote {
                id,
                body: body.into(),
                author: author.into(),
                system: false,
                created_at: at,
            });
        id
    }

    pub fn edit_note(&self, iid: u64, id: u64, body: &str) {
        let mut m = self.notes.lock().unwrap();
        let n = m
            .get_mut(&iid)
            .and_then(|v| v.iter_mut().find(|n| n.id == id))
            .unwrap();
        n.body = body.into();
    }

    pub fn notes_of(&self, iid: u64) -> Vec<FNote> {
        self.notes
            .lock()
            .unwrap()
            .get(&iid)
            .cloned()
            .unwrap_or_default()
    }

    /// Bodies of the notes containing `needle`.
    pub fn notes_with(&self, iid: u64, needle: &str) -> Vec<String> {
        self.notes_of(iid)
            .into_iter()
            .filter(|n| n.body.contains(needle))
            .map(|n| n.body)
            .collect()
    }

    pub fn add_member(&self, username: &str, access_level: u64) {
        let id = {
            let users = self.users.lock().unwrap();
            users.values().max().copied().unwrap_or(1) + 1
        };
        self.users
            .lock()
            .unwrap()
            .entry(username.into())
            .or_insert(id);
        self.members
            .lock()
            .unwrap()
            .insert(username.into(), access_level);
    }

    pub fn add_milestone(&self, title: &str) -> u64 {
        let mut m = self.milestones.lock().unwrap();
        let id = 500 + m.len() as u64;
        let iid = m.len() as u64 + 1;
        m.push(FMilestone {
            id,
            iid,
            title: title.into(),
            state: "active".into(),
        });
        id
    }

    pub fn add_mr(&self, title: &str, source: &str, target: &str, issues: &[u64]) -> u64 {
        let mut m = self.mrs.lock().unwrap();
        let iid = m.keys().max().copied().unwrap_or(0) + 1;
        m.insert(
            iid,
            FMr {
                iid,
                title: title.into(),
                description: String::new(),
                state: "opened".into(),
                source: source.into(),
                target: target.into(),
                sha: format!("{:040x}", iid * 7919),
                issues: issues.to_vec(),
            },
        );
        drop(m);
        self.branches.lock().unwrap().insert(source.into());
        iid
    }

    pub fn mr(&self, iid: u64) -> FMr {
        self.mrs.lock().unwrap().get(&iid).cloned().unwrap()
    }

    pub fn requests_matching(&self, needle: &str) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.contains(needle))
            .cloned()
            .collect()
    }
}

type GS = Arc<FakeGitLab>;
type Q = Query<HashMap<String, String>>;

fn user(name: &str) -> Value {
    json!({"username": name, "name": name})
}

fn issue_json(st: &FakeGitLab, i: &FIssue) -> Value {
    let milestone = i.milestone_id.and_then(|id| {
        st.milestones
            .lock()
            .unwrap()
            .iter()
            .find(|m| m.id == id)
            .map(|m| json!({"id": m.id, "iid": m.iid, "title": m.title, "state": m.state}))
    });
    let users = st.users.lock().unwrap();
    let assignees: Vec<Value> = i
        .assignee_ids
        .iter()
        .filter_map(|id| users.iter().find(|(_, v)| *v == id).map(|(k, _)| user(k)))
        .collect();
    json!({
        "iid": i.iid, "id": i.iid + 10000, "title": i.title, "description": i.description,
        "state": i.state, "labels": i.labels, "author": user(&i.author), "assignees": assignees,
        "milestone": milestone, "issue_type": i.issue_type,
        "created_at": i.created_at, "updated_at": i.updated_at,
        "closed_at": if i.state == "closed" { json!(i.updated_at) } else { Value::Null },
        "web_url": format!("http://gitlab.local/{PROJECT}/-/issues/{}", i.iid),
    })
}

fn note_json(n: &FNote) -> Value {
    json!({"id": n.id, "body": n.body, "author": user(&n.author), "system": n.system,
           "created_at": n.created_at})
}

fn mr_json(m: &FMr) -> Value {
    json!({"iid": m.iid, "title": m.title, "description": m.description, "state": m.state,
           "source_branch": m.source, "target_branch": m.target, "sha": m.sha, "draft": false,
           "web_url": format!("http://gitlab.local/{PROJECT}/-/merge_requests/{}", m.iid),
           "merged_at": if m.state == "merged" { json!("2026-11-02T00:00:00Z") } else { Value::Null }})
}

fn split(v: Option<&Value>) -> Vec<String> {
    v.and_then(|x| x.as_str())
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

async fn log_and_fail(
    State(st): State<GS>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let line = format!("{} {}", req.method(), req.uri());
    st.requests.lock().unwrap().push(line.clone());
    let path = req.uri().path().to_string();
    if st
        .failing
        .lock()
        .unwrap()
        .iter()
        .any(|f| path.contains(f.as_str()))
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, "boom").into_response();
    }
    next.run(req).await
}

async fn current_user(State(st): State<GS>, headers: HeaderMap) -> Response {
    let token = headers
        .get("PRIVATE-TOKEN")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    if token == "owner-gitlab-token" {
        return Json(json!({"id": 1, "username": TOKEN_USER})).into_response();
    }
    match st.tokens.lock().unwrap().get(&token) {
        Some(u) => Json(json!({"id": 9, "username": u})).into_response(),
        None => (
            StatusCode::UNAUTHORIZED,
            Json(json!({"message": "401 Unauthorized"})),
        )
            .into_response(),
    }
}

async fn find_users(State(st): State<GS>, Query(q): Q) -> Json<Value> {
    let name = q.get("username").cloned().unwrap_or_default();
    let users = st.users.lock().unwrap();
    Json(json!(users
        .get(&name)
        .map(|id| vec![json!({"id": id, "username": name})])
        .unwrap_or_default()))
}

async fn get_project() -> Json<Value> {
    Json(
        json!({"id": 77, "path_with_namespace": PROJECT, "default_branch": "main",
                "permissions": {"project_access": {"access_level": 50}}}),
    )
}

async fn members(State(st): State<GS>, Query(q): Q) -> Json<Value> {
    let query = q.get("query").cloned().unwrap_or_default();
    let m = st.members.lock().unwrap();
    Json(json!(m
        .iter()
        .filter(|(u, _)| u.contains(&query))
        .map(|(u, l)| json!({"username": u, "access_level": l}))
        .collect::<Vec<_>>()))
}

async fn list_issues(State(st): State<GS>, Query(q): Q) -> Json<Value> {
    let state = q.get("state").cloned().unwrap_or_else(|| "opened".into());
    let labels: Vec<String> = q
        .get("labels")
        .map(|s| s.split(',').map(str::to_string).collect())
        .unwrap_or_default();
    let search = q.get("search").cloned().unwrap_or_default().to_lowercase();
    let only_issues = q.get("issue_type").map(String::as_str) == Some("issue");
    let m = st.issues.lock().unwrap().clone();
    let mut list: Vec<&FIssue> = m
        .values()
        .filter(|i| state == "all" || i.state == state)
        .filter(|i| !only_issues || i.issue_type == "issue")
        .filter(|i| {
            labels
                .iter()
                .all(|l| i.labels.iter().any(|x| label_eq(x, l)))
        })
        .filter(|i| {
            search.is_empty()
                || search.split_whitespace().all(|w| {
                    i.title.to_lowercase().contains(w) || i.description.to_lowercase().contains(w)
                })
        })
        .collect();
    list.reverse();
    Json(json!(list
        .iter()
        .map(|i| issue_json(&st, i))
        .collect::<Vec<_>>()))
}

async fn create_issue(State(st): State<GS>, Json(b): Json<Value>) -> Json<Value> {
    let labels = split(b.get("labels"));
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let iid = st.add_issue(
        b["title"].as_str().unwrap_or(""),
        b["description"].as_str().unwrap_or(""),
        &[],
    );
    st.relabel(iid, &refs, &[], TOKEN_USER);
    {
        let mut m = st.issues.lock().unwrap();
        let i = m.get_mut(&iid).unwrap();
        i.author = TOKEN_USER.into();
        i.milestone_id = b["milestone_id"].as_u64();
        i.assignee_ids = b["assignee_ids"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_u64()).collect())
            .unwrap_or_default();
    }
    Json(issue_json(&st, &st.issue(iid)))
}

async fn get_issue(State(st): State<GS>, AxPath((_p, iid)): AxPath<(String, u64)>) -> Response {
    let i = st.issues.lock().unwrap().get(&iid).cloned();
    match i {
        Some(i) => Json(issue_json(&st, &i)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "404 Not found"})),
        )
            .into_response(),
    }
}

async fn update_issue(
    State(st): State<GS>,
    AxPath((_p, iid)): AxPath<(String, u64)>,
    Json(b): Json<Value>,
) -> Response {
    if !st.issues.lock().unwrap().contains_key(&iid) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let add = split(b.get("add_labels"));
    let remove = split(b.get("remove_labels"));
    st.relabel(
        iid,
        &add.iter().map(String::as_str).collect::<Vec<_>>(),
        &remove.iter().map(String::as_str).collect::<Vec<_>>(),
        TOKEN_USER,
    );
    let at = st.tick();
    {
        let mut m = st.issues.lock().unwrap();
        let i = m.get_mut(&iid).unwrap();
        if let Some(d) = b["description"].as_str() {
            i.description = d.into();
        }
        if let Some(t) = b["title"].as_str() {
            i.title = t.into();
        }
        if let Some(mid) = b.get("milestone_id").and_then(Value::as_u64) {
            i.milestone_id = (mid != 0).then_some(mid);
        }
        if b["state_event"] == "close" {
            i.state = "closed".into();
        }
        i.updated_at = at;
    }
    Json(issue_json(&st, &st.issue(iid))).into_response()
}

async fn list_notes(
    State(st): State<GS>,
    AxPath((_p, iid)): AxPath<(String, u64)>,
    Query(q): Q,
) -> Json<Value> {
    let page: usize = q.get("page").and_then(|p| p.parse().ok()).unwrap_or(1);
    let per: usize = q.get("per_page").and_then(|p| p.parse().ok()).unwrap_or(20);
    let notes = st.notes_of(iid);
    Json(json!(notes
        .iter()
        .skip((page - 1) * per)
        .take(per)
        .map(note_json)
        .collect::<Vec<_>>()))
}

async fn create_note(
    State(st): State<GS>,
    AxPath((_p, iid)): AxPath<(String, u64)>,
    Json(b): Json<Value>,
) -> Json<Value> {
    let id = st.add_note(iid, TOKEN_USER, b["body"].as_str().unwrap_or(""));
    let n = st.notes_of(iid).into_iter().find(|n| n.id == id).unwrap();
    Json(note_json(&n))
}

async fn edit_note(
    State(st): State<GS>,
    AxPath((_p, iid, id)): AxPath<(String, u64, u64)>,
    Json(b): Json<Value>,
) -> Json<Value> {
    st.edit_note(iid, id, b["body"].as_str().unwrap_or(""));
    let n = st.notes_of(iid).into_iter().find(|n| n.id == id).unwrap();
    Json(note_json(&n))
}

async fn label_events(
    State(st): State<GS>,
    AxPath((_p, iid)): AxPath<(String, u64)>,
    Query(q): Q,
) -> Json<Value> {
    if q.get("page").map(String::as_str).unwrap_or("1") != "1" {
        return Json(json!([]));
    }
    let ev = st
        .events
        .lock()
        .unwrap()
        .get(&iid)
        .cloned()
        .unwrap_or_default();
    Json(json!(ev
        .iter()
        .enumerate()
        .map(
            |(n, e)| json!({"id": n + 1, "action": e.action, "label": {"name": e.label},
                             "user": user(&e.user), "created_at": e.created_at})
        )
        .collect::<Vec<_>>()))
}

async fn links(
    State(st): State<GS>,
    AxPath((_p, iid)): AxPath<(String, u64)>,
    Json(b): Json<Value>,
) -> Json<Value> {
    let target: u64 = b["target_issue_iid"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| b["target_issue_iid"].as_u64())
        .unwrap_or_default();
    st.issues
        .lock()
        .unwrap()
        .get_mut(&iid)
        .unwrap()
        .links
        .push(target);
    Json(json!({"source_issue": {"iid": iid}, "target_issue": {"iid": target}}))
}

async fn milestones(State(st): State<GS>, Query(q): Q) -> Json<Value> {
    if q.get("page").map(String::as_str).unwrap_or("1") != "1" {
        return Json(json!([]));
    }
    let m = st.milestones.lock().unwrap();
    Json(json!(m
        .iter()
        .filter(|x| x.state == "active")
        .map(|x| json!({"id": x.id, "iid": x.iid, "title": x.title, "state": x.state, "due_date": null}))
        .collect::<Vec<_>>()))
}

fn blob_id(content: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(content.as_bytes()))[..40].to_string()
}

async fn repo_file(State(st): State<GS>, AxPath((_p, f)): AxPath<(String, String)>) -> Response {
    use base64::Engine;
    let content = st.files.lock().unwrap().get(&f).cloned();
    match content {
        Some(c) => {
            let id = blob_id(&c);
            let mut headers = HeaderMap::new();
            headers.insert("X-Gitlab-Blob-Id", id.parse().unwrap());
            (
                headers,
                Json(json!({"file_path": f, "blob_id": id,
                    "content": base64::engine::general_purpose::STANDARD.encode(c.as_bytes())})),
            )
                .into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "404 File Not Found"})),
        )
            .into_response(),
    }
}

async fn upload(State(st): State<GS>, body: Bytes) -> Json<Value> {
    let text = String::from_utf8_lossy(&body);
    let name = regex::Regex::new(r#"filename="([^"]+)""#)
        .unwrap()
        .captures(&text)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| "file".into());
    st.uploads.lock().unwrap().push((name.clone(), body.len()));
    let url = format!("/uploads/abc{}/{name}", st.uploads.lock().unwrap().len());
    Json(json!({"alt": name, "url": url, "markdown": format!("![{name}]({url})")}))
}

async fn related_mrs(
    State(st): State<GS>,
    AxPath((_p, iid)): AxPath<(String, u64)>,
    Query(q): Q,
) -> Json<Value> {
    if q.get("page").map(String::as_str).unwrap_or("1") != "1" {
        return Json(json!([]));
    }
    let m = st.mrs.lock().unwrap();
    Json(json!(m
        .values()
        .filter(|x| x.issues.contains(&iid))
        .map(mr_json)
        .collect::<Vec<_>>()))
}

async fn list_mrs(State(st): State<GS>, Query(q): Q) -> Json<Value> {
    if q.get("page").map(String::as_str).unwrap_or("1") != "1" {
        return Json(json!([]));
    }
    let state = q.get("state").cloned().unwrap_or_else(|| "opened".into());
    let target = q.get("target_branch").cloned();
    let m = st.mrs.lock().unwrap();
    Json(json!(m
        .values()
        .filter(|x| x.state == state)
        .filter(|x| target.as_ref().is_none_or(|t| *t == x.target))
        .map(mr_json)
        .collect::<Vec<_>>()))
}

async fn get_mr(State(st): State<GS>, AxPath((_p, iid)): AxPath<(String, u64)>) -> Response {
    match st.mrs.lock().unwrap().get(&iid) {
        Some(m) => Json(mr_json(m)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn update_mr(
    State(st): State<GS>,
    AxPath((_p, iid)): AxPath<(String, u64)>,
    Json(b): Json<Value>,
) -> Response {
    let mut m = st.mrs.lock().unwrap();
    let Some(mr) = m.get_mut(&iid) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if b["state_event"] == "close" {
        mr.state = "closed".into();
    }
    Json(mr_json(mr)).into_response()
}

async fn compare(State(st): State<GS>, Query(q): Q) -> Json<Value> {
    let from = q.get("from").cloned().unwrap_or_default();
    let n = st.behind.lock().unwrap().get(&from).copied().unwrap_or(0);
    Json(json!({"commits": (0..n).map(|i| json!({"id": format!("c{i}")})).collect::<Vec<_>>()}))
}

async fn branch(
    State(st): State<GS>,
    method: Method,
    AxPath((_p, b)): AxPath<(String, String)>,
) -> Response {
    let mut set = st.branches.lock().unwrap();
    if !set.contains(&b) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "404 Branch Not Found"})),
        )
            .into_response();
    }
    if method == Method::DELETE {
        set.remove(&b);
        return StatusCode::NO_CONTENT.into_response();
    }
    Json(json!({"name": b})).into_response()
}

async fn graphql(State(st): State<GS>, Json(b): Json<Value>) -> Json<Value> {
    let iid: u64 = b["variables"]["iid"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let m = st.issues.lock().unwrap();
    let children: Vec<Value> = m
        .values()
        .filter(|i| i.parent == Some(iid))
        .map(|i| {
            json!({"iid": i.iid.to_string(), "title": i.title,
                   "state": if i.state == "closed" { "CLOSED" } else { "OPEN" },
                   "webUrl": format!("http://gitlab.local/{PROJECT}/-/work_items/{}", i.iid),
                   "widgets": [{"labels": {"nodes": i.labels.iter().map(|l| json!({"title": l})).collect::<Vec<_>>()}}]})
        })
        .collect();
    Json(json!({"data": {"project": {"workItems": {"nodes": [
        {"widgets": [{}, {"children": {"nodes": children}}]}
    ]}}}}))
}

pub async fn spawn_fake_gitlab(st: GS) -> String {
    let p = "/api/v4/projects/{p}";
    let app = Router::new()
        .route("/api/v4/user", get(current_user))
        .route("/api/v4/users", get(find_users))
        .route("/api/graphql", post(graphql))
        .route(p, get(get_project))
        .route(&format!("{p}/members/all"), get(members))
        .route(&format!("{p}/issues"), get(list_issues).post(create_issue))
        .route(
            &format!("{p}/issues/{{iid}}"),
            get(get_issue).put(update_issue),
        )
        .route(
            &format!("{p}/issues/{{iid}}/notes"),
            get(list_notes).post(create_note),
        )
        .route(&format!("{p}/issues/{{iid}}/notes/{{id}}"), put(edit_note))
        .route(
            &format!("{p}/issues/{{iid}}/resource_label_events"),
            get(label_events),
        )
        .route(&format!("{p}/issues/{{iid}}/links"), post(links))
        .route(
            &format!("{p}/issues/{{iid}}/related_merge_requests"),
            get(related_mrs),
        )
        .route(&format!("{p}/milestones"), get(milestones))
        .route(&format!("{p}/repository/files/{{f}}"), get(repo_file))
        .route(&format!("{p}/repository/compare"), get(compare))
        .route(
            &format!("{p}/repository/branches/{{b}}"),
            get(branch).delete(branch),
        )
        .route(&format!("{p}/uploads"), post(upload))
        .route(&format!("{p}/merge_requests"), get(list_mrs))
        .route(
            &format!("{p}/merge_requests/{{iid}}"),
            get(get_mr).put(update_mr),
        )
        .layer(axum::middleware::from_fn_with_state(
            st.clone(),
            log_and_fail,
        ))
        .with_state(st);
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

// ------------------------------------------------------------- fake LLM

/// Scripted chat-completions server. Each request pops the next reply; a
/// reply is either `{"content": "..."}` or `{"tool_calls": [{"name", "arguments"}]}`.
#[derive(Default)]
pub struct FakeLlm {
    pub replies: Mutex<Vec<Value>>,
    /// Request bodies received.
    pub requests: Mutex<Vec<Value>>,
}

impl FakeLlm {
    pub fn push_text(&self, content: &str) {
        self.replies
            .lock()
            .unwrap()
            .push(json!({"content": content}));
    }

    pub fn push_tool(&self, name: &str, arguments: Value) {
        self.replies
            .lock()
            .unwrap()
            .push(json!({"tool_calls": [{"name": name, "arguments": arguments}]}));
    }

    pub fn last_request(&self) -> Value {
        self.requests
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or(Value::Null)
    }
}

async fn llm_completion(State(llm): State<Arc<FakeLlm>>, Json(b): Json<Value>) -> Json<Value> {
    llm.requests.lock().unwrap().push(b);
    let reply = {
        let mut r = llm.replies.lock().unwrap();
        if r.is_empty() {
            json!({"content": "（没有更多脚本回复）"})
        } else {
            r.remove(0)
        }
    };
    let message = if let Some(calls) = reply.get("tool_calls").and_then(Value::as_array) {
        json!({"role": "assistant", "content": null, "tool_calls": calls.iter().enumerate().map(|(n, c)| json!({
            "id": format!("call_{n}"), "type": "function",
            "function": {"name": c["name"], "arguments": c["arguments"].to_string()}
        })).collect::<Vec<_>>()})
    } else {
        json!({"role": "assistant", "content": reply["content"]})
    };
    Json(json!({"choices": [{"index": 0, "message": message, "finish_reason": "stop"}]}))
}

pub async fn spawn_fake_llm(llm: Arc<FakeLlm>) -> String {
    let app = Router::new()
        .route("/v1/chat/completions", post(llm_completion))
        .with_state(llm);
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}/v1")
}

// ----------------------------------------------------------- test app

/// Notification channel that records what it is asked to send.
#[derive(Default)]
pub struct Notifications(pub Mutex<Vec<web_platform::notification::AlertEvent>>);

impl Notifications {
    pub fn all(&self) -> Vec<web_platform::notification::AlertEvent> {
        self.0.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl web_platform::notification::NotificationChannel for Notifications {
    fn channel_type(&self) -> &str {
        "test"
    }
    fn channel_id(&self) -> &str {
        "test"
    }
    async fn send(
        &self,
        alert: &web_platform::notification::AlertEvent,
    ) -> Result<
        web_platform::notification::NotificationResult,
        web_platform::notification::NotificationError,
    > {
        self.0.lock().unwrap().push(alert.clone());
        Ok(web_platform::notification::NotificationResult {
            channel_id: "test".into(),
            channel_type: "test".into(),
            success: true,
            error_message: None,
            response_time_ms: 0,
            sent_at: chrono::Utc::now(),
        })
    }
    async fn send_test(
        &self,
        _: &str,
        _: &str,
    ) -> Result<
        web_platform::notification::NotificationResult,
        web_platform::notification::NotificationError,
    > {
        unreachable!()
    }
    async fn health_check(&self) -> bool {
        true
    }
}

pub struct ReqApp {
    pub addr: String,
    pub client: Client,
    /// JWT of `admin` (system admin, project owner, token user).
    pub token: String,
    pub repo: SqliteRepository,
    pub state: AppState,
    pub gitlab: GS,
    pub gitlab_url: String,
    pub llm: Arc<FakeLlm>,
    pub project_id: i64,
    pub admin_id: i64,
    pub dir: TempDir,
    pub runtime: Arc<web_platform::services::runtime_state::RuntimeStateCache>,
    pub notifications: Arc<Notifications>,
}

impl ReqApp {
    pub async fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let gitlab = Arc::new(FakeGitLab::default());
        let gitlab_url = spawn_fake_gitlab(gitlab.clone()).await;
        let llm = Arc::new(FakeLlm::default());
        let llm_url = spawn_fake_llm(llm.clone()).await;
        let runtime = Arc::new(web_platform::services::runtime_state::RuntimeStateCache::new());

        let db_path = dir.path().join("test.db");
        let pool = init_pool(db_path.to_str().unwrap());
        let repo = SqliteRepository::new(pool);
        web_platform::repository::SystemConfigRepository::update_system_configs(
            &repo,
            &[(web_platform::sdlc::symphony_issues::KEY_ENABLED, "false")],
        )
        .await
        .unwrap();
        let hash = hash_password("admin123").unwrap();
        let admin = repo
            .create_user("admin", &hash, Some("Administrator"), "admin")
            .await
            .unwrap();
        let tok = crypto::encrypt("owner-gitlab-token", &KEY).unwrap();
        repo.upsert_config(admin.id, Some(&tok), Some(&gitlab_url), None, None, None)
            .await
            .unwrap();

        let workspace_root = dir.path().join("ws");
        let sdlc = web_platform::sdlc::SdlcState::new(
            repo.pool(),
            workspace_root.to_str().unwrap(),
            web_platform::sdlc::agent::AgentManager::new(Default::default(), 2),
            Arc::new(web_platform::sdlc::platform::DefaultPlatformFactory),
        );
        let ai = web_platform::services::ai_service::AiService::new(
            web_platform::services::ai_service::AiServiceConfig {
                base_url: llm_url,
                api_key: "test-key".into(),
                model: "gpt-test".into(),
                model_family: web_platform::services::ai_service::AiModelFamily::Gpt5,
                max_tokens: 2048,
                rate_limit_per_minute: 1000,
                global_rate_limit_per_minute: 1000,
            },
        );
        let notifications = Arc::new(Notifications::default());
        let dispatcher = Arc::new(web_platform::notification::NotificationDispatcher::new());
        dispatcher
            .add_channel(
                notifications.clone(),
                vec!["critical".into(), "warning".into(), "info".into()],
                true,
            )
            .await;
        let (alert_tx, _alert_rx) = tokio::sync::mpsc::channel(1);
        let state = AppState {
            sdlc,
            repo: repo.clone(),
            jwt_secret: "test-jwt-secret-key-at-least-32-characters-long".to_string(),
            encryption_key: KEY,
            token_blacklist: Arc::new(DashMap::new()),
            rate_limiter: Arc::new(RateLimiter::new()),
            process_manager: ProcessManager::new(),
            api_cache: Arc::new(ApiCache::new(10, 3, 10000)),
            ai_service: Some(Arc::new(ai)),
            phase3_rate_limiter: Arc::new(Phase3RateLimiter::new()),
            concurrency_manager: Arc::new(ConcurrencyManager::new(10)),
            symphony_bin: "/usr/bin/false".into(),
            workspace_root: workspace_root.to_string_lossy().to_string(),
            alert_manager: Some(web_platform::AlertManager::new(dispatcher, alert_tx)),
            platform_host_semaphores: Arc::new(PlatformHostSemaphores::new(5)),
            runtime_state: runtime.clone(),
        };
        let app_state = state.clone();
        let app = create_router(state).into_make_service_with_connect_info::<SocketAddr>();
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

        let client = Client::new();
        let token = login(&client, &addr, "admin", "admin123").await;
        let created: Value = client
            .post(format!("{addr}/api/projects"))
            .bearer_auth(&token)
            .json(&json!({"git_url": format!("{gitlab_url}/{PROJECT}")}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(created["success"], true, "{created}");
        let project_id = created["data"]["id"].as_i64().unwrap();

        Self {
            addr,
            client,
            token,
            repo,
            state: app_state,
            gitlab,
            gitlab_url,
            llm,
            project_id,
            admin_id: admin.id,
            dir,
            runtime,
            notifications,
        }
    }

    /// A Symphony user who is a project member (and a GitLab member with
    /// `access_level`); returns their JWT.
    pub async fn member(&self, username: &str, access_level: u64) -> String {
        let hash = hash_password("pw123456").unwrap();
        let u = self
            .repo
            .create_user(username, &hash, Some(username), "user")
            .await
            .unwrap();
        self.repo
            .add_member(self.project_id, u.id, "member", None)
            .await
            .unwrap();
        self.gitlab.add_member(username, access_level);
        login(&self.client, &self.addr, username, "pw123456").await
    }

    pub async fn user_id(&self, username: &str) -> i64 {
        self.repo
            .find_by_username(username)
            .await
            .unwrap()
            .unwrap()
            .id
    }

    pub fn url(&self, p: &str) -> String {
        format!("{}{}", self.addr, p)
    }

    /// `/api/projects/{id}/requirements{rest}`
    pub fn req(&self, rest: &str) -> String {
        format!("/api/projects/{}/requirements{rest}", self.project_id)
    }

    pub async fn call_as(
        &self,
        token: &str,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = self
            .client
            .request(method, self.url(path))
            .bearer_auth(token);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.unwrap();
        let st = StatusCode::from_u16(resp.status().as_u16()).unwrap();
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        (st, v)
    }

    pub async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.call_as(&self.token, reqwest::Method::GET, path, None)
            .await
    }
    pub async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call_as(&self.token, reqwest::Method::POST, path, Some(body))
            .await
    }
    pub async fn put(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call_as(&self.token, reqwest::Method::PUT, path, Some(body))
            .await
    }
    pub async fn post_as(&self, token: &str, path: &str, body: Value) -> (StatusCode, Value) {
        self.call_as(token, reqwest::Method::POST, path, Some(body))
            .await
    }
    pub async fn get_as(&self, token: &str, path: &str) -> (StatusCode, Value) {
        self.call_as(token, reqwest::Method::GET, path, None).await
    }

    /// Internal API call with a bearer token (no JWT).
    pub async fn internal(
        &self,
        method: reqwest::Method,
        path: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = self.client.request(method, self.url(path));
        if let Some(t) = bearer {
            req = req.bearer_auth(t);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.unwrap();
        let st = StatusCode::from_u16(resp.status().as_u16()).unwrap();
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        (st, v)
    }

    pub fn pool(&self) -> web_platform::db::DbPool {
        self.repo.pool()
    }
}

pub async fn login(client: &Client, addr: &str, username: &str, password: &str) -> String {
    let login: Value = client
        .post(format!("{addr}/api/auth/login"))
        .json(&json!({"username": username, "password": password}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    login["data"]["token"]
        .as_str()
        .unwrap_or_else(|| panic!("{login}"))
        .to_string()
}

/// Intent description that passes the required-section check (design §4.4).
pub const INTENT: &str = "## 背景\n理赔人员每天要打电话查询进度。\n\n## 证据\n客服记录：每天 40 通查询电话。\n\n## 目标\n门户上能看到理赔进度。\n\n## 验收标准\n- [ ] 门户详情页显示当前进度\n- [ ] 进度变化后 1 分钟内可见\n\n## 不做的事\n不做移动端。\n\n## 影响面（粗估）\n门户前端（架构文档 §5.2），不涉及对外接口。\n\n## 待 spec 确认的问题\n进度数据从哪个服务取。\n";

pub const SPEC: &str =
    "<!-- symphony:spec -->\n# Spec\n\n## 架构影响\n- [ ] docs/architecture.md §5：新增进度模块\n";

pub const TASKS: &str = "<!-- symphony:tasks -->\n## Task 清单\n1. 后端接口\n2. 前端展示\n";

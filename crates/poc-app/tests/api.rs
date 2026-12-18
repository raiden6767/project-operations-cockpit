use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use chrono::Utc;
use http_body_util::BodyExt;
use poc_adapters::github::{
    BranchInfo, ChangedFile, CheckRunInfo, CommitDetail, CommitInfo, GithubClient, GithubUserInfo,
    IssueInfo, MockGithubClient, PullRequestDetail, PullRequestInfo, RepositoryInfo, ReviewComment,
    ViewerInfo,
};
use poc_adapters::secrets::{CredentialStore, Secret};
use poc_app::server;
use poc_app::state::AppState;
use poc_storage::Storage;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use tower::ServiceExt;

struct Harness {
    app: Router,
    state: Arc<AppState>,
    storage: Arc<Storage>,
    data_dir: tempfile::TempDir,
    cookies: std::sync::Mutex<std::collections::HashMap<String, String>>,
    opener: Arc<RecordingOpener>,
    credential_store: Arc<dyn CredentialStore>,
}

#[derive(Default)]
struct RecordingOpener {
    calls: std::sync::Mutex<Vec<(String, String, Option<String>)>>,
}

impl poc_app::open_workspace::ExternalOpener for RecordingOpener {
    fn open(
        &self,
        target: poc_app::open_workspace::OpenTarget,
        path: &Path,
        editor_command: Option<&str>,
    ) -> Result<(), poc_app::open_workspace::OpenError> {
        self.calls.lock().unwrap().push((
            format!("{target:?}"),
            path.display().to_string(),
            editor_command.map(|command| command.to_string()),
        ));
        Ok(())
    }
}

fn harness() -> Harness {
    harness_with_options(None, true, None)
}

fn harness_unauth() -> Harness {
    harness_with_options(None, false, None)
}

fn harness_with_github(mock: MockGithubClient) -> Harness {
    harness_with_options(Some(Arc::new(mock)), true, None)
}

fn harness_with_options(
    github: Option<Arc<dyn GithubClient>>,
    seed_sessions: bool,
    device_flow: Option<Arc<dyn poc_app::github_connection::GithubDeviceFlow>>,
) -> Harness {
    let github_clients = match github {
        Some(client) => std::collections::HashMap::from([("identity-a".to_string(), client)]),
        None => std::collections::HashMap::new(),
    };
    let active = if github_clients.is_empty() {
        None
    } else {
        Some("identity-a".to_string())
    };
    build_harness(
        github_clients,
        active,
        seed_sessions,
        device_flow,
        Arc::new(poc_adapters::MemoryCredentialStore::new()),
    )
}

fn build_harness(
    github_clients: std::collections::HashMap<String, Arc<dyn GithubClient>>,
    active_github_identity: Option<String>,
    seed_sessions: bool,
    device_flow: Option<Arc<dyn poc_app::github_connection::GithubDeviceFlow>>,
    credential_store: Arc<dyn CredentialStore>,
) -> Harness {
    let data_dir = tempfile::tempdir().unwrap();
    let storage = Arc::new(Storage::open(data_dir.path().join("cockpit.sqlite3")).unwrap());
    storage.migrate().unwrap();
    let mut cookies = std::collections::HashMap::new();
    if seed_sessions {
        for operator in ["operator-a", "operator-b"] {
            let token = format!("test-{operator}-{}", uuid::Uuid::new_v4());
            storage
                .create_session(
                    &poc_app::auth::hash_session_token(&token),
                    operator,
                    Utc::now() + chrono::Duration::days(1),
                )
                .unwrap();
            cookies.insert(operator.to_string(), format!("poc_session={token}"));
        }
    }
    let opener = Arc::new(RecordingOpener::default());
    let state = Arc::new(AppState::new(poc_app::state::AppStateConfig {
        storage: storage.clone(),
        data_dir: data_dir.path().to_path_buf(),
        app_version: "test".to_string(),
        github_clients,
        active_github_identity,
        device_flow,
        credential_store: credential_store.clone(),
        terminals: Arc::new(poc_app::terminal::TerminalManager::new(
            data_dir.path().join("terminals"),
        )),
        opener: opener.clone(),
    }));
    Harness {
        app: server::router(state.clone()),
        state,
        storage,
        data_dir,
        cookies: std::sync::Mutex::new(cookies),
        opener,
        credential_store,
    }
}

async fn raw_call(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    cookie: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    let request = match body {
        Some(body) => {
            builder = builder.header("content-type", "application/json");
            builder
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap()
        }
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()))
    };
    (status, headers, value)
}

async fn call(
    h: &Harness,
    method: Method,
    uri: &str,
    body: Option<Value>,
    operator: &str,
) -> (StatusCode, Value) {
    let cookie = h.cookies.lock().unwrap().get(operator).cloned();
    let (status, _, value) = raw_call(&h.app, method, uri, body, cookie.as_deref()).await;
    (status, value)
}

async fn create_project(h: &Harness, id: &str) -> Value {
    let (status, project) = call(
        h,
        Method::POST,
        "/api/projects",
        Some(json!({ "id": id, "name": format!("Project {id}"), "student_ids": [] })),
        "operator-a",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{project}");
    project
}

fn run_git(path: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
        .output()
        .expect("git must be available");
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_repo(dir: &Path) -> std::path::PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.name", "Operator A"]);
    run_git(&repo, &["config", "user.email", "operator-a@example.test"]);
    std::fs::write(repo.join("README.md"), "# Demo\n").unwrap();
    std::fs::create_dir_all(repo.join(".github").join("workflows")).unwrap();
    std::fs::write(
        repo.join(".github").join("workflows").join("ci.yml"),
        "name: CI\n",
    )
    .unwrap();
    repo
}

#[test]
fn registry_dashboard_and_search_flow() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/students",
            Some(json!({ "id": "student-001", "display_name": "Ada Student" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = call(
            &h,
            Method::POST,
            "/api/projects",
            Some(json!({
                "id": "proj-1",
                "name": "Compiler project",
                "student_ids": ["student-001"],
                "tech_stack": ["Rust"]
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, dashboard) = call(&h, Method::GET, "/api/dashboard", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(dashboard["projects"], 1);
        assert_eq!(dashboard["students"], 1);

        let (_, hits) = call(
            &h,
            Method::GET,
            "/api/search?q=compiler",
            None,
            "operator-a",
        )
        .await;
        assert!(hits
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["entity_type"] == "project"));

        let (status, health) = call(&h, Method::GET, "/api/health", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(health["schema_version"], 15);
        assert_eq!(health["integrity"], "ok");
    });
}

#[test]
fn merged_requirement_cannot_be_verified_without_evidence() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/requirements",
            Some(json!({ "id": "AUTH-001", "title": "Login", "priority": "P0" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/requirements/AUTH-001/transition",
            Some(json!({ "status": "merged" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, error) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/requirements/AUTH-001/transition",
            Some(json!({ "status": "verified" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(error["error"].as_str().unwrap().contains("evidence"));

        let (status, response) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/requirements/AUTH-001/transition",
            Some(json!({
                "status": "verified",
                "evidence": "cargo test auth::login -- 5 passed",
                "method": "test_execution"
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(response["requirement"]["status"], "verified");

        let (_, detail) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/requirements/AUTH-001",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(detail["verifications"].as_array().unwrap().len(), 1);
        assert_eq!(detail["history"].as_array().unwrap().len(), 2);
    });
}

#[test]
fn overlapping_workspaces_are_rejected() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-a").await;
        create_project(&h, "proj-b").await;
        let root = h.data_dir.path().join("workspaces").join("a");
        let nested = root.join("nested");

        let (status, _) = call(
            &h,
            Method::PUT,
            "/api/projects/proj-a/workspace",
            Some(json!({ "local_path": root.display().to_string() })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, error) = call(
            &h,
            Method::PUT,
            "/api/projects/proj-b/workspace",
            Some(json!({ "local_path": nested.display().to_string() })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(error["error"].as_str().unwrap().contains("overlap"));
    });
}

#[test]
fn git_workflow_is_guarded_and_end_to_end() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let work = h.data_dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let repo = init_repo(&work);
        std::fs::write(repo.join("main.rs"), "fn main() {}\n").unwrap();

        let (status, _) = call(&h,
            Method::PUT,
            "/api/projects/proj-1/workspace",
            Some(json!({
                "local_path": repo.display().to_string(),
                "git_identity_name": "Operator A",
                "git_identity_email": "operator-a@example.test"
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, value) = call(&h, Method::GET, "/api/projects/proj-1/git/status", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["repo"]["branch"], "main");
        assert_eq!(value["repo"]["dirty"], true);

        let (status, _) = call(&h, Method::POST, "/api/projects/proj-1/git/stage", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK);

        let (status, committed) = call(&h,
            Method::POST,
            "/api/projects/proj-1/git/commit",
            Some(json!({ "message": "initial commit" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{committed}");
        assert!(!committed["commit"]["sha"].as_str().unwrap().is_empty());

        let (_, value) = call(&h, Method::GET, "/api/projects/proj-1/git/status", None, "operator-a").await;
        assert_eq!(value["repo"]["dirty"], false);

        let (status, _) = call(&h,
            Method::POST,
            "/api/projects/proj-1/git/branch",
            Some(json!({ "name": "feature" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, value) = call(&h, Method::GET, "/api/projects/proj-1/git/status", None, "operator-a").await;
        assert_eq!(value["repo"]["branch"], "feature");

        // A local bare remote plus a matching workspace remote pushes safely.
        let bare = work.join("remote.git");
        let output = std::process::Command::new("git").args(["init", "--bare"]).arg(&bare).output().unwrap();
        assert!(output.status.success());
        run_git(&repo, &["remote", "add", "origin", &bare.display().to_string()]);
        let (status, _) = call(&h,
            Method::PUT,
            "/api/projects/proj-1/workspace",
            Some(json!({ "local_path": repo.display().to_string(), "remote": bare.display().to_string() })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, pushed) = call(&h, Method::POST, "/api/projects/proj-1/git/push", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK, "{pushed}");

        run_git(&repo, &["branch", "--set-upstream-to=origin/feature"]);
        for action in ["fetch", "pull"] {
            let (status, result) = call(
                &h, Method::POST, &format!("/api/projects/proj-1/git/{action}"), None, "operator-a",
            ).await;
            assert_eq!(status, StatusCode::OK, "{result}");
        }

        // Destructive reset requires confirmation.
        std::fs::write(repo.join("main.rs"), "changed\n").unwrap();
        let (status, _) = call(&h,
            Method::POST,
            "/api/projects/proj-1/git/reset",
            Some(json!({ "target": "HEAD", "reason": "discard", "confirm": false })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = call(&h,
            Method::POST,
            "/api/projects/proj-1/git/reset",
            Some(json!({ "target": "HEAD", "reason": "discard experiment", "confirm": true })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, value) = call(&h, Method::GET, "/api/projects/proj-1/git/status", None, "operator-a").await;
        assert_eq!(value["repo"]["dirty"], false);
    });
}

#[test]
fn checks_run_and_generate_attention_and_reports() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let work = h.data_dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let repo = init_repo(&work);
        let (status, _) = call(
            &h,
            Method::PUT,
            "/api/projects/proj-1/workspace",
            Some(json!({
                "local_path": repo.display().to_string(),
                "git_identity_name": "Operator A",
                "git_identity_email": "operator-a@example.test"
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, summary) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/checks/run",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{summary}");
        assert_eq!(summary["runs"], 14);
        assert!(summary["skipped"].as_u64().unwrap() >= 4); // GitHub checks without a client

        let (_, runs) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/checks",
            None,
            "operator-a",
        )
        .await;
        let latest = runs["latest"].as_array().unwrap();
        let readme = latest
            .iter()
            .find(|run| run["check_id"] == "readme-present")
            .unwrap();
        assert_eq!(readme["result"], "pass");

        // Failing registry checks create deduplicated attention items.
        let (_, dashboard) = call(&h, Method::GET, "/api/dashboard", None, "operator-a").await;
        assert!(dashboard["open_actions"].as_u64().unwrap() > 0);
        let (_, attention_before) = call(&h, Method::GET, "/api/actions", None, "operator-a").await;
        let count_before = attention_before.as_array().unwrap().len();
        call(
            &h,
            Method::POST,
            "/api/projects/proj-1/checks/run",
            None,
            "operator-a",
        )
        .await;
        let (_, attention_after) = call(&h, Method::GET, "/api/actions", None, "operator-a").await;
        assert_eq!(attention_after.as_array().unwrap().len(), count_before);

        let (status, report) = call(
            &h,
            Method::GET,
            "/api/reports/project/proj-1",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let report = report.as_str().unwrap();
        assert!(report.contains("# Project report"));
        assert!(report.contains("Submission readiness"));
        assert!(report.contains("[x] Workspace configured"));

        for uri in [
            "/api/reports/requirements.csv",
            "/api/reports/deadlines.csv",
            "/api/reports/activity.csv",
        ] {
            let (status, body) = call(&h, Method::GET, uri, None, "operator-a").await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert!(!body.as_str().unwrap().is_empty(), "{uri}");
        }

        let (_, export) = call(&h, Method::GET, "/api/export", None, "operator-a").await;
        assert!(export["tables"]["check_runs"].as_array().unwrap().len() >= 14);
        assert_eq!(h.storage.schema_version().unwrap(), 15);
    });
}

fn mock_github_client() -> MockGithubClient {
    let now = Utc::now();
    let pull = PullRequestInfo {
        number: 7,
        title: "Fix auth".to_string(),
        body: "Closes AUTH-001".to_string(),
        state: "open".to_string(),
        draft: false,
        author: "student-024".to_string(),
        head_branch: "fix-auth".to_string(),
        base_branch: "main".to_string(),
        updated_at: now,
        html_url: "https://github.com/acme/demo/pull/7".to_string(),
    };
    MockGithubClient {
        repository: Some(RepositoryInfo {
            full_name: "acme/demo".to_string(),
            description: Some("Demo repository".to_string()),
            default_branch: "main".to_string(),
            private: true,
            html_url: "https://github.com/acme/demo".to_string(),
            open_issues: 2,
            pushed_at: Some(now),
        }),
        branches: vec![BranchInfo {
            name: "main".to_string(),
            commit_sha: "abc123".to_string(),
            protected: true,
        }],
        pull_requests: vec![pull.clone()],
        pull_request_details: vec![PullRequestDetail {
            pull,
            body: "Closes AUTH-001".to_string(),
            additions: 10,
            deletions: 2,
            changed_files: vec![ChangedFile {
                filename: "src/auth.rs".to_string(),
                status: "modified".to_string(),
                additions: 10,
                deletions: 2,
                patch: Some("@@ -1 +1 @@".to_string()),
            }],
        }],
        review_comments: vec![ReviewComment {
            id: 11,
            author: "reviewer".to_string(),
            body: "Please add a test".to_string(),
            path: Some("src/auth.rs".to_string()),
            created_at: now,
            html_url: "https://github.com/acme/demo/pull/7#discussion_r11".to_string(),
        }],
        commit_details: vec![CommitDetail {
            commit: CommitInfo {
                sha: "abc123".to_string(),
                message: "Initial commit".to_string(),
                author: "Student".to_string(),
                authored_at: now,
            },
            files: vec![ChangedFile {
                filename: "src/main.rs".to_string(),
                status: "added".to_string(),
                additions: 10,
                deletions: 0,
                patch: Some("@@ -0,0 +1 @@".to_string()),
            }],
            additions: 10,
            deletions: 0,
        }],
        issues: vec![IssueInfo {
            number: 3,
            title: "Login bug".to_string(),
            state: "open".to_string(),
            author: "student-024".to_string(),
            labels: vec!["bug".to_string()],
            updated_at: now,
        }],
        commits: vec![CommitInfo {
            sha: "abc123".to_string(),
            message: "Initial commit".to_string(),
            author: "Student".to_string(),
            authored_at: now,
        }],
        check_runs: vec![CheckRunInfo {
            name: "CI".to_string(),
            status: "completed".to_string(),
            conclusion: Some("success".to_string()),
        }],
        readme: Some("# Demo\n".to_string()),
        viewer: Some(ViewerInfo {
            login: "operator-a".to_string(),
            name: Some("Operator A".to_string()),
            scopes: vec!["repo".to_string(), "read:user".to_string()],
            id: 424242,
            html_url: "https://github.com/operator-a".to_string(),
        }),
        users: vec![GithubUserInfo {
            login: "student-024".to_string(),
            id: 424242,
            html_url: "https://github.com/student-024".to_string(),
            name: Some("Student Twenty Four".to_string()),
        }],
        failure: None,
    }
}

async fn link_repository(h: &Harness, project_id: &str) {
    let (status, body) = call(
        h,
        Method::POST,
        &format!("/api/projects/{project_id}/repositories"),
        Some(json!({ "owner": "acme", "name": "demo", "identity_ref": "identity-a" })),
        "operator-a",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[test]
fn github_views_render_through_the_connected_client() {
    let h = harness_with_github(mock_github_client());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        link_repository(&h, "proj-1").await;

        let (status, overview) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/github",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{overview}");
        assert_eq!(overview["repository"]["full_name"], "acme/demo");
        assert_eq!(overview["readme"], "# Demo\n");
        assert_eq!(overview["branches"].as_array().unwrap().len(), 1);
        assert_eq!(overview["commits"].as_array().unwrap().len(), 1);
        assert_eq!(overview["check_runs"].as_array().unwrap().len(), 1);

        let (status, pulls) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/github/pulls",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(pulls["pull_requests"].as_array().unwrap().len(), 1);

        // Fetched GitHub data becomes searchable (cached incrementally).
        let (_, hits) = call(&h, Method::GET, "/api/search?q=acme", None, "operator-a").await;
        assert!(hits
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["entity_type"] == "github_repository"));
        let (_, hits) = call(&h, Method::GET, "/api/search?q=Fix", None, "operator-a").await;
        assert!(hits
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["entity_type"] == "github_pull"));

        let (status, detail) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/github/pulls/7",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_eq!(detail["detail"]["body"], "Closes AUTH-001");
        assert_eq!(
            detail["detail"]["changed_files"].as_array().unwrap().len(),
            1
        );
        assert_eq!(detail["comments"].as_array().unwrap().len(), 1);

        let (status, commit) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/github/commits/abc123",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{commit}");
        assert_eq!(commit["detail"]["files"].as_array().unwrap().len(), 1);

        let (status, issues) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/github/issues",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(issues["issues"].as_array().unwrap().len(), 1);

        let (status, commits) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/github/commits",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(commits["commits"].as_array().unwrap().len(), 1);
    });
}

#[test]
fn github_views_are_unavailable_without_a_connection() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        link_repository(&h, "proj-1").await;
        let (status, error) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/github",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(error["error"].as_str().unwrap().contains("not connected"));
    });
}

async fn setup_operator(h: &Harness, operator: &str, password: &str) -> String {
    let (status, headers, body) = raw_call(
        &h.app,
        Method::POST,
        "/api/auth/setup",
        Some(json!({
            "operator_id": operator,
            "password": password,
            "confirm_password": password
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let cookie = headers
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    h.cookies
        .lock()
        .unwrap()
        .insert(operator.to_string(), cookie.clone());
    cookie
}

async fn login(h: &Harness, operator: &str, password: &str) -> (StatusCode, Value) {
    let (status, headers, body) = raw_call(
        &h.app,
        Method::POST,
        "/api/auth/login",
        Some(json!({ "operator_id": operator, "password": password })),
        None,
    )
    .await;
    if let Some(cookie) = headers.get("set-cookie") {
        let cookie = cookie
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        h.cookies
            .lock()
            .unwrap()
            .insert(operator.to_string(), cookie);
    }
    (status, body)
}

#[test]
fn unauthenticated_requests_are_rejected_while_health_and_status_are_public() {
    let h = harness_unauth();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, _) = call(&h, Method::GET, "/api/projects", None, "operator-a").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, _) = call(&h, Method::GET, "/api/health", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK);

        let (status, auth) = call(&h, Method::GET, "/api/auth/status", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(auth["authenticated"], false);
        assert_eq!(auth["operators"].as_array().unwrap().len(), 2);
        assert!(auth["operators"]
            .as_array()
            .unwrap()
            .iter()
            .all(|operator| operator["password_set"] == false));
    });
}

#[test]
fn operator_can_setup_login_and_logout() {
    let h = harness_unauth();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/auth/setup",
            Some(json!({
                "operator_id": "operator-a",
                "password": "short",
                "confirm_password": "short"
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        setup_operator(&h, "operator-a", "correct horse battery").await;
        let (status, _) = call(&h, Method::GET, "/api/projects", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK);

        // Sign-in records operator↔device attribution.
        let devices = h.storage.list_operator_devices(Some("operator-a")).unwrap();
        assert_eq!(devices.len(), 1);
        assert!(!devices[0].id.is_empty());

        let (_, auth) = call(&h, Method::GET, "/api/auth/status", None, "operator-a").await;
        assert_eq!(auth["authenticated"], true);
        assert_eq!(auth["operator"]["id"], "operator-a");

        // Setup cannot run twice for the same account.
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/auth/setup",
            Some(json!({
                "operator_id": "operator-a",
                "password": "another long password",
                "confirm_password": "another long password"
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Logout deletes the server-side session; the stale cookie stops working.
        let (status, _) = call(&h, Method::POST, "/api/auth/logout", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(&h, Method::GET, "/api/projects", None, "operator-a").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, _) = login(&h, "operator-a", "wrong password!").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = login(&h, "operator-a", "correct horse battery").await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(&h, Method::GET, "/api/dashboard", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK);
    });
}

#[test]
fn repeated_unknown_operator_logins_do_not_trip_account_throttle() {
    let h = harness_unauth();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        for _ in 0..6 {
            let (status, _) = login(&h, "unknown-operator-flood", "wrong password").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
    });
}

#[test]
fn operators_can_choose_and_update_their_display_names() {
    let h = harness_unauth();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, headers, _) = raw_call(
            &h.app,
            Method::POST,
            "/api/auth/setup",
            Some(json!({
                "operator_id": "operator-a",
                "display_name": "Ada Lovelace",
                "password": "correct horse battery",
                "confirm_password": "correct horse battery"
            })),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let cookie = headers
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        let (status, _, renamed) = raw_call(
            &h.app,
            Method::PUT,
            "/api/auth/profile",
            Some(json!({ "display_name": "Anand Kumar" })),
            Some(&cookie),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(renamed["operator"]["display_name"], "Anand Kumar");

        let (status, _, auth) =
            raw_call(&h.app, Method::GET, "/api/auth/status", None, Some(&cookie)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(auth["operator"]["display_name"], "Anand Kumar");
        assert_eq!(
            h.storage
                .get_operator_account("operator-a")
                .unwrap()
                .unwrap()
                .display_name,
            "Anand Kumar"
        );

        let (status, _, _) = raw_call(
            &h.app,
            Method::PUT,
            "/api/auth/profile",
            Some(json!({ "display_name": "  " })),
            Some(&cookie),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    });
}

#[test]
fn changing_password_invalidates_existing_sessions() {
    let h = harness_unauth();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        setup_operator(&h, "operator-a", "correct horse battery").await;

        let (status, _) = call(
            &h,
            Method::POST,
            "/api/auth/password",
            Some(json!({ "current_password": "wrong", "new_password": "another long password" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, body) = call(
            &h,
            Method::POST,
            "/api/auth/password",
            Some(json!({
                "current_password": "correct horse battery",
                "new_password": "another long password"
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // Every session for the operator was dropped.
        let (status, _) = call(&h, Method::GET, "/api/projects", None, "operator-a").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, _) = login(&h, "operator-a", "correct horse battery").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = login(&h, "operator-a", "another long password").await;
        assert_eq!(status, StatusCode::OK);
    });
}

#[test]
fn http_peer_exchange_is_token_protected_and_acknowledged() {
    use poc_core::actors::Actor;
    use poc_core::events::EventEnvelope;
    use poc_core::ids::{ProjectId, RequirementId};
    use poc_core::requirements::{Priority, Requirement, RequirementStatus};

    async fn peer_exchange(h: &Harness, body: Value, token: Option<&str>) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri("/api/sync/peer")
            .header("content-type", "application/json");
        if let Some(token) = token {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        let request = builder
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let response = h.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let token =
            poc_app::settings_service::generate_peer_accept_token(h.credential_store.as_ref())
                .unwrap();
        create_project(&h, "proj-1").await;

        let (status, _) =
            peer_exchange(&h, json!({ "peer_name": "peer-b", "events": [] }), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, first) = peer_exchange(
            &h,
            json!({ "peer_name": "peer-b", "events": [] }),
            Some(&token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let events = first["events"].as_array().unwrap();
        assert!(!events.is_empty());
        let event_ids: Vec<String> = events
            .iter()
            .map(|event| event["event_id"].as_str().unwrap().to_string())
            .collect();

        let mut requirement = Requirement::new(
            ProjectId::new("proj-1").unwrap(),
            RequirementId::new("SYNC-001").unwrap(),
            "Synchronized requirement",
            Priority::P1,
            1,
            Utc::now(),
        );
        requirement.status = RequirementStatus::Merged;
        let incoming = EventEnvelope::new(
            &Actor::operator_b(),
            "requirement",
            requirement.entity_key(),
            "created",
            json!({ "snapshot": requirement }),
            1,
            Utc::now(),
        )
        .for_project("proj-1");

        let (status, second) = peer_exchange(
            &h,
            json!({
                "peer_name": "peer-b",
                "events": [incoming],
                "ack_event_ids": event_ids
            }),
            Some(&token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(second["outcomes"][0]["outcome"], "applied");
        assert_eq!(h.storage.outbox_stats().unwrap().pending, 0);
        assert!(h
            .storage
            .get_requirement(
                &ProjectId::new("proj-1").unwrap(),
                &RequirementId::new("SYNC-001").unwrap()
            )
            .unwrap()
            .is_some());
    });
}

#[test]
fn peer_sync_acknowledges_outbound_events_and_scopes_pending_acks_to_endpoint() {
    let source = harness();
    let peer = harness();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        create_project(&source, "source-project").await;
        create_project(&peer, "peer-project").await;
        let token =
            poc_app::settings_service::generate_peer_accept_token(peer.credential_store.as_ref())
                .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first_url = format!("http://{}", listener.local_addr().unwrap());
        let first = tokio::spawn(async move { axum::serve(listener, peer.app).await.unwrap() });
        let report =
            poc_app::sync_client::run_http_exchange(&source.storage, &first_url, "source", &token)
                .await
                .unwrap();
        assert!(report.sent > 0 && report.received > 0);
        assert_eq!(source.storage.outbox_stats().unwrap().pending, 0);
        assert!(peer
            .storage
            .get_project(&poc_core::ids::ProjectId::new("source-project").unwrap())
            .unwrap()
            .is_some());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second_url = format!("http://{}", listener.local_addr().unwrap());
        let next = Router::new().route(
            "/api/sync/peer",
            axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
                assert_eq!(body["ack_event_ids"], json!([]));
                axum::Json(json!({"events":[], "outcomes":[]}))
            }),
        );
        let second = tokio::spawn(async move { axum::serve(listener, next).await.unwrap() });
        poc_app::sync_client::run_http_exchange(&source.storage, &second_url, "source", &token)
            .await
            .unwrap();
        assert!(peer.storage.outbox_stats().unwrap().pending > 0);

        let reread =
            poc_app::sync_client::run_http_exchange(&source.storage, &first_url, "source", &token)
                .await
                .unwrap();
        assert!(reread.acknowledged > 0);
        assert_eq!(peer.storage.outbox_stats().unwrap().pending, 0);
        first.abort();
        second.abort();
    });
}

#[test]
fn terminal_sessions_are_project_scoped_and_terminable() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let work = h.data_dir.path().join("terminal-work");
        std::fs::create_dir_all(&work).unwrap();
        let (status, _) = call(
            &h,
            Method::PUT,
            "/api/projects/proj-1/workspace",
            Some(json!({ "local_path": work.display().to_string() })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, session) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/terminal",
            Some(json!({ "label": "test shell" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{session}");
        assert_eq!(session["label"], "test shell");
        assert_eq!(session["project_id"], "proj-1");
        let session_id = session["id"].as_str().unwrap().to_string();

        let (status, sessions) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/terminal",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(sessions.as_array().unwrap().len(), 1);

        let (status, terminated) = call(
            &h,
            Method::DELETE,
            &format!("/api/terminal/{session_id}"),
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{terminated}");

        let (_, sessions) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/terminal",
            None,
            "operator-a",
        )
        .await;
        assert!(sessions.as_array().unwrap().is_empty());
    });
}

#[test]
fn external_workspace_opening_is_guarded_and_recorded() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;

        // No workspace configured yet.
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/open",
            Some(json!({ "target": "editor" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        let work = h.data_dir.path().join("open-work");
        std::fs::create_dir_all(&work).unwrap();
        let (status, _) = call(
            &h,
            Method::PUT,
            "/api/projects/proj-1/workspace",
            Some(json!({ "local_path": work.display().to_string() })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(
            &h,
            Method::PUT,
            "/api/integration-settings",
            Some(json!({ "editor_command": "code" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // The executable cannot be chosen by the request.
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/open",
            Some(json!({ "target": "powershell" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

        let (status, body) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/open",
            Some(json!({ "target": "editor" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let calls = h.opener.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "Editor");
        assert_eq!(calls[0].1, work.display().to_string());
        assert_eq!(calls[0].2.as_deref(), Some("code"));
    });
}

#[test]
fn github_job_queue_refreshes_repository_durably() {
    use poc_core::ids::ProjectId;

    let h = harness_with_github(mock_github_client());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        link_repository(&h, "proj-1").await;

        let (status, job) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/github/refresh",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{job}");
        assert_eq!(job["status"], "pending");
        assert_eq!(job["kind"], "repository_refresh");

        let (status, drained) = call(
            &h,
            Method::POST,
            "/api/github/jobs/drain",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{drained}");
        assert_eq!(drained["processed"], 1);

        let (_, jobs) = call(&h, Method::GET, "/api/github/jobs", None, "operator-a").await;
        assert_eq!(jobs[0]["status"], "done");

        let repositories = h
            .storage
            .list_repositories(&ProjectId::new("proj-1").unwrap())
            .unwrap();
        assert_eq!(repositories[0].default_branch.as_deref(), Some("main"));
        assert_eq!(
            repositories[0].url.as_deref(),
            Some("https://github.com/acme/demo")
        );
    });
}

struct MockDeviceFlow {
    outcomes: std::sync::Mutex<std::collections::VecDeque<poc_adapters::PollOutcome>>,
}

impl MockDeviceFlow {
    fn new(outcomes: Vec<poc_adapters::PollOutcome>) -> Self {
        Self {
            outcomes: std::sync::Mutex::new(outcomes.into_iter().collect()),
        }
    }
}

impl poc_app::github_connection::GithubDeviceFlow for MockDeviceFlow {
    fn request_code(&self) -> Result<poc_adapters::DeviceCode, poc_adapters::GithubError> {
        Ok(poc_adapters::DeviceCode {
            device_code: "dev-code".to_string(),
            user_code: "ABCD-1234".to_string(),
            verification_uri: "https://github.com/login/device".to_string(),
            expires_in: 900,
            interval: 5,
        })
    }

    fn poll(
        &self,
        _device_code: &str,
    ) -> Result<poc_adapters::PollOutcome, poc_adapters::GithubError> {
        Ok(self
            .outcomes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(poc_adapters::PollOutcome::Pending))
    }
}

#[test]
fn github_device_flow_stores_token_and_reinspects_permissions() {
    let device_flow = Arc::new(MockDeviceFlow::new(vec![
        poc_adapters::PollOutcome::Pending,
        poc_adapters::PollOutcome::Authorized {
            token: poc_adapters::Secret::new("gho_test_token"),
            scope: "repo,read:user".to_string(),
        },
    ]));
    let h = harness_with_options(
        Some(Arc::new(mock_github_client())),
        true,
        Some(device_flow),
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, identity) = call(
            &h,
            Method::POST,
            "/api/identities",
            Some(json!({
                "id": "identity-a",
                "operator_id": "operator-a",
                "login": "operator-a",
                "app_kind": "oauth_app",
                "credential_ref": "cred-a"
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{identity}");

        // Live permission re-inspection through the connected client.
        let (status, identity) = call(
            &h,
            Method::POST,
            "/api/identities/identity-a/reinspect",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{identity}");
        assert_eq!(identity["permissions"]["scopes"][0], "repo");
        assert_eq!(identity["permissions"]["login"], "operator-a");

        let (status, started) = call(
            &h,
            Method::POST,
            "/api/github/device/start",
            Some(json!({ "credential_ref": "cred-a" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{started}");
        assert_eq!(started["user_code"], "ABCD-1234");

        let (status, pending) = call(
            &h,
            Method::POST,
            "/api/github/device/poll",
            Some(json!({ "credential_ref": "cred-a" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(pending["status"], "pending");

        let (status, authorized) = call(
            &h,
            Method::POST,
            "/api/github/device/poll",
            Some(json!({ "credential_ref": "cred-a" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{authorized}");
        assert_eq!(authorized["status"], "authorized");

        let secret = h.credential_store.get("github", "cred-a").unwrap().unwrap();
        assert_eq!(secret.expose(), "gho_test_token");

        // The token is never written to project records.
        let export = h.storage.export_json().unwrap().to_string();
        assert!(!export.contains("gho_test_token"));
    });
}

#[test]
fn integration_settings_store_plain_values_and_write_only_secrets() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, settings) = call(
            &h,
            Method::GET,
            "/api/integration-settings",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(settings["github_client_id"], Value::Null);
        assert_eq!(settings["relay_token_set"], false);

        let (status, settings) = call(
            &h,
            Method::PUT,
            "/api/integration-settings",
            Some(json!({
                "github_client_id": "client-123",
                "editor_command": "code",
                "relay_url": "wss://relay.test/relay",
                "peer_sync_url": "http://100.1.2.3:8787",
                "serve_host": "100.1.2.3",
                "serve_port": "8788"
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{settings}");
        assert_eq!(settings["github_client_id"], "client-123");
        assert_eq!(settings["editor_command"], "code");
        assert_eq!(settings["serve_host"], "100.1.2.3");
        assert_eq!(settings["serve_port"], "8788");

        let (status, _) = call(
            &h,
            Method::PUT,
            "/api/integration-settings/secrets",
            Some(json!({ "key": "admin_password", "value": "x" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _) = call(
            &h,
            Method::PUT,
            "/api/integration-settings/secrets",
            Some(json!({ "key": "relay_token", "value": "relay-secret-value" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (_, settings) = call(
            &h,
            Method::GET,
            "/api/integration-settings",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(settings["relay_token_set"], true);
        assert!(!settings.to_string().contains("relay-secret-value"));

        assert!(h
            .credential_store
            .get("poc-settings", "relay_token")
            .unwrap()
            .is_some());
        let export = h.storage.export_json().unwrap().to_string();
        assert!(!export.contains("relay-secret-value"));

        let (status, _) = call(
            &h,
            Method::DELETE,
            "/api/integration-settings/secrets/relay_token",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(h
            .credential_store
            .get("poc-settings", "relay_token")
            .unwrap()
            .is_none());
    });
}

#[test]
fn pasted_identity_token_is_stored_in_the_credential_store() {
    let h = harness_with_github(mock_github_client());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/identities",
            Some(json!({
                "id": "identity-a",
                "operator_id": "operator-a",
                "login": "operator-a",
                "app_kind": "oauth_app",
                "credential_ref": "cred-a"
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, response) = call(
            &h,
            Method::PUT,
            "/api/identities/identity-a/token",
            Some(json!({ "token": "ghp_pasted_token_value" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert!(!response.to_string().contains("ghp_pasted_token_value"));

        let stored = h.credential_store.get("github", "cred-a").unwrap().unwrap();
        assert_eq!(stored.expose(), "ghp_pasted_token_value");
        let export = h.storage.export_json().unwrap().to_string();
        assert!(!export.contains("ghp_pasted_token_value"));

        let activity = h.storage.list_activity(10, None).unwrap();
        assert!(activity
            .iter()
            .any(|event| event.operation == "credential_stored"));
        assert!(!activity
            .iter()
            .any(|event| event.summary.contains("ghp_pasted_token_value")));
    });
}

#[test]
fn workspace_restore_switches_saved_branch_only_when_clean() {
    use poc_core::ids::ProjectId;

    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let work = h.data_dir.path().join("restore-work");
        std::fs::create_dir_all(&work).unwrap();
        let repo = init_repo(&work);
        run_git(&repo, &["add", "-A"]);
        run_git(&repo, &["commit", "-m", "initial"]);
        run_git(&repo, &["checkout", "-b", "feature"]);
        std::fs::write(repo.join("feature.txt"), "feature\n").unwrap();
        run_git(&repo, &["add", "-A"]);
        run_git(&repo, &["commit", "-m", "feature work"]);
        run_git(&repo, &["checkout", "main"]);

        let (status, _) = call(
            &h,
            Method::PUT,
            "/api/projects/proj-1/workspace",
            Some(json!({
                "local_path": repo.display().to_string(),
                "git_identity_name": "Operator A",
                "git_identity_email": "operator-a@example.test",
                "active_branch": "feature"
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, restored) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/workspace/restore",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{restored}");
        assert_eq!(restored["repo"]["branch"], "feature");

        // Uncommitted work is never overwritten by a restore.
        std::fs::write(repo.join("dirty.txt"), "uncommitted\n").unwrap();
        let (status, error) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/workspace/restore",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(error["error"].as_str().unwrap().contains("uncommitted"));
        let workspace = h
            .storage
            .get_workspace(&ProjectId::new("proj-1").unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(workspace.state, poc_core::domain::WorkspaceState::Dirty);
    });
}

#[test]
fn project_access_controls_operator_capabilities() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;

        // Shared registry visibility, but no edit role for the other operator.
        let (status, _) = call(&h, Method::GET, "/api/projects/proj-1", None, "operator-b").await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(
            &h,
            Method::PATCH,
            "/api/projects/proj-1",
            Some(json!({ "name": "Hijacked" })),
            "operator-b",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Owner grants the reviewer role.
        let (status, access) = call(
            &h,
            Method::PUT,
            "/api/projects/proj-1/access/operator-b",
            Some(json!({ "role": "reviewer" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{access}");

        // Reviewer can review (add a handoff note) but cannot administer.
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/notes",
            Some(json!({ "found": "reviewed the repository" })),
            "operator-b",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(
            &h,
            Method::PATCH,
            "/api/projects/proj-1",
            Some(json!({ "name": "Hijacked" })),
            "operator-b",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = call(
            &h,
            Method::PUT,
            "/api/projects/proj-1/access/operator-a",
            Some(json!({ "role": "viewer" })),
            "operator-b",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // The last owner cannot be removed.
        let (status, _) = call(
            &h,
            Method::DELETE,
            "/api/projects/proj-1/access/operator-a",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
    });
}

#[test]
fn sync_run_endpoints_require_configuration() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, error) =
            call(&h, Method::POST, "/api/sync/http/run", None, "operator-a").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(error["error"].as_str().unwrap().contains("Peer sync URL"));

        let (status, error) =
            call(&h, Method::POST, "/api/sync/relay/run", None, "operator-a").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(error["error"].as_str().unwrap().contains("Relay URL"));
    });
}

#[test]
fn prd_parsing_imports_only_selected_requirements() {
    use poc_core::ids::ProjectId;

    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let prd = "# PRD\n\n### 7.1 Dashboard\n\n**Priority: P0**\n\nShows counts.\n\n### 7.2 Queue\n\n**Priority: P1**\n\nShared queue.\n";
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/prd",
            Some(json!({ "content": prd })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, parsed) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/prd/parse",
            Some(json!({})),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{parsed}");
        assert_eq!(parsed["version"], 1);
        let candidates = parsed["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 2);
        let ids: Vec<String> = candidates
            .iter()
            .map(|candidate| candidate["id"].as_str().unwrap().to_string())
            .collect();

        let (status, imported) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/prd/import",
            Some(json!({ "version": 1, "ids": [ids[0]] })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{imported}");
        assert_eq!(imported["imported"], 1);
        let requirements = h
            .storage
            .list_requirements(&ProjectId::new("proj-1").unwrap())
            .unwrap();
        assert_eq!(requirements.len(), 1);
        assert_eq!(requirements[0].id.as_str(), ids[0]);

        // Importing the same candidate again is skipped, not duplicated.
        let (_, imported) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/prd/import",
            Some(json!({ "version": 1, "ids": [ids[0]] })),
            "operator-a",
        )
        .await;
        assert_eq!(imported["imported"], 0);
        assert_eq!(imported["skipped"], 1);
    });
}

fn mock_github_with_readme(readme: &str) -> MockGithubClient {
    let mut mock = mock_github_client();
    mock.readme = Some(readme.to_string());
    mock
}

#[test]
fn github_identity_switching_and_repository_pinning_are_isolated() {
    use std::collections::HashMap;

    let clients: HashMap<String, Arc<dyn GithubClient>> = HashMap::from([
        (
            "identity-a".to_string(),
            Arc::new(mock_github_with_readme("from A")) as Arc<dyn GithubClient>,
        ),
        (
            "identity-b".to_string(),
            Arc::new(mock_github_with_readme("from B")) as Arc<dyn GithubClient>,
        ),
    ]);
    let h = build_harness(
        clients,
        Some("identity-b".to_string()),
        true,
        None,
        Arc::new(poc_adapters::MemoryCredentialStore::new()),
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        for id in ["identity-a", "identity-b"] {
            let (status, body) = call(
                &h,
                Method::POST,
                "/api/identities",
                Some(json!({
                    "id": id,
                    "operator_id": "operator-a",
                    "login": id,
                    "app_kind": "oauth_app",
                    "credential_ref": format!("cred-{id}")
                })),
                "operator-a",
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        let (_, connections) = call(
            &h,
            Method::GET,
            "/api/github/connections",
            None,
            "operator-a",
        )
        .await;
        let active: Vec<&str> = connections
            .as_array()
            .unwrap()
            .iter()
            .filter(|connection| connection["active"] == true)
            .map(|connection| connection["id"].as_str().unwrap())
            .collect();
        assert_eq!(active, vec!["identity-b"]);

        create_project(&h, "proj-1").await;
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/repositories",
            Some(json!({ "owner": "acme", "name": "demo", "identity_ref": "identity-a" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        // The repository-pinned identity wins even though B is active.
        let (_, overview) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/github",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(overview["readme"], "from A");

        create_project(&h, "proj-2").await;
        call(
            &h,
            Method::POST,
            "/api/projects/proj-2/repositories",
            Some(json!({ "owner": "acme", "name": "demo" })),
            "operator-a",
        )
        .await;
        let (_, overview) = call(
            &h,
            Method::GET,
            "/api/projects/proj-2/github",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(overview["readme"], "from B");

        let (status, body) = call(
            &h,
            Method::POST,
            "/api/github/connections/identity-a/activate",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (_, overview) = call(
            &h,
            Method::GET,
            "/api/projects/proj-2/github",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(overview["readme"], "from A");
    });
}

#[test]
fn repository_identity_can_be_pinned_and_unpinned() {
    let h = harness_with_github(mock_github_client());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/identities",
            Some(json!({
                "id": "identity-a",
                "operator_id": "operator-a",
                "login": "operator-a",
                "app_kind": "oauth_app",
                "credential_ref": "cred-a"
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, repo) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/repositories",
            Some(json!({ "owner": "acme", "name": "demo" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{repo}");
        let repo_id = repo["id"].as_str().unwrap();

        let (status, updated) = call(
            &h,
            Method::POST,
            &format!("/api/projects/proj-1/repositories/{repo_id}/identity"),
            Some(json!({ "identity_id": "identity-a" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["identity_ref"], "identity-a");

        let (status, _) = call(
            &h,
            Method::POST,
            &format!("/api/projects/proj-1/repositories/{repo_id}/identity"),
            Some(json!({ "identity_id": "missing" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, updated) = call(
            &h,
            Method::POST,
            &format!("/api/projects/proj-1/repositories/{repo_id}/identity"),
            Some(json!({ "identity_id": null })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert!(updated["identity_ref"].is_null());
    });
}

#[test]
fn bulk_checks_preview_is_read_only_and_execution_reports_progress() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let work = h.data_dir.path().join("bulk-work");
        std::fs::create_dir_all(&work).unwrap();
        let repo = init_repo(&work);
        call(
            &h,
            Method::PUT,
            "/api/projects/proj-1/workspace",
            Some(json!({
                "local_path": repo.display().to_string(),
                "git_identity_name": "Operator A",
                "git_identity_email": "operator-a@example.test"
            })),
            "operator-a",
        )
        .await;

        // Dry run writes nothing.
        let (status, preview) = call(
            &h,
            Method::POST,
            "/api/bulk/checks/preview",
            Some(json!({ "project_ids": ["proj-1"] })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(preview["dry_run"], true);
        assert_eq!(
            preview["projects"][0]["checks"].as_array().unwrap().len(),
            14
        );
        assert_eq!(h.storage.check_run_count().unwrap(), 0);

        let (status, created) = call(
            &h,
            Method::POST,
            "/api/bulk/runs",
            Some(json!({ "project_ids": ["proj-1"] })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let run_id = created["run"]["id"].as_str().unwrap().to_string();

        let (status, executed) = call(
            &h,
            Method::POST,
            &format!("/api/bulk/runs/{run_id}/execute"),
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{executed}");
        assert_eq!(executed["succeeded"], 1);
        assert_eq!(executed["failed"], 0);

        let (_, run) = call(
            &h,
            Method::GET,
            &format!("/api/bulk/runs/{run_id}"),
            None,
            "operator-a",
        )
        .await;
        assert_eq!(run["run"]["status"], "completed");
        assert_eq!(run["progress"]["succeeded"], 1);

        // Completion produces a notification that can be read.
        let (_, count) = call(
            &h,
            Method::GET,
            "/api/notifications/unread-count",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(count["unread"], 1);
        let (_, notifications) =
            call(&h, Method::GET, "/api/notifications", None, "operator-a").await;
        assert_eq!(notifications.as_array().unwrap().len(), 1);
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/notifications/read-all",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, count) = call(
            &h,
            Method::GET,
            "/api/notifications/unread-count",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(count["unread"], 0);
    });
}

#[test]
fn bulk_operations_require_project_edit_access() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        // Operator B has no role on a project created by Operator A.
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/bulk/runs",
            Some(json!({ "project_ids": ["proj-1"] })),
            "operator-b",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    });
}

#[test]
fn mcp_gateway_is_project_scoped_and_wraps_untrusted_content() {
    use poc_core::ids::ProjectId;

    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        create_project(&h, "proj-2").await;
        for project in ["proj-1", "proj-2"] {
            let (status, _) = call(
                &h,
                Method::POST,
                &format!("/api/projects/{project}/requirements"),
                Some(json!({
                    "id": "AUTH-001",
                    "title": format!("Login {project}"),
                    "description": if project == "proj-1" {
                        "token ghp_abcdefghijklmnopqrstuvwxyz0123456789"
                    } else {
                        "other project"
                    },
                    "priority": "P0"
                })),
                "operator-a",
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }

        let session = h
            .storage
            .create_agent_session(
                "test-agent",
                &ProjectId::new("proj-1").unwrap(),
                &poc_app::mcp::read_only_tools(),
            )
            .unwrap();
        let server = poc_app::mcp::McpServer::new(h.state.clone(), session.clone());

        let init = server
            .handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
            .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "project-operations-cockpit");

        let tools = server
            .handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
            .unwrap();
        let names: Vec<&str> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"get_requirement"));
        assert!(!names.contains(&"add_handoff_note"));

        let response = server
            .handle(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "get_requirement", "arguments": { "requirement_id": "AUTH-001" } }
            }))
            .unwrap();
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("Login proj-1"));
        assert!(!text.contains("Login proj-2"));
        assert!(text.contains("UNTRUSTED"));
        assert!(!text.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"));
        assert!(text.contains("[REDACTED]"));

        let calls = h.storage.list_agent_tool_calls(&session.id, 10).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].tool_name, "get_requirement");
        assert_eq!(calls[0].status, poc_storage::ToolCallStatus::Ok);
    });
}

#[test]
fn mcp_mutating_tools_require_operator_approval() {
    use poc_core::ids::ProjectId;

    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let session = h
            .storage
            .create_agent_session(
                "test-agent",
                &ProjectId::new("proj-1").unwrap(),
                &["add_handoff_note".to_string()],
            )
            .unwrap();
        let server = poc_app::mcp::McpServer::new(h.state.clone(), session.clone());
        let request = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "add_handoff_note", "arguments": { "found": "needs a review" } }
        });

        let denied = server.handle(&request).unwrap();
        assert_eq!(denied["result"]["isError"], true);
        assert!(denied["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("approval"));

        let (_, approvals) = call(
            &h,
            Method::GET,
            "/api/agent/approvals?status=pending",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(approvals.as_array().unwrap().len(), 1);
        let approval_id = approvals[0]["id"].as_str().unwrap();
        let (status, _) = call(
            &h,
            Method::POST,
            &format!("/api/agent/approvals/{approval_id}/decision"),
            Some(json!({ "approve": true })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let allowed = server.handle(&request).unwrap();
        assert_eq!(allowed["result"]["isError"], false);
        assert_eq!(
            h.storage
                .list_handoff_notes(&ProjectId::new("proj-1").unwrap(), 10)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            h.storage
                .list_agent_approvals(Some(poc_storage::ApprovalStatus::Consumed), 10)
                .unwrap()
                .len(),
            1
        );

        let (status, detail) = call(
            &h,
            Method::GET,
            &format!("/api/agent/sessions/{}", session.id),
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(detail["calls"].as_array().unwrap().len() >= 2);
    });
}

#[test]
fn expired_operator_sessions_are_rejected() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let token = "expired-session-token";
        h.storage
            .create_session(
                &poc_app::auth::hash_session_token(token),
                "operator-a",
                Utc::now() - chrono::Duration::hours(1),
            )
            .unwrap();
        h.cookies
            .lock()
            .unwrap()
            .insert("operator-a".to_string(), format!("poc_session={token}"));
        let (status, _) = call(&h, Method::GET, "/api/projects", None, "operator-a").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    });
}

#[test]
fn mcp_identity_switch_changes_github_tool_context() {
    use poc_core::ids::ProjectId;
    use std::collections::HashMap;

    let mut account_a = mock_github_client();
    account_a.repository.as_mut().unwrap().description = Some("account A".to_string());
    let mut account_b = mock_github_client();
    account_b.repository.as_mut().unwrap().description = Some("account B".to_string());
    let clients: HashMap<String, Arc<dyn GithubClient>> = HashMap::from([
        (
            "identity-a".to_string(),
            Arc::new(account_a) as Arc<dyn GithubClient>,
        ),
        (
            "identity-b".to_string(),
            Arc::new(account_b) as Arc<dyn GithubClient>,
        ),
    ]);
    let h = build_harness(
        clients,
        Some("identity-b".to_string()),
        true,
        None,
        Arc::new(poc_adapters::MemoryCredentialStore::new()),
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        for id in ["identity-a", "identity-b"] {
            let (status, _) = call(
                &h,
                Method::POST,
                "/api/identities",
                Some(json!({
                    "id": id,
                    "operator_id": "operator-a",
                    "login": id,
                    "app_kind": "oauth_app",
                    "credential_ref": format!("cred-{id}")
                })),
                "operator-a",
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
        create_project(&h, "proj-1").await;
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/repositories",
            Some(json!({ "owner": "acme", "name": "demo" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let session = h
            .storage
            .create_agent_session(
                "test-agent",
                &ProjectId::new("proj-1").unwrap(),
                &[
                    "github_repository_overview".to_string(),
                    "switch_github_identity".to_string(),
                    "list_github_identities".to_string(),
                ],
            )
            .unwrap();
        let server = poc_app::mcp::McpServer::new(h.state.clone(), session);

        let overview = server
            .handle(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "github_repository_overview", "arguments": {} }
            }))
            .unwrap();
        assert!(overview["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("account B"));

        let switch = json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "switch_github_identity", "arguments": { "identity_id": "identity-a" } }
        });
        let pending = server.handle(&switch).unwrap();
        assert_eq!(pending["result"]["isError"], true);

        let approval = h
            .storage
            .list_agent_approvals(Some(poc_storage::ApprovalStatus::Pending), 10)
            .unwrap()
            .remove(0);
        h.storage
            .decide_agent_approval(&approval.id, true, "operator-a")
            .unwrap();

        let allowed = server.handle(&switch).unwrap();
        assert_eq!(allowed["result"]["isError"], false);

        let overview = server
            .handle(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "github_repository_overview", "arguments": {} }
            }))
            .unwrap();
        assert!(overview["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("account A"));

        assert_eq!(
            h.storage
                .get_setting("active_github_identity")
                .unwrap()
                .as_deref(),
            Some("identity-a")
        );
    });
}

#[test]
fn mcp_exposes_operational_read_tools() {
    use poc_core::ids::ProjectId;

    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let work = h.data_dir.path().join("mcp-work");
        std::fs::create_dir_all(&work).unwrap();
        let repo = init_repo(&work);
        run_git(&repo, &["add", "-A"]);
        run_git(&repo, &["commit", "-m", "initial"]);
        let (status, _) = call(
            &h,
            Method::PUT,
            "/api/projects/proj-1/workspace",
            Some(json!({
                "local_path": repo.display().to_string(),
                "git_identity_name": "Operator A",
                "git_identity_email": "operator-a@example.test"
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/checks/run",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let allowed = [
            "list_checks",
            "git_status",
            "git_diff",
            "project_report",
            "search_records",
            "list_milestones",
            "list_repositories",
            "list_terminal_sessions",
        ];
        let session = h
            .storage
            .create_agent_session(
                "test-agent",
                &ProjectId::new("proj-1").unwrap(),
                &allowed
                    .iter()
                    .map(|tool| tool.to_string())
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        let server = poc_app::mcp::McpServer::new(h.state.clone(), session);

        for (tool, arguments) in [
            ("list_checks", json!({})),
            ("git_status", json!({})),
            ("git_diff", json!({})),
            ("project_report", json!({})),
            ("search_records", json!({ "query": "Project" })),
            ("list_milestones", json!({})),
            ("list_repositories", json!({})),
            ("list_terminal_sessions", json!({})),
        ] {
            let response = server
                .handle(&json!({
                    "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": { "name": tool, "arguments": arguments }
                }))
                .unwrap();
            assert_eq!(response["result"]["isError"], false, "{tool}: {response}");
        }
    });
}

#[test]
fn mcp_catalog_exposes_approved_student_repository_creation() {
    let tool = poc_app::mcp::tool_catalog()
        .into_iter()
        .find(|tool| tool.name == "create_student_repository")
        .expect("MCP should expose repository creation for the linked student");
    assert!(tool.requires_approval);
    assert!(tool.input_schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "name"));
}

#[test]
fn mcp_negotiates_protocol_versions_and_handles_batches() {
    use poc_core::ids::ProjectId;

    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let session = h
            .storage
            .create_agent_session("test-agent", &ProjectId::new("proj-1").unwrap(), &[])
            .unwrap();
        let server = poc_app::mcp::McpServer::new(h.state.clone(), session);

        // Modern clients negotiate a supported revision.
        let response = server
            .handle(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": "2025-06-18" }
            }))
            .unwrap();
        assert_eq!(response["result"]["protocolVersion"], "2025-06-18");
        assert!(response["result"]["serverInfo"]["name"].is_string());

        // Unknown revisions fall back to the latest supported one.
        let response = server
            .handle(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": "1999-01-01" }
            }))
            .unwrap();
        assert_eq!(
            response["result"]["protocolVersion"],
            poc_app::mcp::LATEST_PROTOCOL_VERSION
        );

        // Older clients may send JSON-RPC batches.
        let batch = server
            .handle_message(r#"[{"jsonrpc":"2.0","id":2,"method":"ping"},{"jsonrpc":"2.0","id":3,"method":"tools/list"}]"#)
            .unwrap();
        assert_eq!(batch.as_array().unwrap().len(), 2);

        // Notifications produce no response; malformed input is a parse error.
        assert!(server
            .handle_message(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .is_none());
        assert_eq!(
            server.handle_message("not json").unwrap()["error"]["code"],
            -32700
        );
    });
}

#[test]
fn github_refresh_syncs_requirement_traceability_and_review_items() {
    use poc_core::ids::{ProjectId, RequirementId};
    use poc_core::requirements::RequirementStatus;

    let mut mock = mock_github_client();
    mock.commits[0].message = "Implement AUTH-001".to_string();
    let h = harness_with_github(mock);
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/requirements",
            Some(json!({ "id": "AUTH-001", "title": "Login", "priority": "P0" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        link_repository(&h, "proj-1").await;

        let (status, _) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/github/refresh",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, drained) = call(
            &h,
            Method::POST,
            "/api/github/jobs/drain",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{drained}");
        assert_eq!(drained["processed"], 1);

        let project_id = ProjectId::new("proj-1").unwrap();
        let requirement_id = RequirementId::new("AUTH-001").unwrap();
        let links = h
            .storage
            .list_requirement_links(&project_id, &requirement_id)
            .unwrap();
        assert!(links.iter().any(|link| link.link_type == "pr"));
        assert!(links.iter().any(|link| link.link_type == "commit"));
        assert_eq!(links.len(), 2);

        let requirement = h
            .storage
            .get_requirement(&project_id, &requirement_id)
            .unwrap()
            .unwrap();
        assert_eq!(requirement.status, RequirementStatus::LinkedToPr);

        let actions = h
            .storage
            .list_actions(None, Some(&project_id), 100)
            .unwrap();
        assert!(actions
            .iter()
            .any(|action| action.source.starts_with("github:pr_review:")));

        // Idempotent on the next refresh: no duplicate links or review items.
        call(
            &h,
            Method::POST,
            "/api/projects/proj-1/github/refresh",
            None,
            "operator-a",
        )
        .await;
        call(
            &h,
            Method::POST,
            "/api/github/jobs/drain",
            None,
            "operator-a",
        )
        .await;
        let links = h
            .storage
            .list_requirement_links(&project_id, &requirement_id)
            .unwrap();
        assert_eq!(links.len(), 2);
        let actions = h
            .storage
            .list_actions(None, Some(&project_id), 100)
            .unwrap();
        assert_eq!(
            actions
                .iter()
                .filter(|action| action.source.starts_with("github:pr_review:"))
                .count(),
            1
        );
    });
}

#[test]
fn deadline_sweep_opens_and_resolves_milestone_and_stale_items() {
    use poc_core::actors::Actor;
    use poc_core::domain::{Milestone, MilestoneStatus};
    use poc_core::ids::{MilestoneId, ProjectId};

    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let project_id = ProjectId::new("proj-1").unwrap();
        let now = Utc::now();
        let milestone = Milestone {
            id: MilestoneId::new("ms-1").unwrap(),
            project_id: project_id.clone(),
            title: "Parser review".to_string(),
            due_at: Some(now - chrono::Duration::days(2)),
            status: MilestoneStatus::Open,
            created_at: now,
            updated_at: now,
        };
        h.storage.upsert_milestone(&milestone).unwrap();

        let report = poc_app::automation::run_deadline_sweep(&h.storage, now).unwrap();
        assert_eq!(report.overdue_opened, 1);
        let report = poc_app::automation::run_deadline_sweep(&h.storage, now).unwrap();
        assert_eq!(report.overdue_opened, 0);

        let mut done = milestone.clone();
        done.status = MilestoneStatus::Done;
        h.storage.upsert_milestone(&done).unwrap();
        let report = poc_app::automation::run_deadline_sweep(&h.storage, now).unwrap();
        assert_eq!(report.resolved, 1);

        // Neglected active project -> stale item, cleared when touched.
        let mut project = h.storage.get_project(&project_id).unwrap().unwrap();
        project.updated_at = now - chrono::Duration::days(40);
        h.storage
            .upsert_project(&project, &Actor::operator_a())
            .unwrap();
        let report = poc_app::automation::run_deadline_sweep(&h.storage, now).unwrap();
        assert_eq!(report.stale_opened, 1);
        let mut touched = h.storage.get_project(&project_id).unwrap().unwrap();
        touched.updated_at = now;
        h.storage
            .upsert_project(&touched, &Actor::operator_a())
            .unwrap();
        let report = poc_app::automation::run_deadline_sweep(&h.storage, now).unwrap();
        assert_eq!(report.resolved, 1);
    });
}

#[test]
fn prd_version_diff_reports_changed_added_and_removed_requirements() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let v1 = "### 7.1 A\n\n**Priority: P0**\n\nold\n\n### 7.2 B\n\n**Priority: P1**\n\nsame\n";
        let v2 = "### 7.1 A\n\n**Priority: P0**\n\nnew\n\n### 7.3 C\n\n**Priority: P2**\n\nadded\n";
        for content in [v1, v2] {
            let (status, _) = call(
                &h,
                Method::POST,
                "/api/projects/proj-1/prd",
                Some(json!({ "content": content })),
                "operator-a",
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, diff) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/prd/2/diff",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{diff}");
        assert_eq!(diff["from"], 1);
        assert_eq!(diff["to"], 2);
        assert_eq!(diff["diff"]["changed"].as_array().unwrap().len(), 1);
        assert_eq!(diff["diff"]["removed"].as_array().unwrap().len(), 1);
        assert_eq!(diff["diff"]["added"].as_array().unwrap().len(), 1);

        // The first version has no predecessor.
        let (status, _) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/prd/1/diff",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    });
}

#[test]
fn attention_queue_supports_query_syntax_and_saved_filters() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        for (title, severity) in [("High issue", "high"), ("Low issue", "low")] {
            let (status, body) = call(
                &h,
                Method::POST,
                "/api/actions",
                Some(json!({
                    "project_id": "proj-1",
                    "title": title,
                    "source": format!("test:{severity}"),
                    "severity": severity
                })),
                "operator-a",
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }

        let (status, high) = call(
            &h,
            Method::GET,
            "/api/actions?q=severity:high",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(high.as_array().unwrap().len(), 1);
        assert_eq!(high[0]["title"], "High issue");

        let (status, saved) = call(
            &h,
            Method::POST,
            "/api/saved-filters",
            Some(json!({ "name": "High priority", "query": "severity:high" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        let filter_id = saved["id"].as_str().unwrap();
        let (_, filtered) = call(
            &h,
            Method::GET,
            &format!("/api/actions?filter_id={filter_id}"),
            None,
            "operator-a",
        )
        .await;
        assert_eq!(filtered.as_array().unwrap().len(), 1);

        let (_, list) = call(&h, Method::GET, "/api/saved-filters", None, "operator-a").await;
        assert_eq!(list.as_array().unwrap().len(), 1);
        let (status, _) = call(
            &h,
            Method::DELETE,
            &format!("/api/saved-filters/{filter_id}"),
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    });
}

#[test]
fn registry_export_and_dry_run_import_through_api() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let (status, bundle) =
            call(&h, Method::GET, "/api/registry/export", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bundle["format"], "poc-registry-v1");

        let (status, report) = call(
            &h,
            Method::POST,
            "/api/registry/import",
            Some(json!({ "bundle": bundle, "dry_run": true })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["projects"]["skipped"], 1);

        // The dry run created nothing.
        let (_, projects) = call(&h, Method::GET, "/api/projects", None, "operator-a").await;
        assert_eq!(projects.as_array().unwrap().len(), 1);
    });
}

#[test]
fn student_intake_csv_previews_imports_and_rejects_credentials() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        create_project(&h, "proj-1").await;
        let cookie = h.cookies.lock().unwrap()["operator-a"].clone();
        let csv =
            "Student Name,GitHub Username,Project ID,Consent Status\nAda,ada,proj-1,consented\n";
        let preview = h
            .app
            .clone()
            .oneshot(
                Request::post("/api/registry/intake.csv?dry_run=true")
                    .header("cookie", &cookie)
                    .header("content-type", "text/csv")
                    .body(Body::from(csv))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(preview.status(), StatusCode::OK);
        let preview: Value =
            serde_json::from_slice(&preview.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(preview["students_to_create"], 1);
        assert_eq!(preview["project_links_to_create"], 1);
        assert!(h.storage.list_students(false).unwrap().is_empty());

        let imported = h
            .app
            .clone()
            .oneshot(
                Request::post("/api/registry/intake.csv")
                    .header("cookie", &cookie)
                    .header("content-type", "text/csv")
                    .body(Body::from(csv))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(imported.status(), StatusCode::OK);
        let imported: Value =
            serde_json::from_slice(&imported.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(imported["students_created"], 1);
        let students = h.storage.list_students(false).unwrap();
        assert_eq!(students.len(), 1);
        assert_eq!(students[0].intake_status.as_deref(), Some("consented"));
        assert_eq!(students[0].github_username.as_deref(), Some("ada"));
        assert!(students[0].github_account_id.is_none());
        assert_eq!(
            h.storage
                .get_project(&poc_core::ids::ProjectId::new("proj-1").unwrap())
                .unwrap()
                .unwrap()
                .student_ids
                .len(),
            1
        );

        let rejected = h
            .app
            .clone()
            .oneshot(
                Request::post("/api/registry/intake.csv")
                    .header("cookie", &cookie)
                    .header("content-type", "text/csv")
                    .body(Body::from("Name,GitHub Token\nBad,ghp_exampletoken\n"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
        let error: Value =
            serde_json::from_slice(&rejected.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert!(!error.to_string().contains("ghp_exampletoken"));
        assert_eq!(h.storage.list_students(false).unwrap().len(), 1);
    });
}

#[test]
fn configured_sync_falls_back_from_relay_to_peer() {
    assert_sync_falls_back_to_peer(harness());
}

#[test]
fn configured_sync_falls_back_when_relay_credential_is_unavailable() {
    use poc_adapters::error::CredentialError;
    use poc_app::settings_service::{
        BROKER_CREDENTIAL_SERVICE, RELAY_TOKEN, SETTINGS_SECRET_SERVICE,
    };

    #[derive(Default)]
    struct RelayCredentialUnavailable(poc_adapters::MemoryCredentialStore);

    impl CredentialStore for RelayCredentialUnavailable {
        fn set(
            &self,
            service: &str,
            account: &str,
            secret: &Secret,
        ) -> Result<(), CredentialError> {
            self.0.set(service, account, secret)
        }

        fn get(&self, service: &str, account: &str) -> Result<Option<Secret>, CredentialError> {
            if service == BROKER_CREDENTIAL_SERVICE
                || (service == SETTINGS_SECRET_SERVICE && account == RELAY_TOKEN)
            {
                return Err(CredentialError::Store(
                    "relay credential unavailable".into(),
                ));
            }
            self.0.get(service, account)
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), CredentialError> {
            self.0.delete(service, account)
        }
    }

    let h = build_harness(
        Default::default(),
        None,
        true,
        None,
        Arc::new(RelayCredentialUnavailable::default()),
    );
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let (status, settings) = call(
            &h,
            Method::PUT,
            "/api/integration-settings",
            Some(json!({"editor_command": "my-editor", "broker_url": "http://127.0.0.1:12345"})),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{settings}");
        assert_eq!(settings["editor_command"], "my-editor");
        assert_eq!(settings["relay_token_set"], Value::Null);
        assert_eq!(settings["peer_sync_token_set"], false);
        let (status, broker) =
            call(&h, Method::GET, "/api/broker/status", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK, "{broker}");
        assert_eq!(broker["operator_token_set"], Value::Null);
        assert_eq!(broker["reachable"], false);
        assert_eq!(broker["error"], "OS credential store is unavailable");
    });
    assert_sync_falls_back_to_peer(h);
}

fn assert_sync_falls_back_to_peer(h: Harness) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        h.storage
            .set_setting(
                poc_app::settings_service::RELAY_URL,
                "ws://127.0.0.1:1/relay",
            )
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let peer = Router::new().route(
            "/api/sync/peer",
            axum::routing::post(|| async { axum::Json(json!({ "events": [] })) }),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, peer).await.unwrap();
        });
        h.storage
            .set_setting(
                poc_app::settings_service::PEER_SYNC_URL,
                &format!("http://{address}"),
            )
            .unwrap();
        h.credential_store
            .set(
                poc_app::settings_service::SETTINGS_SECRET_SERVICE,
                poc_app::settings_service::PEER_SYNC_TOKEN,
                &Secret::new("peer-token"),
            )
            .unwrap();

        let (status, report) = call(&h, Method::POST, "/api/sync/now", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["transport"], "tailscale_peer");
        assert_eq!(report["fallback_used"], true);
        assert_eq!(report["report"]["sent"], 0);
        let (status, health) =
            call(&h, Method::GET, "/api/provider-health", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK, "{health}");
        assert_eq!(health["providers"]["cloudflare"]["status"], "degraded");
        assert_eq!(health["providers"]["tailscale"]["status"], "ok");
        assert!(health["providers"]["cloudflare"]["last_attempt_at"].is_string());
        assert!(health["providers"]["tailscale"]["last_attempt_at"].is_string());
        assert_eq!(health["providers"]["tailscale"]["live_validated"], false);
        h.storage
            .set_setting(
                poc_app::settings_service::PEER_SYNC_URL,
                "http://100.64.0.5:8787",
            )
            .unwrap();
        let (_, health) = call(&h, Method::GET, "/api/provider-health", None, "operator-a").await;
        assert_eq!(health["providers"]["tailscale"]["status"], "unvalidated");
        assert_eq!(health["providers"]["cloudflare"]["status"], "degraded");
        server.abort();
    });
}

#[test]
fn student_github_identity_is_verified_through_the_api() {
    let h = harness_with_github(mock_github_client());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, student) = call(
            &h,
            Method::POST,
            "/api/students",
            Some(json!({ "id": "student-024", "display_name": "Ada" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{student}");

        let (status, verified) = call(
            &h,
            Method::POST,
            "/api/students/student-024/github",
            Some(json!({ "username": "student-024" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{verified}");
        assert_eq!(verified["candidate"]["id"], 424242);
        assert_eq!(verified["student"]["github_username"], "student-024");
        // A public lookup never establishes the account binding.
        assert!(verified["student"]["github_account_id"].is_null());

        let (status, detail) = call(
            &h,
            Method::GET,
            "/api/students/student-024/github",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(detail["identity"]["account_id"].is_null());
        assert!(detail["history"].as_array().unwrap().is_empty());

        // Re-verifying the same account adds no history noise.
        call(
            &h,
            Method::POST,
            "/api/students/student-024/github",
            Some(json!({ "username": "student-024" })),
            "operator-a",
        )
        .await;
        let (_, detail) = call(
            &h,
            Method::GET,
            "/api/students/student-024/github",
            None,
            "operator-a",
        )
        .await;
        assert!(detail["history"].as_array().unwrap().is_empty());
    });
}

#[test]
fn broker_status_and_token_storage_are_operator_scoped() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, value) = call(&h, Method::GET, "/api/broker/status", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["configured"], false);

        let (status, _) = call(
            &h,
            Method::PUT,
            "/api/broker/token",
            Some(json!({ "token": "broker-token-a" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(h
            .credential_store
            .get("broker", "operator-a")
            .unwrap()
            .is_some());
        assert!(h
            .credential_store
            .get("broker", "operator-b")
            .unwrap()
            .is_none());
        let export = h.storage.export_json().unwrap().to_string();
        assert!(!export.contains("broker-token-a"));

        // Configured but unreachable broker: explicit degraded status, not a panic.
        call(
            &h,
            Method::PUT,
            "/api/integration-settings",
            Some(json!({ "broker_url": "http://127.0.0.1:1" })),
            "operator-a",
        )
        .await;
        let (_, value) = call(&h, Method::GET, "/api/broker/status", None, "operator-a").await;
        assert_eq!(value["configured"], true);
        assert_eq!(value["operator_token_set"], true);
        assert_eq!(value["reachable"], false);
        assert!(value["error"].is_string());
    });
}

#[test]
fn browser_profile_status_and_reset_are_device_scoped() {
    use poc_core::ids::StudentId;

    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/students",
            Some(json!({ "id": "student-024", "display_name": "Ada" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, value) = call(
            &h,
            Method::GET,
            "/api/students/student-024/browser-profile",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["active"], false);
        assert_eq!(value["session_state"], "unknown");
        assert_eq!(value["directory_exists"], false);
        let device_id = value["device_id"].as_str().unwrap().to_string();

        // Simulate an existing local profile on this device.
        let student_id = StudentId::new("student-024").unwrap();
        let directory = h
            .data_dir
            .path()
            .join("browser-profiles")
            .join(format!("{device_id}-student-024"));
        std::fs::create_dir_all(&directory).unwrap();
        h.storage
            .upsert_browser_profile(
                &student_id,
                Some("424242"),
                &device_id,
                &format!("{device_id}-student-024"),
                "closed",
            )
            .unwrap();

        let (_, value) = call(
            &h,
            Method::GET,
            "/api/students/student-024/browser-profile",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(value["directory_exists"], true);
        assert_eq!(value["profile"]["status"], "closed");

        let (status, _) = call(
            &h,
            Method::POST,
            "/api/students/student-024/browser-profile/reset",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(!directory.exists());
        let (_, value) = call(
            &h,
            Method::GET,
            "/api/students/student-024/browser-profile",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(value["profile"]["status"], "signed_out");
    });
}

#[test]
fn browser_session_confirmation_is_operator_attributed_and_cleared_on_reset() {
    use poc_core::ids::StudentId;

    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/students",
            Some(json!({ "id": "student-025", "display_name": "Grace" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = call(
            &h,
            Method::POST,
            "/api/students/student-025/browser-profile/session",
            Some(json!({ "state": "signed_in" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (_, value) = call(
            &h,
            Method::GET,
            "/api/students/student-025/browser-profile",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(value["session_state"], "unknown");
        assert_eq!(value["operator_confirmed_state"], "signed_in");
        assert_eq!(value["profile"]["session_confirmed_by"], "operator-a");
        let pending = h.storage.pending_events(20).unwrap();
        let event = pending
            .iter()
            .find(|item| {
                item.envelope.entity_type == "browser_profile"
                    && item.envelope.operation == "session_confirmed"
            })
            .expect("browser profile metadata event should be queued");
        assert_eq!(event.envelope.entity_id, "student-025");
        assert!(event.envelope.device_id.is_some());
        assert_eq!(
            event.envelope.payload["snapshot"]["confirmed_session_state"],
            "signed_in"
        );
        assert!(event.envelope.payload["snapshot"].get("cookies").is_none());
        assert!(event.envelope.payload["snapshot"].get("token").is_none());

        let (status, _) = call(
            &h,
            Method::POST,
            "/api/students/student-025/browser-profile/session",
            Some(json!({ "state": "invalid" })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _) = call(
            &h,
            Method::POST,
            "/api/students/student-025/browser-profile/reset",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, value) = call(
            &h,
            Method::GET,
            "/api/students/student-025/browser-profile",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(value["operator_confirmed_state"], "unknown");
        let student_id = StudentId::new("student-025").unwrap();
        let device_id = value["device_id"].as_str().unwrap();
        let profile = h
            .storage
            .browser_profile(&student_id, device_id)
            .unwrap()
            .unwrap();
        assert!(profile.session_confirmed_at.is_none());
    });
}

#[test]
fn provider_health_reports_each_provider_independently() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (status, value) =
            call(&h, Method::GET, "/api/provider-health", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["providers"]["local_db"]["status"], "ok");
        assert_eq!(value["providers"]["broker"]["status"], "not_configured");
        assert_eq!(value["providers"]["github"]["status"], "not_configured");
        assert_eq!(value["providers"]["tailscale"]["status"], "not_configured");
        assert_eq!(value["providers"]["cloudflare"]["status"], "not_configured");

        let (status, _) = call(
            &h,
            Method::PUT,
            "/api/integration-settings",
            Some(json!({
                "broker_url": "http://127.0.0.1:1",
                "relay_url": "wss://relay.example/rivet",
                "peer_sync_url": "http://100.64.0.1:8787"
            })),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, value) = call(&h, Method::GET, "/api/provider-health", None, "operator-a").await;
        assert_eq!(value["providers"]["local_db"]["status"], "ok");
        assert_eq!(value["providers"]["broker"]["status"], "degraded");
        // A configured relay/tailnet is never claimed as live-validated.
        assert_eq!(value["providers"]["cloudflare"]["status"], "unvalidated");
        assert_eq!(value["providers"]["cloudflare"]["live_validated"], false);
        assert_eq!(value["providers"]["tailscale"]["status"], "unvalidated");
        assert_eq!(value["providers"]["tailscale"]["live_validated"], false);
    });
}

#[test]
fn activity_events_carry_device_attribution_without_a_schema_change() {
    use poc_core::activity::ActivityEvent;

    let h = harness();
    h.storage
        .set_setting("device_id", "device-attributed")
        .unwrap();
    let event = ActivityEvent::new(
        poc_core::actors::Actor::operator_a(),
        "test",
        "entity-1",
        "created",
        "test activity",
        Utc::now(),
    );
    h.storage.record_activity_event(&event).unwrap();
    let recorded = h.storage.list_activity(10, None).unwrap();
    let found = recorded
        .iter()
        .find(|item| item.id == event.id)
        .expect("recorded activity event");
    assert_eq!(found.payload["device_id"], "device-attributed");
}

#[test]
fn student_github_views_and_push_use_broker_and_local_status_survives_outage() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use poc_app::settings_service::{BROKER_CREDENTIAL_SERVICE, BROKER_URL};
    use poc_core::actors::Actor;
    use poc_core::domain::{RepositoryLink, Student};
    use poc_core::ids::{ProjectId, RepositoryId, StudentId};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let h = harness();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        create_project(&h, "proj-1").await;
        let project_id = ProjectId::new("proj-1").unwrap();
        let actor = Actor::automation("test");
        let student_id = StudentId::new("student-1").unwrap();
        let mut student = Student::new(student_id.clone(), "Student", Utc::now());
        student.github_username = Some("learner".into());
        student.github_account_id = Some("17".into());
        h.storage.upsert_student(&student, &actor).unwrap();
        let mut project = h.storage.get_project(&project_id).unwrap().unwrap();
        project.student_ids.push(student_id);
        h.storage.upsert_project(&project, &actor).unwrap();
        h.storage
            .upsert_repository(
                &RepositoryLink::new(
                    RepositoryId::generate(),
                    project_id,
                    "learner",
                    "repo",
                    Utc::now(),
                ),
                &actor,
            )
            .unwrap();

        let repo = init_repo(h.data_dir.path());
        run_git(
            &repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=test@example.test",
                "commit",
                "--allow-empty",
                "-m",
                "fixture",
            ],
        );
        let remote = "https://github.com/learner/repo.git";
        run_git(&repo, &["remote", "add", "origin", remote]);
        let (status, body) = call(
            &h,
            Method::PUT,
            "/api/projects/proj-1/workspace",
            Some(json!({"local_path": repo, "remote": remote})),
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let bare = h.data_dir.path().join("broker-fixture.git");
        run_git(&repo, &["clone", "--bare", ".", bare.to_str().unwrap()]);
        run_git(&bare, &["update-server-info"]);
        let serve_clone = Arc::new(AtomicBool::new(false));
        let clone_enabled = serve_clone.clone();
        let archive = bare.clone();

        let lease = "lease-00000000000000000000000000000001";
        let read_lease = "lease-00000000000000000000000000000002";
        let received = Arc::new(AtomicBool::new(false));
        let git_received = received.clone();
        let fetched = Arc::new(AtomicBool::new(false));
        let fetch_received = fetched.clone();
        let read_count = Arc::new(AtomicUsize::new(0));
        let lease_read_count = read_count.clone();
        let mock =
            Router::new()
                .route(
                    "/v2/students/student-1/git-lease",
                    axum::routing::post(
                        move |headers: axum::http::HeaderMap,
                              axum::Json(body): axum::Json<Value>| {
                            let lease_read_count = lease_read_count.clone();
                            async move {
                            assert_eq!(headers["authorization"], "Bearer operator-fixture");
                            assert_eq!(body["project_id"], "proj-1");
                            assert_eq!(body["owner_account_id"], "17");
                            let issued = if body["write"] == true {
                                lease
                            } else {
                                lease_read_count.fetch_add(1, Ordering::SeqCst);
                                read_lease
                            };
                            axum::Json(json!({"lease_id": issued}))
                            }
                        },
                    ),
                )
                .route("/v2/github/repos/learner/repo", axum::routing::get(
                    move |headers: axum::http::HeaderMap| async move {
                        assert_eq!(headers["authorization"], format!("Bearer {read_lease}").as_str());
                        axum::Json(json!({"full_name":"learner/repo","default_branch":"main","html_url":"https://github.com/learner/repo"}))
                    },
                ))
                .route("/v2/github/repos/learner/repo/:collection", axum::routing::get(
                    move |headers: axum::http::HeaderMap, axum::extract::Path(collection): axum::extract::Path<String>| async move {
                        assert!(matches!(collection.as_str(), "issues" | "pulls" | "commits"));
                        assert_eq!(headers["authorization"], format!("Bearer {read_lease}").as_str());
                        axum::Json(json!([]))
                    },
                ))
                .route(
                    "/v2/git/learner/repo.git/info/refs",
                    axum::routing::get(move |headers: axum::http::HeaderMap, axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>| {
                        let git_received = git_received.clone();
                        let fetch_received = fetch_received.clone();
                        let serve_clone = clone_enabled.clone();
                        let refs = bare.join("info/refs");
                        async move {
                            let (expected, flag) = match query["service"].as_str() {
                                "git-receive-pack" => (lease, git_received),
                                "git-upload-pack" => (read_lease, fetch_received),
                                other => panic!("Unexpected Git service {other}"),
                            };
                            assert_eq!(
                                headers["authorization"],
                                format!("Basic {}", STANDARD.encode(format!("rivet:{expected}"))).as_str()
                            );
                            flag.store(true, Ordering::SeqCst);
                            if serve_clone.load(Ordering::SeqCst) {
                                (StatusCode::OK, std::fs::read(refs).unwrap())
                            } else {
                                (StatusCode::FORBIDDEN, Vec::new())
                            }
                        }
                    }),
                )
                .route("/v2/git/learner/repo.git/*file", axum::routing::get(
                    move |headers: axum::http::HeaderMap, axum::extract::Path(file): axum::extract::Path<String>| {
                        let archive = archive.clone();
                        async move {
                            assert_eq!(headers["authorization"], format!("Basic {}", STANDARD.encode(format!("rivet:{read_lease}"))).as_str());
                            assert!(file == "HEAD" || file.starts_with("objects/"));
                            assert!(file.split('/').all(|part| !matches!(part, "." | "..")));
                            match std::fs::read(archive.join(file)) {
                                Ok(bytes) => (StatusCode::OK, bytes),
                                Err(_) => (StatusCode::NOT_FOUND, Vec::new()),
                            }
                        }
                    },
                ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        h.storage
            .set_setting(BROKER_URL, &format!("http://{address}"))
            .unwrap();
        h.credential_store
            .set(
                BROKER_CREDENTIAL_SERVICE,
                "operator-a",
                &Secret::new("operator-fixture"),
            )
            .unwrap();

        let (status, result) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/github/issues",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["issues"], json!([]));
        assert!(!result.to_string().contains(read_lease));

        let (status, job) = call(&h, Method::POST, "/api/projects/proj-1/github/refresh", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK, "{job}");
        let (status, result) = call(&h, Method::POST, "/api/github/jobs/drain", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK, "{result}");
        let job = h.storage.get_github_job(job["id"].as_str().unwrap()).unwrap().unwrap();
        assert_eq!(job.status, poc_storage::GithubJobStatus::Done, "{job:?}");

        let before = read_count.load(Ordering::SeqCst);
        let (status, result) = call(&h, Method::POST, "/api/checks/run-all", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["projects"], 1);
        assert_eq!(read_count.load(Ordering::SeqCst), before + 1);

        let (status, run) = call(&h, Method::POST, "/api/bulk/runs", Some(json!({"project_ids":["proj-1"]})), "operator-a").await;
        assert_eq!(status, StatusCode::OK, "{run}");
        let run_id = run["run"]["id"].as_str().unwrap();
        let (status, result) = call(&h, Method::POST, &format!("/api/bulk/runs/{run_id}/execute"), None, "operator-b").await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["succeeded"], 1);
        assert_eq!(read_count.load(Ordering::SeqCst), before + 2);

        let (status, error) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/git/push",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert!(received.load(Ordering::SeqCst));
        assert!(!error.to_string().contains(lease));
        assert_eq!(run_git(&repo, &["remote", "get-url", "origin"]), remote);

        for action in ["fetch", "pull"] {
            fetched.store(false, Ordering::SeqCst);
            let (status, error) = call(
                &h, Method::POST, &format!("/api/projects/proj-1/git/{action}"), None, "operator-a",
            ).await;
            assert_eq!(status, StatusCode::CONFLICT, "{error}");
            assert!(fetched.load(Ordering::SeqCst), "{action}");
            assert!(!error.to_string().contains(read_lease));
        }

        let checkout = h.data_dir.path().join("cloned-workspace");
        let (status, body) = call(&h, Method::PUT, "/api/projects/proj-1/workspace",
            Some(json!({"local_path": checkout, "remote": remote})), "operator-a").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let clone_route = "/api/projects/proj-1/git/clone";
        let (status, body) = call(&h, Method::POST, clone_route, None, "operator-a").await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(!checkout.exists());
        assert!(!std::fs::read_dir(h.data_dir.path()).unwrap().any(|entry|
            entry.unwrap().file_name().to_string_lossy().starts_with(".rivet-clone-")
        ));

        serve_clone.store(true, Ordering::SeqCst);
        let (status, body) = call(&h, Method::POST, clone_route, None, "operator-a").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(run_git(&checkout, &["remote", "get-url", "origin"]), remote);
        assert_eq!(run_git(&checkout, &["rev-parse", "HEAD"]), run_git(&repo, &["rev-parse", "HEAD"]));
        assert!(!std::fs::read_to_string(checkout.join(".git/config")).unwrap().contains(read_lease));
        let (status, body) = call(&h, Method::POST, clone_route, None, "operator-a").await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");

        server.abort();
        let _ = server.await;
        let (status, _) = call(
            &h,
            Method::POST,
            "/api/projects/proj-1/git/push",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        let (status, _) = call(
            &h,
            Method::GET,
            "/api/projects/proj-1/git/status",
            None,
            "operator-a",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    });
}

#[test]
fn dashboard_warns_until_a_backup_is_recorded() {
    let h = harness();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let (_, dashboard) = call(&h, Method::GET, "/api/dashboard", None, "operator-a").await;
        assert_eq!(dashboard["backup"]["stale"], true);
        assert!(dashboard["backup"]["last_backup_at"].is_null());

        let (status, _) = call(&h, Method::POST, "/api/backup", None, "operator-a").await;
        assert_eq!(status, StatusCode::OK);

        let (_, dashboard) = call(&h, Method::GET, "/api/dashboard", None, "operator-a").await;
        assert_eq!(dashboard["backup"]["stale"], false);
        assert!(dashboard["backup"]["last_backup_at"].is_string());
    });
}

#[test]
fn backup_scheduler_writes_prefixed_backup_prunes_to_retention_and_records_time() {
    let h = harness();
    let dir = h.state.data_dir.join("backups");
    std::fs::create_dir_all(&dir).unwrap();
    // 15 older scheduled backups plus one manual backup that must never be pruned.
    for day in 1..=15 {
        std::fs::write(
            dir.join(format!("auto-backup-202001{day:02}-000000.sqlite3")),
            b"x",
        )
        .unwrap();
    }
    std::fs::write(dir.join("manual-20200101-000000.sqlite3"), b"x").unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        assert!(h.storage.get_setting("last_backup_at").unwrap().is_none());
        poc_app::automation::spawn_backup_scheduler(
            h.state.clone(),
            std::time::Duration::from_millis(50),
        );
        for _ in 0..100 {
            if h.storage.get_setting("last_backup_at").unwrap().is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });

    assert!(h.storage.get_setting("last_backup_at").unwrap().is_some());
    let names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let auto = names
        .iter()
        .filter(|n| n.starts_with("auto-backup-"))
        .count();
    assert_eq!(auto, 14, "pruned to the retention limit: {names:?}");
    assert!(names.contains(&"manual-20200101-000000.sqlite3".to_string()));
    assert!(!names.contains(&"auto-backup-20200101-000000.sqlite3".to_string()));
}

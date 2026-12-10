use crate::error::{ApiError, ApiResult};
use crate::state::{AppState, CurrentOperator};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::routing::{delete, get, patch, post, put};
use axum::{Extension, Json, Router};
use chrono::{DateTime, Utc};
use poc_adapters::workspace::{validate_bindings, WorkspaceBinding};
use poc_core::actions::{ActionFilter, ActionItem, ActionStatus, Severity};
use poc_core::activity::ActivityEvent;
use poc_core::actors::Actor;
use poc_core::domain::{
    HandoffNote, Milestone, MilestoneStatus, Project, ProjectStatus, RepositoryLink, Student,
    Workspace, WorkspaceState,
};
use poc_core::events::EventEnvelope;
use poc_core::ids::{
    ActionItemId, MilestoneId, NoteId, ProjectId, RepositoryId, RequirementId, StudentId,
    VerificationId,
};
use poc_core::permissions::{ProjectCapability, ProjectRole};
use poc_core::requirements::{
    Priority, Requirement, RequirementStatus, VerificationMethod, VerificationRecord,
};
use poc_storage::{GithubIdentity, ImportMode, RegistryBundle, Storage};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/auth/password", post(crate::auth::change_password))
        .route("/auth/profile", put(crate::auth::update_profile))
        .route("/dashboard", get(dashboard))
        .route("/students", get(list_students).post(create_student))
        .route("/students/:id", get(get_student).patch(patch_student))
        .route(
            "/students/:id/github",
            get(get_student_github).post(verify_student_github),
        )
        .route(
            "/students/:id/github/authorize/start",
            post(crate::broker_api::start_student_authorization),
        )
        .route(
            "/students/:id/github/authorize/poll",
            post(crate::broker_api::poll_student_authorization),
        )
        .route(
            "/students/:id/github/authorization",
            get(crate::broker_api::student_authorization),
        )
        .route(
            "/students/:id/github/revoke",
            post(crate::broker_api::revoke_student_authorization),
        )
        .route(
            "/students/:id/browser-profile",
            get(crate::browser_api::browser_profile_status),
        )
        .route(
            "/students/:id/browser-profile/open",
            post(crate::browser_api::open_browser),
        )
        .route(
            "/students/:id/browser-profile/reset",
            post(crate::browser_api::reset_browser_profile),
        )
        .route(
            "/students/:id/browser-profile/session",
            post(crate::browser_api::confirm_browser_session),
        )
        .route("/broker/status", get(crate::broker_api::broker_status))
        .route(
            "/provider-health",
            get(crate::provider_health::provider_health),
        )
        .route(
            "/broker/token",
            put(crate::broker_api::set_broker_token).delete(crate::broker_api::delete_broker_token),
        )
        .route("/projects", get(list_projects).post(create_project))
        .route("/projects/:id", get(project_detail).patch(patch_project))
        .route("/projects/:id/access", get(get_project_access))
        .route(
            "/projects/:id/access/:operator_id",
            put(grant_project_access).delete(revoke_project_access),
        )
        .route(
            "/projects/:id/requirements",
            get(list_requirements).post(create_requirement),
        )
        .route("/projects/:id/requirements/:req", get(requirement_detail))
        .route(
            "/projects/:id/requirements/:req/transition",
            post(transition_requirement),
        )
        .route(
            "/projects/:id/requirements/:req/links",
            post(add_requirement_link),
        )
        .route("/projects/:id/prd", get(list_prd_versions).post(import_prd))
        .route("/projects/:id/prd/parse", post(parse_prd_requirements))
        .route("/projects/:id/prd/import", post(import_parsed_requirements))
        .route("/projects/:id/prd/:version/diff", get(diff_prd_version))
        .route("/projects/:id/notes", get(list_notes).post(add_note))
        .route(
            "/projects/:id/repositories",
            get(list_repositories).post(link_repository),
        )
        .route(
            "/projects/:id/repositories/:repo_id/identity",
            post(set_repository_identity),
        )
        .route(
            "/projects/:id/milestones",
            get(list_milestones).post(create_milestone),
        )
        .route(
            "/projects/:id/workspace",
            get(get_workspace).put(put_workspace),
        )
        .route("/projects/:id/activity", get(project_activity))
        .route(
            "/projects/:id/terminal",
            get(crate::terminal_api::list_sessions).post(crate::terminal_api::create_session),
        )
        .route(
            "/terminal/:session_id",
            delete(crate::terminal_api::terminate_session),
        )
        .route(
            "/terminal/:session_id/resize",
            post(crate::terminal_api::resize_session),
        )
        .route(
            "/terminal/:session_id/ws",
            get(crate::terminal_api::terminal_ws),
        )
        .route("/projects/:id/git/status", get(crate::git_ops::git_status))
        .route(
            "/projects/:id/git/branches",
            get(crate::git_ops::git_branches),
        )
        .route("/projects/:id/git/diff", get(crate::git_ops::git_diff))
        .route(
            "/projects/:id/workspace/restore",
            post(crate::git_ops::restore_workspace),
        )
        .route(
            "/projects/:id/git/checkout",
            post(crate::git_ops::git_checkout),
        )
        .route(
            "/projects/:id/git/branch",
            post(crate::git_ops::git_create_branch),
        )
        .route("/projects/:id/git/stage", post(crate::git_ops::git_stage))
        .route("/projects/:id/git/commit", post(crate::git_ops::git_commit))
        .route("/projects/:id/git/clone", post(crate::git_ops::git_clone))
        .route("/projects/:id/git/fetch", post(crate::git_ops::git_fetch))
        .route("/projects/:id/git/pull", post(crate::git_ops::git_pull))
        .route("/projects/:id/git/push", post(crate::git_ops::git_push))
        .route("/projects/:id/git/reset", post(crate::git_ops::git_reset))
        .route(
            "/projects/:id/git/force-push",
            post(crate::git_ops::git_force_push),
        )
        .route(
            "/projects/:id/github",
            get(crate::github_api::repository_overview),
        )
        .route(
            "/projects/:id/github/pulls",
            get(crate::github_api::pull_requests),
        )
        .route(
            "/projects/:id/github/pulls/:number",
            get(crate::github_api::pull_request_detail),
        )
        .route(
            "/projects/:id/github/issues",
            get(crate::github_api::issues),
        )
        .route(
            "/projects/:id/github/commits",
            get(crate::github_api::commits),
        )
        .route(
            "/projects/:id/github/commits/:sha",
            get(crate::github_api::commit_detail),
        )
        .route(
            "/projects/:id/github/refresh",
            post(crate::github_api::queue_refresh),
        )
        .route("/github/jobs", get(crate::github_api::list_jobs))
        .route(
            "/github/connections",
            get(crate::github_api::github_connections),
        )
        .route(
            "/github/connections/reload",
            post(crate::github_api::reload_github_connections),
        )
        .route(
            "/github/connections/:id/activate",
            post(crate::github_api::activate_github_connection),
        )
        .route("/github/jobs/drain", post(crate::github_api::drain_jobs))
        .route(
            "/github/jobs/:id/cancel",
            post(crate::github_api::cancel_job),
        )
        .route(
            "/github/device/start",
            post(crate::github_api::device_start),
        )
        .route("/github/device/poll", post(crate::github_api::device_poll))
        .route(
            "/identities/:id/reinspect",
            post(crate::github_api::reinspect_identity),
        )
        .route(
            "/projects/:id/open",
            post(crate::open_workspace::open_workspace),
        )
        .route("/checks", get(list_checks))
        .route("/checks/run-all", post(run_all_checks))
        .route("/projects/:id/checks", get(list_project_checks))
        .route("/projects/:id/checks/run", post(run_project_checks))
        .route(
            "/bulk/checks/preview",
            post(crate::bulk_api::preview_checks),
        )
        .route(
            "/bulk/runs",
            get(crate::bulk_api::list_runs).post(crate::bulk_api::create_run),
        )
        .route("/bulk/runs/:id", get(crate::bulk_api::get_run))
        .route("/bulk/runs/:id/execute", post(crate::bulk_api::execute_run))
        .route("/bulk/runs/:id/cancel", post(crate::bulk_api::cancel_run))
        .route("/bulk/runs/:id/retry", post(crate::bulk_api::retry_run))
        .route(
            "/notifications",
            get(crate::notifications_api::list_notifications),
        )
        .route(
            "/notifications/unread-count",
            get(crate::notifications_api::unread_count),
        )
        .route(
            "/notifications/read-all",
            post(crate::notifications_api::mark_all_read),
        )
        .route(
            "/notifications/:id/read",
            post(crate::notifications_api::mark_read),
        )
        .route("/agent/sessions", get(crate::agent_api::list_sessions))
        .route("/agent/sessions/:id", get(crate::agent_api::session_detail))
        .route(
            "/agent/sessions/:id/end",
            post(crate::agent_api::end_session),
        )
        .route("/agent/approvals", get(crate::agent_api::list_approvals))
        .route(
            "/agent/approvals/:id/decision",
            post(crate::agent_api::decide_approval),
        )
        .route("/reports/project/:id", get(report_project))
        .route("/reports/requirements.csv", get(report_requirements_csv))
        .route("/reports/deadlines.csv", get(report_deadlines_csv))
        .route("/reports/activity.csv", get(report_activity_csv))
        .route("/actions", get(list_actions).post(create_action))
        .route("/actions/:id", patch(patch_action))
        .route(
            "/saved-filters",
            get(list_saved_filters).post(create_saved_filter),
        )
        .route("/saved-filters/:id", delete(delete_saved_filter))
        .route("/registry/export", get(export_registry))
        .route("/registry/import", post(import_registry))
        .route("/registry/intake.csv", post(import_student_intake_csv))
        .route("/activity", get(global_activity))
        .route("/search", get(search))
        .route("/workspaces", get(list_workspaces))
        .route("/identities", get(list_identities).post(register_identity))
        .route(
            "/identities/:id/token",
            put(crate::github_api::set_identity_token),
        )
        .route(
            "/integration-settings",
            get(crate::settings_api::get_settings).put(crate::settings_api::update_settings),
        )
        .route(
            "/integration-settings/secrets",
            put(crate::settings_api::set_secret),
        )
        .route(
            "/integration-settings/secrets/:key",
            delete(crate::settings_api::delete_secret),
        )
        .route("/sync/status", get(sync_status))
        .route("/sync/token", post(crate::sync_api::generate_peer_token))
        .route("/sync/http/run", post(crate::sync_api::run_http_sync))
        .route("/sync/relay/run", post(crate::sync_api::run_relay_sync))
        .route("/sync/now", post(crate::sync_api::run_configured_sync))
        .route("/sync/exchange", post(sync_exchange))
        .route("/sync/conflicts", get(list_conflicts))
        .route("/sync/conflicts/:id/resolve", post(resolve_conflict))
        .route("/backup", post(create_backup))
        .route("/export", get(export))
        .route("/diagnostics", get(diagnostics))
}

fn parse_or_bad<T>(value: Option<T>, label: &str) -> ApiResult<T> {
    value.ok_or_else(|| ApiError::bad_request(format!("unknown {label}")))
}

pub(crate) fn project_or_404(storage: &Storage, id: &str) -> ApiResult<Project> {
    let id = ProjectId::new(id)?;
    storage
        .get_project(&id)?
        .ok_or_else(|| ApiError::not_found(format!("project {id} not found")))
}

/// Enforces the project role model. Viewing is shared registry access for any
/// authenticated operator; every other capability needs a suitable role.
pub(crate) fn require_project_capability(
    state: &AppState,
    actor: &Actor,
    project_id: &ProjectId,
    capability: ProjectCapability,
) -> ApiResult<()> {
    if capability == ProjectCapability::View {
        return Ok(());
    }
    match state
        .storage
        .effective_project_role(project_id, &actor.id)?
    {
        Some(role) if role.allows(capability) => Ok(()),
        Some(role) => Err(ApiError::forbidden(format!(
            "{} has role `{}` on project {} and cannot `{}`",
            actor.display_name,
            role,
            project_id,
            capability.as_str()
        ))),
        None => Err(ApiError::forbidden(format!(
            "{} has no role on project {}; an owner must grant access",
            actor.display_name, project_id
        ))),
    }
}

/// Records a local change in the durable outbox so the other operator can
/// receive it. The payload carries an entity snapshot (documented event
/// protocol v1).
pub(crate) fn record_event_payload(
    storage: &Storage,
    actor: &Actor,
    entity_type: &str,
    entity_id: &str,
    project_id: Option<&ProjectId>,
    operation: &str,
    payload: Value,
) -> ApiResult<()> {
    let version = storage.next_entity_version(entity_type, entity_id)?;
    let envelope = EventEnvelope::new(
        actor,
        entity_type,
        entity_id,
        operation,
        payload,
        version,
        Utc::now(),
    );
    let envelope = match project_id {
        Some(project) => envelope.for_project(project.as_str()),
        None => envelope,
    };
    let envelope = match storage.get_setting(crate::device::DEVICE_ID_KEY)? {
        Some(device_id) => envelope.with_device(device_id),
        None => envelope,
    };
    storage.enqueue_event(&envelope)?;
    Ok(())
}

pub(crate) fn record_event(
    storage: &Storage,
    actor: &Actor,
    entity_type: &str,
    entity_id: &str,
    project_id: Option<&ProjectId>,
    operation: &str,
    snapshot: Value,
) -> ApiResult<()> {
    record_event_payload(
        storage,
        actor,
        entity_type,
        entity_id,
        project_id,
        operation,
        json!({ "snapshot": snapshot }),
    )
}

// ------------------------------------------------------------------- health

pub async fn health(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let integrity = state.storage.integrity_check()?;
    let schema = state.storage.schema_version()?;
    Ok(Json(json!({
        "status": if integrity == "ok" { "ok" } else { "degraded" },
        "app_version": state.app_version,
        "schema_version": schema,
        "integrity": integrity,
        "data_dir": state.data_dir.display().to_string(),
        "device_id": state.storage.get_setting(crate::device::DEVICE_ID_KEY)?,
        "device_name": state.storage.get_setting(crate::device::DEVICE_NAME_KEY)?,
    })))
}

async fn dashboard(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let storage = &state.storage;
    let students = storage.list_students(false)?;
    let projects = storage.list_projects(false)?;
    let actions = storage.list_actions(None, None, 200)?;
    let open_actions: Vec<&ActionItem> = actions
        .iter()
        .filter(|action| !action.status.is_closed())
        .collect();
    let outbox = storage.outbox_stats()?;
    let conflicts = storage.open_conflicts()?;
    let identities = storage.list_github_identities()?;
    let workspaces = storage.list_workspaces()?;
    let latest_checks = storage.latest_check_runs_all()?;
    let failing_checks = latest_checks
        .iter()
        .filter(|run| run.result == poc_storage::CheckResult::Fail)
        .count();
    let (last_backup_at, backup_stale) = crate::automation::backup_status(storage, Utc::now())?;
    Ok(Json(json!({
        "backup": {
            "last_backup_at": last_backup_at,
            "stale": backup_stale,
            "stale_after_hours": crate::automation::BACKUP_STALE_AFTER_HOURS,
        },
        "students": students.len(),
        "projects": projects.len(),
        "project_status_counts": storage.project_status_counts()?,
        "requirement_status_counts": storage.requirement_status_counts()?,
        "open_actions": open_actions.len(),
        "attention": open_actions.iter().take(8).collect::<Vec<_>>(),
        "recent_activity": storage.list_activity(12, None)?,
        "upcoming_milestones": storage.upcoming_milestones(6)?,
        "check_failures": failing_checks,
        "sync": {
            "pending_events": outbox.pending,
            "synced_events": outbox.synced,
            "open_conflicts": conflicts.len(),
            "last_sync_at": storage.sync_state_get("last_sync_at")?,
        },
        "integrations": {
            "github_identities": identities.len(),
            "github_connected": !identities.is_empty(),
        },
        "workspaces": workspaces.len(),
    })))
}

// ----------------------------------------------------------------- students

#[derive(Deserialize)]
struct StudentRequest {
    id: Option<String>,
    display_name: String,
    alias: Option<String>,
    contact_ref: Option<String>,
    intake_status: Option<String>,
    notes: Option<String>,
}

#[derive(Deserialize)]
struct StudentPatch {
    display_name: Option<String>,
    alias: Option<String>,
    contact_ref: Option<String>,
    intake_status: Option<String>,
    notes: Option<String>,
    archived: Option<bool>,
}

#[derive(Deserialize)]
struct IntakeImportQuery {
    dry_run: Option<bool>,
}

async fn import_student_intake_csv(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Query(query): Query<IntakeImportQuery>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let csv =
        std::str::from_utf8(&body).map_err(|_| ApiError::bad_request("CSV must be UTF-8 text"))?;
    let records = crate::intake_csv::parse(csv).map_err(ApiError::bad_request)?;
    let projects = state.storage.list_projects(false)?;
    let mut plans = Vec::with_capacity(records.len());
    let mut project_links = 0usize;

    for record in records {
        let student_id = record.id.clone().unwrap_or_else(StudentId::generate);
        if state.storage.get_student(&student_id)?.is_some() {
            return Err(ApiError::bad_request(format!(
                "CSV row {} uses an ID that already exists; no records were imported",
                record.row
            )));
        }
        let mut selected_projects = Vec::new();
        for selection in &record.project_selections {
            let matches: Vec<_> = projects
                .iter()
                .filter(|project| {
                    project.id.as_str().eq_ignore_ascii_case(selection)
                        || project.name.eq_ignore_ascii_case(selection)
                })
                .collect();
            let project = match matches.as_slice() {
                [project] => *project,
                [] => {
                    return Err(ApiError::bad_request(format!(
                        "CSV row {} references an unknown project; use its exact name or ID",
                        record.row
                    )))
                }
                _ => {
                    return Err(ApiError::bad_request(format!(
                        "CSV row {} has an ambiguous project name; use the project ID",
                        record.row
                    )))
                }
            };
            require_project_capability(&state, &actor, &project.id, ProjectCapability::Edit)?;
            selected_projects.push(project.clone());
        }
        project_links += selected_projects.len();
        plans.push((record, student_id, selected_projects));
    }

    if query.dry_run.unwrap_or(false) {
        return Ok(Json(json!({
            "dry_run": true,
            "students_to_create": plans.len(),
            "project_links_to_create": project_links,
            "github_candidates_to_record": plans.iter().filter(|(record, _, _)| record.github_username.is_some()).count(),
            "note": "No records were written. Apply the same CSV to import."
        })));
    }

    let mut linked_students = std::collections::HashMap::<String, Vec<StudentId>>::new();
    let mut github_candidates = 0usize;
    for (record, student_id, selected_projects) in &plans {
        let mut student = Student::new(student_id.clone(), &record.display_name, Utc::now());
        student.alias = record.alias.clone();
        student.contact_ref = record.contact_ref.clone();
        student.intake_status = record.intake_status.clone();
        state.storage.upsert_student(&student, &actor)?;

        if let Some(username) = record.github_username.as_deref() {
            let profile_url = record.github_profile_url.as_deref().unwrap_or("");
            student = state.storage.set_student_github_candidate(
                student_id,
                username,
                profile_url,
                &actor,
            )?;
            github_candidates += 1;
        }
        record_event(
            &state.storage,
            &actor,
            "student",
            student.id.as_str(),
            None,
            "intake_imported",
            json!(student),
        )?;
        for project in selected_projects {
            linked_students
                .entry(project.id.to_string())
                .or_default()
                .push(student_id.clone());
        }
    }

    for (project_id, students) in linked_students {
        let id = ProjectId::new(project_id)?;
        let mut project = project_or_404(&state.storage, id.as_str())?;
        for student in students {
            if !project.student_ids.contains(&student) {
                project.student_ids.push(student);
            }
        }
        project.updated_at = Utc::now();
        state.storage.upsert_project(&project, &actor)?;
        record_event(
            &state.storage,
            &actor,
            "project",
            project.id.as_str(),
            Some(&project.id),
            "students_imported",
            json!(project),
        )?;
    }

    Ok(Json(json!({
        "dry_run": false,
        "students_created": plans.len(),
        "project_links_created": project_links,
        "github_candidates_recorded": github_candidates,
        "note": "GitHub usernames are unverified candidates; authorize separately through GitHub."
    })))
}

async fn list_students(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMapQuery>,
) -> ApiResult<Json<Value>> {
    let students = state
        .storage
        .list_students(query.include_archived.unwrap_or(false))?;
    Ok(Json(json!(students)))
}

async fn get_student(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = StudentId::new(id)?;
    let student = state
        .storage
        .get_student(&id)?
        .ok_or_else(|| ApiError::not_found(format!("student {id} not found")))?;
    Ok(Json(json!(student)))
}

async fn create_student(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Json(body): Json<StudentRequest>,
) -> ApiResult<Json<Value>> {
    let id = match body.id {
        Some(id) => StudentId::new(id)?,
        None => StudentId::generate(),
    };
    let mut student = Student::new(id, body.display_name, Utc::now());
    student.alias = body.alias;
    student.contact_ref = body.contact_ref;
    student.intake_status = body.intake_status;
    student.notes = body.notes.unwrap_or_default();
    state.storage.upsert_student(&student, &actor)?;
    record_event(
        &state.storage,
        &actor,
        "student",
        student.id.as_str(),
        None,
        "upserted",
        json!(student),
    )?;
    Ok(Json(json!(student)))
}

async fn patch_student(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
    Json(body): Json<StudentPatch>,
) -> ApiResult<Json<Value>> {
    let id = StudentId::new(id)?;
    let mut student = state
        .storage
        .get_student(&id)?
        .ok_or_else(|| ApiError::not_found(format!("student {id} not found")))?;
    if let Some(value) = body.display_name {
        student.display_name = value;
    }
    if let Some(value) = body.alias {
        student.alias = Some(value);
    }
    if let Some(value) = body.contact_ref {
        student.contact_ref = Some(value);
    }
    if let Some(value) = body.intake_status {
        student.intake_status = Some(value);
    }
    if let Some(value) = body.notes {
        student.notes = value;
    }
    if let Some(value) = body.archived {
        student.archived = value;
    }
    student.updated_at = Utc::now();
    state.storage.upsert_student(&student, &actor)?;
    record_event(
        &state.storage,
        &actor,
        "student",
        student.id.as_str(),
        None,
        "upserted",
        json!(student),
    )?;
    Ok(Json(json!(student)))
}

#[derive(Deserialize)]
struct StudentGithubRequest {
    username: String,
}

async fn get_student_github(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let student_id = StudentId::new(id)?;
    let identity = state
        .storage
        .student_github_identity(&student_id)?
        .ok_or_else(|| ApiError::not_found(format!("student {student_id} not found")))?;
    Ok(Json(json!({
        "identity": identity,
        "history": state.storage.student_github_history(&student_id)?,
    })))
}

/// Verifies a GitHub username against the immutable numeric account id and
/// binds it to the student. Account reassignment needs explicit confirmation.
async fn verify_student_github(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
    Json(body): Json<StudentGithubRequest>,
) -> ApiResult<Json<Value>> {
    let student_id = StudentId::new(id)?;
    let current = state
        .storage
        .student_github_identity(&student_id)?
        .ok_or_else(|| ApiError::not_found(format!("student {student_id} not found")))?;
    let github = state.active_github().ok_or_else(|| {
        ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "GitHub is not connected; store an identity token first",
        )
    })?;
    let user = github.user(body.username.trim())?;
    if let Some(bound) = current.account_id.as_deref() {
        if bound != user.id.to_string() {
            return Err(ApiError::conflict(format!(
                "student is already bound to GitHub account {bound}; an audited reassignment is required"
            )));
        }
    }
    // Public lookup is only a candidate. The immutable account id is bound
    // after the broker completes authenticated Device Flow.
    let updated = state.storage.set_student_github_candidate(
        &student_id,
        &user.login,
        &user.html_url,
        &actor,
    )?;
    Ok(Json(json!({
        "student": updated,
        "candidate": user,
        "note": "Authorization binding is completed by the broker after GitHub Device Flow."
    })))
}

// ----------------------------------------------------------------- projects
#[derive(Deserialize)]
struct ProjectRequest {
    id: Option<String>,
    name: String,
    description: Option<String>,
    student_ids: Vec<String>,
    owner_id: Option<String>,
    reviewer_id: Option<String>,
    tech_stack: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct ProjectPatch {
    name: Option<String>,
    description: Option<String>,
    status: Option<String>,
    owner_id: Option<String>,
    reviewer_id: Option<String>,
    student_ids: Option<Vec<String>>,
    tech_stack: Option<Vec<String>>,
    notes: Option<String>,
    archived: Option<bool>,
}

fn student_ids_from(raw: Vec<String>) -> ApiResult<Vec<StudentId>> {
    raw.into_iter()
        .map(|id| StudentId::new(id).map_err(ApiError::from))
        .collect()
}

async fn list_projects(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMapQuery>,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!(state
        .storage
        .list_projects(query.include_archived.unwrap_or(false))?)))
}

async fn create_project(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Json(body): Json<ProjectRequest>,
) -> ApiResult<Json<Value>> {
    let id = match body.id {
        Some(id) => ProjectId::new(id)?,
        None => ProjectId::generate(),
    };
    let mut project = Project::new(id, body.name, Utc::now());
    project.description = body.description.unwrap_or_default();
    project.student_ids = student_ids_from(body.student_ids)?;
    for student_id in &project.student_ids {
        if state.storage.get_student(student_id)?.is_none() {
            return Err(ApiError::bad_request(format!(
                "student {student_id} does not exist"
            )));
        }
    }
    project.owner_id = body.owner_id;
    project.reviewer_id = body.reviewer_id;
    project.tech_stack = body.tech_stack.unwrap_or_default();
    state.storage.upsert_project(&project, &actor)?;
    // The creator owns the project; requested owner/reviewer assignments are
    // recorded as roles too.
    state.storage.set_project_access(
        &project.id,
        &actor.id,
        poc_core::permissions::ProjectRole::Owner,
        &actor.id,
    )?;
    if let Some(owner) = &project.owner_id {
        if owner != &actor.id {
            state.storage.set_project_access(
                &project.id,
                owner,
                poc_core::permissions::ProjectRole::Owner,
                &actor.id,
            )?;
        }
    }
    if let Some(reviewer) = &project.reviewer_id {
        state.storage.set_project_access(
            &project.id,
            reviewer,
            poc_core::permissions::ProjectRole::Reviewer,
            &actor.id,
        )?;
    }
    record_event(
        &state.storage,
        &actor,
        "project",
        project.id.as_str(),
        Some(&project.id),
        "upserted",
        json!(project),
    )?;
    Ok(Json(json!(project)))
}

async fn patch_project(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
    Json(body): Json<ProjectPatch>,
) -> ApiResult<Json<Value>> {
    let mut project = project_or_404(&state.storage, &id)?;
    require_project_capability(&state, &actor, &project.id, ProjectCapability::Admin)?;
    if let Some(value) = body.name {
        project.name = value;
    }
    if let Some(value) = body.description {
        project.description = value;
    }
    if let Some(value) = body.owner_id {
        project.owner_id = Some(value);
    }
    if let Some(value) = body.reviewer_id {
        project.reviewer_id = Some(value);
    }
    if let Some(value) = body.student_ids {
        project.student_ids = student_ids_from(value)?;
    }
    if let Some(value) = body.tech_stack {
        project.tech_stack = value;
    }
    if let Some(value) = body.notes {
        project.notes = value;
    }
    if let Some(value) = body.archived {
        project.archived = value;
    }
    if let Some(status) = body.status {
        let status = parse_or_bad(ProjectStatus::parse(&status), "project status")?;
        if status != project.status {
            state
                .storage
                .set_project_status(&project.id, status, &actor)?;
            project.status = status;
        }
    }
    project.updated_at = Utc::now();
    state.storage.upsert_project(&project, &actor)?;
    record_event(
        &state.storage,
        &actor,
        "project",
        project.id.as_str(),
        Some(&project.id),
        "upserted",
        json!(project),
    )?;
    Ok(Json(json!(project)))
}

async fn project_detail(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    let storage = &state.storage;
    let prd_versions = storage.list_prd_versions(&project.id)?;
    let operators = storage
        .list_operator_accounts()?
        .iter()
        .map(|account| {
            json!({
                "operator_id": account.operator_id,
                "display_name": account.display_name,
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "project": project,
        "repositories": storage.list_repositories(&project.id)?,
        "requirements": storage.list_requirements(&project.id)?,
        "actions": storage.list_actions(None, Some(&project.id), 100)?,
        "notes": storage.list_handoff_notes(&project.id, 20)?,
        "milestones": storage.list_milestones(&project.id)?,
        "workspace": storage.get_workspace(&project.id)?,
        "activity": storage.list_activity(25, Some(&project.id))?,
        "checks": storage.latest_check_runs(&project.id)?,
        "check_runs": storage.list_check_runs(&project.id, 25)?,
        "access": storage.list_project_access(&project.id)?,
        "operators": operators,
        "prd_versions": prd_versions.iter().map(|v| json!({
            "version": v.version,
            "imported_at": v.imported_at,
            "imported_by": v.imported_by,
        })).collect::<Vec<_>>(),
    })))
}

// ------------------------------------------------------------------ access

async fn get_project_access(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    let access = state.storage.list_project_access(&project.id)?;
    let operators = state
        .storage
        .list_operator_accounts()?
        .iter()
        .map(|account| {
            json!({
                "operator_id": account.operator_id,
                "display_name": account.display_name,
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "access": access, "operators": operators })))
}

#[derive(Deserialize)]
struct GrantAccessRequest {
    role: String,
}

async fn grant_project_access(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path((id, operator_id)): Path<(String, String)>,
    Json(body): Json<GrantAccessRequest>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    require_project_capability(&state, &actor, &project.id, ProjectCapability::Admin)?;
    let role = ProjectRole::parse(&body.role)
        .ok_or_else(|| ApiError::bad_request(format!("unknown project role `{}`", body.role)))?;
    if state.storage.get_operator_account(&operator_id)?.is_none() {
        return Err(ApiError::not_found(format!(
            "operator {operator_id} not found"
        )));
    }
    state
        .storage
        .set_project_access(&project.id, &operator_id, role, &actor.id)?;
    let activity = ActivityEvent::new(
        actor,
        "project_access",
        operator_id.clone(),
        "granted",
        format!("Granted role `{role}` on project {}", project.id),
        Utc::now(),
    )
    .for_project(project.id.clone());
    state.storage.record_activity_event(&activity)?;
    Ok(Json(json!({
        "access": state.storage.list_project_access(&project.id)?
    })))
}

async fn revoke_project_access(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path((id, operator_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    require_project_capability(&state, &actor, &project.id, ProjectCapability::Admin)?;
    let access = state.storage.list_project_access(&project.id)?;
    let target = access
        .iter()
        .find(|entry| entry.operator_id == operator_id)
        .ok_or_else(|| ApiError::not_found("access entry not found"))?;
    if target.role == ProjectRole::Owner && state.storage.project_owner_count(&project.id)? <= 1 {
        return Err(ApiError::conflict("Cannot remove the last project owner"));
    }
    state
        .storage
        .remove_project_access(&project.id, &operator_id)?;
    let activity = ActivityEvent::new(
        actor,
        "project_access",
        operator_id.clone(),
        "revoked",
        format!("Revoked project access for {operator_id} on {}", project.id),
        Utc::now(),
    )
    .for_project(project.id.clone());
    state.storage.record_activity_event(&activity)?;
    Ok(Json(json!({
        "access": state.storage.list_project_access(&project.id)?
    })))
}

#[derive(Deserialize)]
struct RequirementRequest {
    id: String,
    title: String,
    description: Option<String>,
    priority: String,
    prd_version: Option<u32>,
}

#[derive(Deserialize)]
struct TransitionRequest {
    status: String,
    evidence: Option<String>,
    method: Option<String>,
}

#[derive(Deserialize)]
struct LinkRequest {
    link_type: String,
    link_value: String,
}

async fn list_requirements(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    Ok(Json(json!(state.storage.list_requirements(&project.id)?)))
}

async fn create_requirement(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
    Json(body): Json<RequirementRequest>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    require_project_capability(&state, &actor, &project.id, ProjectCapability::Edit)?;
    let priority = parse_or_bad(Priority::parse(&body.priority), "priority")?;
    let mut requirement = Requirement::new(
        project.id.clone(),
        RequirementId::new(body.id)?,
        body.title,
        priority,
        body.prd_version.unwrap_or(1),
        Utc::now(),
    );
    requirement.description = body.description.unwrap_or_default();
    state.storage.upsert_requirement(&requirement, &actor)?;
    record_event(
        &state.storage,
        &actor,
        "requirement",
        &requirement.entity_key(),
        Some(&project.id),
        "created",
        json!(requirement),
    )?;
    Ok(Json(json!(requirement)))
}

async fn requirement_detail(
    State(state): State<Arc<AppState>>,
    Path((id, req)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    let requirement_id = RequirementId::new(req)?;
    let detail = state
        .storage
        .requirement_detail(&project.id, &requirement_id)?
        .ok_or_else(|| ApiError::not_found(format!("requirement {requirement_id} not found")))?;
    Ok(Json(json!(detail)))
}

async fn transition_requirement(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path((id, req)): Path<(String, String)>,
    Json(body): Json<TransitionRequest>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    let requirement_id = RequirementId::new(req)?;
    let status = parse_or_bad(RequirementStatus::parse(&body.status), "requirement status")?;
    require_project_capability(
        &state,
        &actor,
        &project.id,
        if status == RequirementStatus::Verified {
            ProjectCapability::Verify
        } else {
            ProjectCapability::Review
        },
    )?;

    let verification = if status == RequirementStatus::Verified {
        let evidence = body.evidence.ok_or_else(|| {
            ApiError::bad_request(
                "verification evidence is required to mark a requirement verified",
            )
        })?;
        if evidence.trim().is_empty() {
            return Err(ApiError::bad_request(
                "verification evidence must not be empty",
            ));
        }
        let method = match body.method {
            Some(method) => {
                parse_or_bad(VerificationMethod::parse(&method), "verification method")?
            }
            None => VerificationMethod::ManualReview,
        };
        Some(VerificationRecord {
            id: VerificationId::generate(),
            project_id: project.id.clone(),
            requirement_id: requirement_id.clone(),
            performed_by: actor.clone(),
            method,
            evidence,
            created_at: Utc::now(),
        })
    } else {
        None
    };

    let updated = state.storage.transition_requirement(
        &project.id,
        &requirement_id,
        status,
        &actor,
        verification.as_ref(),
    )?;
    let mut payload = json!({ "snapshot": updated });
    if let Some(record) = &verification {
        payload["verification"] = json!(record);
    }
    record_event_payload(
        &state.storage,
        &actor,
        "requirement",
        &updated.entity_key(),
        Some(&project.id),
        "status_changed",
        payload,
    )?;
    Ok(Json(
        json!({ "requirement": updated, "verification": verification }),
    ))
}

async fn add_requirement_link(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path((id, req)): Path<(String, String)>,
    Json(body): Json<LinkRequest>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    let requirement_id = RequirementId::new(req)?;
    state.storage.add_requirement_link(
        &project.id,
        &requirement_id,
        &body.link_type,
        &body.link_value,
        &actor,
    )?;
    Ok(Json(json!({
        "links": state.storage.list_requirement_links(&project.id, &requirement_id)?
    })))
}

// ---------------------------------------------------------------------- PRD

#[derive(Deserialize)]
struct PrdRequest {
    content: String,
}

async fn list_prd_versions(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    Ok(Json(json!(state.storage.list_prd_versions(&project.id)?)))
}

async fn import_prd(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
    Json(body): Json<PrdRequest>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    require_project_capability(&state, &actor, &project.id, ProjectCapability::Edit)?;
    if body.content.trim().is_empty() {
        return Err(ApiError::bad_request("PRD content must not be empty"));
    }
    let version = state
        .storage
        .save_prd_version(&project.id, &body.content, &actor)?;
    Ok(Json(json!({
        "version": version.version,
        "imported_at": version.imported_at,
        "imported_by": version.imported_by,
    })))
}

#[derive(Deserialize)]
struct PrdParseRequest {
    version: Option<u32>,
}

/// Deterministically extracts requirement candidates from a stored PRD
/// version; nothing is written until the operator confirms the selection.
async fn parse_prd_requirements(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
    Json(body): Json<PrdParseRequest>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    require_project_capability(&state, &actor, &project.id, ProjectCapability::Edit)?;
    let versions = state.storage.list_prd_versions(&project.id)?;
    let version = match body.version {
        Some(version) => versions.into_iter().find(|item| item.version == version),
        None => versions.into_iter().next(),
    }
    .ok_or_else(|| ApiError::bad_request("Import a PRD version first"))?;
    let candidates = poc_core::parse_requirements(&version.content);
    let existing_ids: Vec<String> = state
        .storage
        .list_requirements(&project.id)?
        .into_iter()
        .map(|requirement| requirement.id.to_string())
        .collect();
    Ok(Json(json!({
        "version": version.version,
        "candidates": candidates,
        "existing_ids": existing_ids,
    })))
}

#[derive(Deserialize)]
struct PrdImportRequest {
    version: u32,
    ids: Vec<String>,
}

async fn import_parsed_requirements(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
    Json(body): Json<PrdImportRequest>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    require_project_capability(&state, &actor, &project.id, ProjectCapability::Edit)?;
    let version = state
        .storage
        .list_prd_versions(&project.id)?
        .into_iter()
        .find(|item| item.version == body.version)
        .ok_or_else(|| ApiError::not_found(format!("PRD version {} not found", body.version)))?;
    let existing: std::collections::HashSet<String> = state
        .storage
        .list_requirements(&project.id)?
        .into_iter()
        .map(|requirement| requirement.id.to_string())
        .collect();
    let selected: std::collections::HashSet<&str> = body.ids.iter().map(String::as_str).collect();

    let mut imported = 0;
    let mut skipped = 0;
    for candidate in poc_core::parse_requirements(&version.content) {
        if !selected.contains(candidate.id.as_str()) {
            continue;
        }
        if existing.contains(&candidate.id) {
            skipped += 1;
            continue;
        }
        let mut requirement = Requirement::new(
            project.id.clone(),
            RequirementId::new(candidate.id)?,
            candidate.title,
            candidate.priority,
            version.version,
            Utc::now(),
        );
        requirement.description = candidate.description;
        state.storage.upsert_requirement(&requirement, &actor)?;
        record_event(
            &state.storage,
            &actor,
            "requirement",
            &requirement.entity_key(),
            Some(&project.id),
            "created",
            json!(requirement),
        )?;
        imported += 1;
    }
    Ok(Json(json!({ "imported": imported, "skipped": skipped })))
}

/// Deterministic diff between a PRD version and its predecessor.
async fn diff_prd_version(
    State(state): State<Arc<AppState>>,
    Path((id, version)): Path<(String, u32)>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    let versions = state.storage.list_prd_versions(&project.id)?;
    let current = versions
        .iter()
        .find(|item| item.version == version)
        .ok_or_else(|| ApiError::not_found(format!("PRD version {version} not found")))?;
    let previous = versions
        .iter()
        .find(|item| item.version + 1 == version)
        .ok_or_else(|| ApiError::bad_request("No previous PRD version to diff against"))?;
    let diff = poc_core::diff_requirements(&previous.content, &current.content);
    Ok(Json(json!({
        "from": previous.version,
        "to": current.version,
        "diff": diff,
    })))
}

// -------------------------------------------------------------------- notes

#[derive(Deserialize)]
struct NoteRequest {
    inspected: Option<String>,
    found: String,
    action_taken: Option<String>,
    unresolved: Option<String>,
    next_step: Option<String>,
}

async fn list_notes(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    Ok(Json(json!(state
        .storage
        .list_handoff_notes(&project.id, 100)?)))
}

async fn add_note(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
    Json(body): Json<NoteRequest>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    require_project_capability(&state, &actor, &project.id, ProjectCapability::Review)?;
    let note = HandoffNote {
        id: NoteId::generate(),
        project_id: project.id.clone(),
        author: actor.clone(),
        inspected: body.inspected.unwrap_or_default(),
        found: body.found,
        action_taken: body.action_taken.unwrap_or_default(),
        unresolved: body.unresolved.unwrap_or_default(),
        next_step: body.next_step.unwrap_or_default(),
        created_at: Utc::now(),
    };
    state.storage.add_handoff_note(&note)?;
    record_event(
        &state.storage,
        &actor,
        "note",
        note.id.as_str(),
        Some(&project.id),
        "created",
        json!(note),
    )?;
    Ok(Json(json!(note)))
}

// ------------------------------------------------------------- repositories

#[derive(Deserialize)]
struct RepositoryRequest {
    owner: String,
    name: String,
    url: Option<String>,
    default_branch: Option<String>,
    identity_ref: Option<String>,
}

async fn list_repositories(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    Ok(Json(json!(state.storage.list_repositories(&project.id)?)))
}

async fn link_repository(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
    Json(body): Json<RepositoryRequest>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    require_project_capability(&state, &actor, &project.id, ProjectCapability::Admin)?;
    let mut repository = RepositoryLink::new(
        RepositoryId::generate(),
        project.id.clone(),
        body.owner,
        body.name,
        Utc::now(),
    );
    repository.url = body.url;
    repository.default_branch = body.default_branch;
    repository.identity_ref = body.identity_ref;
    state.storage.upsert_repository(&repository, &actor)?;
    record_event(
        &state.storage,
        &actor,
        "repository",
        repository.id.as_str(),
        Some(&project.id),
        "linked",
        json!(repository),
    )?;
    Ok(Json(json!(repository)))
}

#[derive(Deserialize)]
struct RepositoryIdentityRequest {
    identity_id: Option<String>,
}

/// Pins (or unpins) the GitHub identity used for a repository. A pinned
/// identity is strict: operations never silently fall back to another one.
async fn set_repository_identity(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path((id, repo_id)): Path<(String, String)>,
    Json(body): Json<RepositoryIdentityRequest>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    require_project_capability(&state, &actor, &project.id, ProjectCapability::Admin)?;
    let mut repository = state
        .storage
        .list_repositories(&project.id)?
        .into_iter()
        .find(|repository| repository.id.as_str() == repo_id)
        .ok_or_else(|| ApiError::not_found(format!("repository {repo_id} not found")))?;
    if let Some(identity_id) = &body.identity_id {
        if !state
            .storage
            .list_github_identities()?
            .iter()
            .any(|identity| &identity.id == identity_id)
        {
            return Err(ApiError::not_found(format!(
                "GitHub identity {identity_id} not found"
            )));
        }
    }
    repository.identity_ref = body.identity_id;
    repository.updated_at = Utc::now();
    state.storage.upsert_repository(&repository, &actor)?;
    Ok(Json(json!(repository)))
}

// --------------------------------------------------------------- milestones

#[derive(Deserialize)]
struct MilestoneRequest {
    title: String,
    due_at: Option<DateTime<Utc>>,
}

async fn list_milestones(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    Ok(Json(json!(state.storage.list_milestones(&project.id)?)))
}

async fn create_milestone(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
    Json(body): Json<MilestoneRequest>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    require_project_capability(&state, &actor, &project.id, ProjectCapability::Edit)?;
    let now = Utc::now();
    let milestone = Milestone {
        id: MilestoneId::generate(),
        project_id: project.id.clone(),
        title: body.title,
        due_at: body.due_at,
        status: MilestoneStatus::Open,
        created_at: now,
        updated_at: now,
    };
    state.storage.upsert_milestone(&milestone)?;
    Ok(Json(json!(milestone)))
}

// ---------------------------------------------------------------- workspace

#[derive(Deserialize)]
struct WorkspaceRequest {
    local_path: String,
    remote: Option<String>,
    active_branch: Option<String>,
    git_identity_name: Option<String>,
    git_identity_email: Option<String>,
    dev_commands: Option<Vec<String>>,
    env_refs: Option<Vec<String>>,
    toolchain_notes: Option<String>,
    state: Option<String>,
}

async fn get_workspace(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    Ok(Json(json!(state.storage.get_workspace(&project.id)?)))
}

async fn put_workspace(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
    Json(body): Json<WorkspaceRequest>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    require_project_capability(&state, &actor, &project.id, ProjectCapability::Admin)?;

    // Reject overlapping workspaces before writing: isolation is enforced,
    // not just displayed.
    let mut bindings = Vec::new();
    for workspace in state.storage.list_workspaces()? {
        if workspace.project_id != project.id {
            bindings.push(WorkspaceBinding::new(
                workspace.project_id,
                workspace.local_path.as_str(),
            ));
        }
    }
    bindings.push(WorkspaceBinding::new(
        project.id.clone(),
        body.local_path.as_str(),
    ));
    validate_bindings(&bindings).map_err(|e| ApiError::bad_request(e.to_string()))?;

    let mut workspace = state
        .storage
        .get_workspace(&project.id)?
        .unwrap_or_else(|| Workspace::new(project.id.clone(), body.local_path.clone(), Utc::now()));
    workspace.local_path = body.local_path;
    if let Some(value) = body.remote {
        workspace.remote = Some(value);
    }
    if let Some(value) = body.active_branch {
        workspace.active_branch = Some(value);
    }
    if let Some(value) = body.git_identity_name {
        workspace.git_identity_name = Some(value);
    }
    if let Some(value) = body.git_identity_email {
        workspace.git_identity_email = Some(value);
    }
    if let Some(value) = body.dev_commands {
        workspace.dev_commands = value;
    }
    if let Some(value) = body.env_refs {
        workspace.env_refs = value;
    }
    if let Some(value) = body.toolchain_notes {
        workspace.toolchain_notes = value;
    }
    if let Some(value) = body.state {
        workspace.state = parse_or_bad(WorkspaceState::parse(&value), "workspace state")?;
    }
    workspace.last_opened_at = Some(Utc::now());
    workspace.updated_at = Utc::now();
    state.storage.upsert_workspace(&workspace, &actor)?;
    record_event(
        &state.storage,
        &actor,
        "workspace",
        workspace.project_id.as_str(),
        Some(&project.id),
        "updated",
        json!(workspace),
    )?;
    Ok(Json(json!(workspace)))
}

async fn list_workspaces(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    Ok(Json(json!(state.storage.list_workspaces()?)))
}

// ------------------------------------------------------------------ actions

#[derive(Deserialize)]
struct ActionRequest {
    project_id: String,
    title: String,
    source: String,
    severity: String,
    detail: Option<String>,
}

#[derive(Deserialize)]
struct ActionPatch {
    status: Option<String>,
    assigned_to: Option<String>,
}

async fn list_actions(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ActionQuery>,
) -> ApiResult<Json<Value>> {
    let parsed_filter = match (&query.q, &query.filter_id) {
        (Some(text), _) => Some(ActionFilter::parse(text)),
        (None, Some(id)) => {
            let saved = state
                .storage
                .get_saved_filter(id)?
                .ok_or_else(|| ApiError::not_found(format!("saved filter {id} not found")))?;
            Some(ActionFilter::parse(&saved.query))
        }
        _ => None,
    };

    let status = match query.status.as_deref() {
        Some("open") => Some(ActionStatus::Open),
        Some("acknowledged") => Some(ActionStatus::Acknowledged),
        Some("in_progress") => Some(ActionStatus::InProgress),
        Some("resolved") => Some(ActionStatus::Resolved),
        Some("dismissed") => Some(ActionStatus::Dismissed),
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "unknown action status {other}"
            )))
        }
        None => None,
    };
    let status = parsed_filter
        .as_ref()
        .and_then(|filter| filter.status)
        .or(status);
    let project = match query.project {
        Some(id) => Some(ProjectId::new(id)?),
        None => None,
    };
    let project = match parsed_filter
        .as_ref()
        .and_then(|filter| filter.project.clone())
    {
        Some(id) => Some(ProjectId::new(id)?),
        None => project,
    };

    let mut actions = state.storage.list_actions(status, project.as_ref(), 200)?;
    if let Some(filter) = &parsed_filter {
        actions.retain(|action| filter.matches(action));
    }
    Ok(Json(json!(actions)))
}

async fn create_action(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Json(body): Json<ActionRequest>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &body.project_id)?;
    require_project_capability(&state, &actor, &project.id, ProjectCapability::Review)?;
    let severity = parse_or_bad(Severity::parse(&body.severity), "severity")?;
    let mut action = ActionItem::new(
        ActionItemId::generate(),
        project.id.clone(),
        body.title,
        body.source,
        severity,
        Utc::now(),
    );
    action.detail = body.detail.unwrap_or_default();
    let upsert = state.storage.upsert_action(&action)?;
    let stored = state
        .storage
        .get_action(&upsert.id)?
        .ok_or_else(|| ApiError::internal("action item vanished after upsert"))?;
    Ok(Json(json!({ "action": stored, "created": upsert.created })))
}

async fn patch_action(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
    Json(body): Json<ActionPatch>,
) -> ApiResult<Json<Value>> {
    let id = ActionItemId::new(id)?;
    let existing = state
        .storage
        .get_action(&id)?
        .ok_or_else(|| ApiError::not_found(format!("action {id} not found")))?;
    require_project_capability(
        &state,
        &actor,
        &existing.project_id,
        ProjectCapability::Review,
    )?;
    if let Some(status) = body.status {
        let status = parse_or_bad(ActionStatus::parse(&status), "action status")?;
        state.storage.update_action_status(&id, status, &actor)?;
    }
    if let Some(assigned_to) = body.assigned_to {
        state
            .storage
            .assign_action(&id, Some(&assigned_to), &actor)?;
    }
    let action = state
        .storage
        .get_action(&id)?
        .ok_or_else(|| ApiError::not_found(format!("action {id} not found")))?;
    record_event(
        &state.storage,
        &actor,
        "action_item",
        action.id.as_str(),
        Some(&action.project_id),
        "updated",
        json!(action),
    )?;
    Ok(Json(json!(action)))
}

#[derive(Deserialize)]
struct ActionQuery {
    status: Option<String>,
    project: Option<String>,
    /// Query syntax, e.g. `severity:high project:proj-1 review`.
    q: Option<String>,
    /// Id of a saved filter whose query is applied.
    filter_id: Option<String>,
}

// ------------------------------------------------------------- saved filters

#[derive(Deserialize)]
struct SavedFilterRequest {
    name: String,
    scope: Option<String>,
    query: String,
}

async fn list_saved_filters(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!(state.storage.list_saved_filters(&actor.id)?)))
}

async fn create_saved_filter(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Json(body): Json<SavedFilterRequest>,
) -> ApiResult<Json<Value>> {
    if body.name.trim().is_empty() || body.query.trim().is_empty() {
        return Err(ApiError::bad_request("name and query are required"));
    }
    let filter = state.storage.save_filter(
        &actor.id,
        body.name.trim(),
        body.scope.as_deref().unwrap_or("actions"),
        body.query.trim(),
    )?;
    Ok(Json(json!(filter)))
}

async fn delete_saved_filter(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let filter = state
        .storage
        .get_saved_filter(&id)?
        .ok_or_else(|| ApiError::not_found(format!("saved filter {id} not found")))?;
    if filter.operator_id != actor.id {
        return Err(ApiError::forbidden(
            "Saved filters belong to the operator who created them",
        ));
    }
    state.storage.delete_saved_filter(&id)?;
    Ok(Json(json!({ "deleted": id })))
}

// ---------------------------------------------------------------- registry

async fn export_registry(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let bundle = state.storage.export_registry()?;
    Ok(Json(
        serde_json::to_value(bundle).map_err(|error| ApiError::internal(error.to_string()))?,
    ))
}

#[derive(Deserialize)]
struct RegistryImportRequest {
    bundle: RegistryBundle,
    mode: Option<String>,
    dry_run: Option<bool>,
}

async fn import_registry(
    State(state): State<Arc<AppState>>,
    Json(body): Json<RegistryImportRequest>,
) -> ApiResult<Json<Value>> {
    let mode = match body.mode.as_deref() {
        Some("overwrite") => ImportMode::Overwrite,
        Some("merge") | None => ImportMode::Merge,
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "unknown import mode `{other}`"
            )))
        }
    };
    let report =
        state
            .storage
            .import_registry(&body.bundle, mode, body.dry_run.unwrap_or(false))?;
    Ok(Json(json!(report)))
}

// ----------------------------------------------------------------- activity

#[derive(Deserialize)]
struct HashMapQuery {
    include_archived: Option<bool>,
}

#[derive(Deserialize)]
struct LimitQuery {
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    limit: Option<usize>,
}

async fn global_activity(
    State(state): State<Arc<AppState>>,
    Query(query): Query<LimitQuery>,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!(state.storage.list_activity(
        query.limit.unwrap_or(100).min(500),
        None
    )?)))
}

async fn project_activity(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<LimitQuery>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    Ok(Json(json!(state.storage.list_activity(
        query.limit.unwrap_or(100).min(500),
        Some(&project.id)
    )?)))
}

async fn search(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> ApiResult<Json<Value>> {
    let limit = query.limit.unwrap_or(20).min(100);
    Ok(Json(json!(state.storage.search(&query.q, limit)?)))
}

// --------------------------------------------------------------- identities

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityRequest {
    id: String,
    operator_id: String,
    login: String,
    app_kind: String,
    credential_ref: String,
    permissions: Option<Value>,
}

async fn list_identities(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    Ok(Json(json!(state.storage.list_github_identities()?)))
}

/// Registers identity *metadata*. Tokens are never accepted here: they belong
/// in the OS credential store under `credential_ref`.
async fn register_identity(
    State(state): State<Arc<AppState>>,
    Json(body): Json<IdentityRequest>,
) -> ApiResult<Json<Value>> {
    if body.credential_ref.trim().is_empty() {
        return Err(ApiError::bad_request("credential_ref must not be empty"));
    }
    let identity = GithubIdentity {
        id: body.id,
        operator_id: body.operator_id,
        login: body.login,
        app_kind: body.app_kind,
        credential_ref: body.credential_ref,
        permissions: body.permissions.unwrap_or_else(|| json!({})),
        connected_at: Utc::now(),
        status: "connected".to_string(),
    };
    state.storage.upsert_github_identity(&identity)?;
    Ok(Json(json!(identity)))
}

// --------------------------------------------------------------------- sync

async fn sync_status(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let outbox = state.storage.outbox_stats()?;
    let conflicts = state.storage.open_conflicts()?;
    Ok(Json(json!({
        "pending_events": outbox.pending,
        "synced_events": outbox.synced,
        "pending_inbox": state.storage.pending_inbox_count()?,
        "open_conflicts": conflicts.len(),
        "last_sync_at": state.storage.sync_state_get("last_sync_at")?,
        "peer_name": state.storage.sync_state_get("peer_name")?,
    })))
}

#[derive(Deserialize)]
struct SyncExchangeRequest {
    directory: String,
    peer_name: String,
}

async fn sync_exchange(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SyncExchangeRequest>,
) -> ApiResult<Json<Value>> {
    if body.directory.trim().is_empty() || body.peer_name.trim().is_empty() {
        return Err(ApiError::bad_request(
            "directory and peer_name are required",
        ));
    }
    state.storage.sync_state_set("peer_name", &body.peer_name)?;
    let report = state
        .storage
        .sync_with_peer(&body.directory, &body.peer_name)?;
    Ok(Json(json!({
        "exported": report.exported,
        "applied": report.applied,
        "duplicates": report.duplicates,
        "queued": report.queued,
        "conflicts": report.conflicts,
    })))
}

async fn list_conflicts(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    Ok(Json(json!(state.storage.open_conflicts()?)))
}

#[derive(Deserialize)]
struct ResolveConflictRequest {
    resolution: String,
}

async fn resolve_conflict(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(body): Json<ResolveConflictRequest>,
) -> ApiResult<Json<Value>> {
    state.storage.resolve_conflict(id, &body.resolution)?;
    Ok(Json(
        json!({ "resolved": id, "resolution": body.resolution }),
    ))
}

// ------------------------------------------------------- backup & diagnostics

async fn create_backup(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let report = crate::automation::run_backup(&state, "backup")?;
    Ok(Json(json!({
        "path": report.path,
        "schema_version": report.schema_version,
        "integrity": report.integrity,
        "verified": report.verified,
    })))
}

async fn export(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    Ok(Json(state.storage.export_json()?))
}

async fn diagnostics(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let report = state.storage.diagnostics(&state.app_version)?;
    let markdown = report.to_markdown();
    Ok(Json(json!({ "report": report, "markdown": markdown })))
}

// ---------------------------------------------------------------- checks

async fn list_checks(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    crate::automation::ensure_catalog(&state.storage)?;
    Ok(Json(json!({
        "definitions": state.storage.list_check_definitions()?,
        "latest_runs": state.storage.latest_check_runs_all()?,
        "run_count": state.storage.check_run_count()?,
    })))
}

async fn list_project_checks(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    Ok(Json(json!({
        "latest": state.storage.latest_check_runs(&project.id)?,
        "runs": state.storage.list_check_runs(&project.id, 100)?,
    })))
}

async fn run_project_checks(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let project = project_or_404(&state.storage, &id)?;
    let summary = crate::automation::run_operator_checks(state, actor, project).await?;
    Ok(Json(json!(summary)))
}

async fn run_all_checks(
    State(state): State<Arc<AppState>>,
    Extension(CurrentOperator(actor)): Extension<CurrentOperator>,
) -> ApiResult<Json<Value>> {
    let report = crate::automation::run_all_operator_checks(state, actor).await?;
    Ok(Json(json!(report)))
}

// ---------------------------------------------------------------- reports

type ReportResponse = ([(header::HeaderName, &'static str); 1], String);

async fn report_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<ReportResponse> {
    let project = project_or_404(&state.storage, &id)?;
    let markdown = crate::reports::project_report(&state.storage, &project.id)?;
    Ok((
        [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
        markdown,
    ))
}

#[derive(Deserialize)]
struct ProjectFilterQuery {
    project: Option<String>,
}

async fn report_requirements_csv(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ProjectFilterQuery>,
) -> ApiResult<ReportResponse> {
    let project = match query.project {
        Some(id) => Some(ProjectId::new(id)?),
        None => None,
    };
    let csv = crate::reports::requirements_csv(&state.storage, project.as_ref())?;
    Ok(([(header::CONTENT_TYPE, "text/csv; charset=utf-8")], csv))
}

async fn report_deadlines_csv(State(state): State<Arc<AppState>>) -> ApiResult<ReportResponse> {
    let csv = crate::reports::deadlines_csv(&state.storage)?;
    Ok(([(header::CONTENT_TYPE, "text/csv; charset=utf-8")], csv))
}

async fn report_activity_csv(
    State(state): State<Arc<AppState>>,
    Query(query): Query<LimitQuery>,
) -> ApiResult<ReportResponse> {
    let csv = crate::reports::activity_csv(&state.storage, query.limit.unwrap_or(500).min(5000))?;
    Ok(([(header::CONTENT_TYPE, "text/csv; charset=utf-8")], csv))
}

use crate::state::AppState;
use chrono::Utc;
use poc_adapters::git::{CliGitEngine, GitEngine};
use poc_adapters::github::GithubClient;
use poc_adapters::GithubError;
use poc_core::actions::{ActionItem, Severity};
use poc_core::actors::Actor;
use poc_core::domain::{MilestoneStatus, Project, ProjectStatus, RepositoryLink, Workspace};
use poc_core::ids::{ActionItemId, ProjectId};
use poc_core::requirements::Requirement;
use poc_storage::{CheckDefinition, CheckResult, CheckRun, GithubIdentity, Storage, StorageError};
use serde::Serialize;
use serde_json::json;
use std::path::Path;

pub const WORKSPACE_CONFIGURED: &str = "workspace-configured";
pub const WORKSPACE_PRESENT: &str = "workspace-present";
pub const WORKSPACE_CLEAN: &str = "workspace-clean";
pub const GIT_IDENTITY: &str = "git-identity";
pub const REMOTE_MATCHES: &str = "remote-matches";
pub const README_PRESENT: &str = "readme-present";
pub const CI_WORKFLOW_PRESENT: &str = "ci-workflow-present";
pub const PRD_IMPORTED: &str = "prd-imported";
pub const REQUIREMENTS_PRESENT: &str = "requirements-present";
pub const REPOSITORY_LINKED: &str = "repository-linked";
pub const GITHUB_REACHABLE: &str = "github-reachable";
pub const DEFAULT_BRANCH: &str = "default-branch";
pub const OPEN_PR_AGE: &str = "open-pr-age";
pub const LATEST_WORKFLOW: &str = "latest-workflow";

fn definition(
    id: &str,
    name: &str,
    kind: &str,
    description: &str,
    requires_github: bool,
) -> CheckDefinition {
    let now = Utc::now();
    CheckDefinition {
        id: id.to_string(),
        name: name.to_string(),
        kind: kind.to_string(),
        description: description.to_string(),
        requires_github,
        enabled: true,
        config: json!({}),
        version: 1,
        created_at: now,
        updated_at: now,
    }
}

/// Deterministic check catalog. Nothing here uses an AI judgement.
pub fn default_definitions() -> Vec<CheckDefinition> {
    vec![
        definition(
            WORKSPACE_CONFIGURED,
            "Workspace configured",
            "workspace",
            "The project has a local workspace record.",
            false,
        ),
        definition(
            WORKSPACE_PRESENT,
            "Workspace directory present",
            "workspace",
            "The configured workspace directory exists on disk.",
            false,
        ),
        definition(
            WORKSPACE_CLEAN,
            "Working tree clean",
            "git",
            "The workspace has no uncommitted or untracked changes.",
            false,
        ),
        definition(
            GIT_IDENTITY,
            "Git identity configured",
            "git",
            "A repository Git author identity exists and matches the workspace identity.",
            false,
        ),
        definition(
            REMOTE_MATCHES,
            "Remote matches workspace",
            "git",
            "The repository origin URL matches the workspace remote.",
            false,
        ),
        definition(
            README_PRESENT,
            "README present",
            "docs",
            "The workspace contains a README file.",
            false,
        ),
        definition(
            CI_WORKFLOW_PRESENT,
            "CI workflow configured",
            "docs",
            "A GitHub Actions workflow file exists in the workspace.",
            false,
        ),
        definition(
            PRD_IMPORTED,
            "PRD imported",
            "registry",
            "At least one PRD version has been stored for the project.",
            false,
        ),
        definition(
            REQUIREMENTS_PRESENT,
            "Requirements tracked",
            "registry",
            "At least one requirement exists for the project.",
            false,
        ),
        definition(
            REPOSITORY_LINKED,
            "Repository linked",
            "registry",
            "At least one GitHub repository is associated with the project.",
            false,
        ),
        definition(
            GITHUB_REACHABLE,
            "GitHub repository reachable",
            "github",
            "The linked repository can be read with the configured identity.",
            true,
        ),
        definition(
            DEFAULT_BRANCH,
            "Default branch exists",
            "github",
            "GitHub reports a default branch for the repository.",
            true,
        ),
        definition(
            OPEN_PR_AGE,
            "Open PR age",
            "github",
            "No pull request has been open longer than the configured threshold.",
            true,
        ),
        definition(
            LATEST_WORKFLOW,
            "Latest workflow status",
            "github",
            "The most recent check runs on the repository are not failing.",
            true,
        ),
    ]
}

pub fn ensure_catalog(storage: &Storage) -> Result<(), StorageError> {
    for definition in default_definitions() {
        storage.ensure_check_definition(&definition)?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckOutcome {
    pub result: CheckResult,
    pub evidence: String,
    pub error: Option<String>,
}

impl CheckOutcome {
    fn pass(evidence: impl Into<String>) -> Self {
        Self {
            result: CheckResult::Pass,
            evidence: evidence.into(),
            error: None,
        }
    }

    fn fail(evidence: impl Into<String>) -> Self {
        Self {
            result: CheckResult::Fail,
            evidence: evidence.into(),
            error: None,
        }
    }

    fn warning(evidence: impl Into<String>) -> Self {
        Self {
            result: CheckResult::Warning,
            evidence: evidence.into(),
            error: None,
        }
    }

    fn skipped(evidence: impl Into<String>) -> Self {
        Self {
            result: CheckResult::Skipped,
            evidence: evidence.into(),
            error: None,
        }
    }

    fn unknown(evidence: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            result: CheckResult::Unknown,
            evidence: evidence.into(),
            error: Some(error.into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RunSummary {
    pub project_id: ProjectId,
    pub runs: usize,
    pub passed: usize,
    pub failed: usize,
    pub warnings: usize,
    pub skipped: usize,
    pub unknown: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BatchRunReport {
    pub projects: usize,
    pub checks: usize,
    pub failures: usize,
    pub warnings: usize,
    pub errors: Vec<String>,
}

fn normalize_remote(url: &str) -> String {
    url.trim()
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .to_string()
}

fn find_readme(path: &Path) -> Option<String> {
    let entries = std::fs::read_dir(path).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.to_ascii_lowercase().starts_with("readme") {
            return Some(name);
        }
    }
    None
}

fn has_ci_workflow(path: &Path) -> bool {
    let workflows = path.join(".github").join("workflows");
    let Ok(entries) = std::fs::read_dir(workflows) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        name.ends_with(".yml") || name.ends_with(".yaml")
    })
}

fn github_failure(error: &GithubError) -> CheckOutcome {
    match error {
        GithubError::PrimaryRateLimit { retry_hint }
        | GithubError::SecondaryRateLimit { retry_hint } => {
            CheckOutcome::skipped(format!("Rate limited; queued for a later run{retry_hint}"))
        }
        GithubError::Network { message } => CheckOutcome::unknown(
            "Network unavailable while contacting GitHub",
            message.clone(),
        ),
        other => CheckOutcome::fail(format!("GitHub error: {other}")),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CheckPreview {
    pub check_id: String,
    pub name: String,
    pub result: CheckResult,
    pub evidence: String,
    pub error: Option<String>,
}

/// Evaluates every enabled check without writing execution records or
/// attention items. This is the bulk dry-run.
pub fn preview_project_checks(
    storage: &Storage,
    git: &dyn GitEngine,
    github: Option<&dyn GithubClient>,
    project_id: &ProjectId,
) -> Result<Vec<CheckPreview>, StorageError> {
    ensure_catalog(storage)?;
    let project = storage
        .get_project(project_id)?
        .ok_or_else(|| StorageError::NotFound {
            entity: "project",
            id: project_id.to_string(),
        })?;
    let workspace = storage.get_workspace(project_id)?;
    let repositories = storage.list_repositories(project_id)?;
    let prd_versions = storage.list_prd_versions(project_id)?.len();
    let requirements = storage.list_requirements(project_id)?;
    let identities = storage.list_github_identities()?;
    let definitions = storage.list_check_definitions()?;

    let mut previews = Vec::new();
    for definition in definitions.iter().filter(|definition| definition.enabled) {
        let outcome = evaluate(
            definition,
            &project,
            workspace.as_ref(),
            &repositories,
            prd_versions,
            &requirements,
            &identities,
            git,
            github,
        );
        previews.push(CheckPreview {
            check_id: definition.id.clone(),
            name: definition.name.clone(),
            result: outcome.result,
            evidence: outcome.evidence,
            error: outcome.error,
        });
    }
    Ok(previews)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DeadlineSweepReport {
    pub overdue_opened: usize,
    pub stale_opened: usize,
    pub resolved: usize,
}

/// Turns overdue milestones and neglected active projects into attention items,
/// and resolves them when the condition clears. Deterministic and idempotent.
pub fn run_deadline_sweep(
    storage: &Storage,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<DeadlineSweepReport, StorageError> {
    let actor = Actor::automation("deadline-sweep");
    let mut report = DeadlineSweepReport::default();
    for project in storage.list_projects(false)? {
        let mut overdue_sources: Vec<String> = Vec::new();
        for milestone in storage.list_milestones(&project.id)? {
            let overdue = milestone.status == MilestoneStatus::Open
                && milestone.due_at.map(|due| due <= now).unwrap_or(false);
            let source = format!("milestone:{}", milestone.id);
            if overdue {
                overdue_sources.push(source.clone());
                let mut action = ActionItem::new(
                    ActionItemId::generate(),
                    project.id.clone(),
                    format!("Overdue milestone: {}", milestone.title),
                    source,
                    Severity::High,
                    now,
                );
                action.detail = format!(
                    "Due {}",
                    milestone
                        .due_at
                        .map(|due| due.to_rfc3339())
                        .unwrap_or_default()
                );
                if storage.upsert_action(&action)?.created {
                    report.overdue_opened += 1;
                }
            }
        }
        for action in storage.list_actions(None, Some(&project.id), 500)? {
            if action.source.starts_with("milestone:")
                && !action.status.is_closed()
                && !overdue_sources.contains(&action.source)
            {
                report.resolved += usize::from(storage.resolve_action_by_source(
                    &project.id,
                    &action.source,
                    &actor,
                )?);
            }
        }

        let stale = !project.archived
            && !matches!(
                project.status,
                ProjectStatus::Submitted | ProjectStatus::Archived
            )
            && (now - project.updated_at).num_days() >= 30;
        let stale_source = format!("stale_project:{}", project.id);
        if stale {
            let action = ActionItem::new(
                ActionItemId::generate(),
                project.id.clone(),
                format!(
                    "No project activity for {} days",
                    (now - project.updated_at).num_days()
                ),
                stale_source,
                Severity::Medium,
                now,
            );
            if storage.upsert_action(&action)?.created {
                report.stale_opened += 1;
            }
        } else if storage.resolve_action_by_source(&project.id, &stale_source, &actor)? {
            report.resolved += 1;
        }
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn evaluate(
    definition: &CheckDefinition,
    _project: &Project,
    workspace: Option<&Workspace>,
    repositories: &[RepositoryLink],
    prd_versions: usize,
    requirements: &[Requirement],
    identities: &[GithubIdentity],
    git: &dyn GitEngine,
    github: Option<&dyn GithubClient>,
) -> CheckOutcome {
    let path = workspace.map(|w| Path::new(&w.local_path));
    match definition.id.as_str() {
        WORKSPACE_CONFIGURED => match workspace {
            Some(workspace) => CheckOutcome::pass(format!("Workspace: {}", workspace.local_path)),
            None => CheckOutcome::fail("No workspace configured for this project"),
        },
        WORKSPACE_PRESENT => match path {
            Some(path) if path.is_dir() => CheckOutcome::pass(format!("Directory exists: {}", path.display())),
            Some(path) => CheckOutcome::fail(format!("Directory missing: {}", path.display())),
            None => CheckOutcome::skipped("No workspace configured"),
        },
        WORKSPACE_CLEAN => match path {
            Some(path) => match git.status(path) {
                Ok(state) if state.dirty => CheckOutcome::warning(format!(
                    "Dirty working tree: {} staged, {} unstaged, {} untracked",
                    state.staged, state.unstaged, state.untracked
                )),
                Ok(state) => CheckOutcome::pass(format!(
                    "Clean on branch {}",
                    state.branch.as_deref().unwrap_or("(detached)")
                )),
                Err(error) => CheckOutcome::fail(format!("Cannot inspect repository: {error}")),
            },
            None => CheckOutcome::skipped("No workspace configured"),
        },
        GIT_IDENTITY => match path {
            Some(path) => match git.status(path) {
                Ok(state) => match state.identity() {
                    Some(found) => match workspace.and_then(|w| {
                        match (&w.git_identity_name, &w.git_identity_email) {
                            (Some(name), Some(email)) => Some((name.clone(), email.clone())),
                            _ => None,
                        }
                    }) {
                        Some((name, email)) if found.name != name || found.email != email => CheckOutcome::fail(
                            format!("Repository identity {} does not match workspace identity {name} <{email}>", found.display()),
                        ),
                        _ => CheckOutcome::pass(format!("Git identity: {}", found.display())),
                    },
                    None => CheckOutcome::fail("No user.name/user.email configured in the repository"),
                },
                Err(error) => CheckOutcome::fail(format!("Cannot inspect repository: {error}")),
            },
            None => CheckOutcome::skipped("No workspace configured"),
        },
        REMOTE_MATCHES => match (workspace, path) {
            (Some(workspace), Some(path)) => match (&workspace.remote, git.status(path).ok().and_then(|s| s.remote_url)) {
                (Some(expected), Some(actual)) if normalize_remote(expected) == normalize_remote(&actual) => {
                    CheckOutcome::pass(format!("Origin: {actual}"))
                }
                (Some(expected), Some(actual)) => CheckOutcome::fail(format!(
                    "Origin {actual} does not match workspace remote {expected}"
                )),
                (Some(_), None) => CheckOutcome::fail("Repository has no origin remote"),
                (None, _) => CheckOutcome::fail("Workspace has no remote configured"),
            },
            _ => CheckOutcome::skipped("No workspace configured"),
        },
        README_PRESENT => match path {
            Some(path) if path.is_dir() => match find_readme(path) {
                Some(name) => CheckOutcome::pass(format!("Found {name}")),
                None => CheckOutcome::warning("No README file in the workspace"),
            },
            _ => CheckOutcome::skipped("Workspace directory unavailable"),
        },
        CI_WORKFLOW_PRESENT => match path {
            Some(path) if path.is_dir() => {
                if has_ci_workflow(path) {
                    CheckOutcome::pass("GitHub Actions workflow found")
                } else {
                    CheckOutcome::warning("No .github/workflows YAML file found")
                }
            }
            _ => CheckOutcome::skipped("Workspace directory unavailable"),
        },
        PRD_IMPORTED => {
            if prd_versions > 0 {
                CheckOutcome::pass(format!("{prd_versions} PRD version(s) stored"))
            } else {
                CheckOutcome::fail("No PRD version imported")
            }
        }
        REQUIREMENTS_PRESENT => {
            if requirements.is_empty() {
                CheckOutcome::warning("No requirements tracked yet")
            } else {
                CheckOutcome::pass(format!("{} requirement(s) tracked", requirements.len()))
            }
        }
        REPOSITORY_LINKED => {
            if repositories.is_empty() {
                CheckOutcome::fail("No repository linked")
            } else {
                CheckOutcome::pass(format!("{} repository record(s)", repositories.len()))
            }
        }
        GITHUB_REACHABLE | DEFAULT_BRANCH | OPEN_PR_AGE | LATEST_WORKFLOW => {
            let Some(client) = github else {
                return CheckOutcome::skipped(
                    "GitHub client not connected in this build; no health claim is made",
                );
            };
            if identities.is_empty() {
                return CheckOutcome::skipped("No GitHub identity registered");
            }
            let Some(repository) = repositories.first() else {
                return CheckOutcome::skipped("No repository linked");
            };
            match definition.id.as_str() {
                GITHUB_REACHABLE => match client.repository(&repository.owner, &repository.name) {
                    Ok(info) => CheckOutcome::pass(format!("{} (default branch {})", info.full_name, info.default_branch)),
                    Err(error) => github_failure(&error),
                },
                DEFAULT_BRANCH => match client.repository(&repository.owner, &repository.name) {
                    Ok(info) if info.default_branch.trim().is_empty() => CheckOutcome::fail("GitHub returned an empty default branch"),
                    Ok(info) => CheckOutcome::pass(format!("Default branch: {}", info.default_branch)),
                    Err(error) => github_failure(&error),
                },
                OPEN_PR_AGE => match client.pull_requests(&repository.owner, &repository.name) {
                    Ok(prs) => {
                        let stale: Vec<_> = prs.iter().filter(|pr| {
                            (Utc::now() - pr.updated_at).num_days() > 7
                        }).collect();
                        if stale.is_empty() {
                            CheckOutcome::pass(format!("{} open/known PR(s), none stale", prs.len()))
                        } else {
                            CheckOutcome::warning(format!("{} PR(s) untouched for over 7 days", stale.len()))
                        }
                    }
                    Err(error) => github_failure(&error),
                },
                LATEST_WORKFLOW => match client.check_runs(&repository.owner, &repository.name) {
                    Ok(runs) if runs.is_empty() => CheckOutcome::skipped("No check runs reported"),
                    Ok(runs) => {
                        let failing: Vec<_> = runs.iter().filter(|r| r.conclusion.as_deref() == Some("failure")).collect();
                        if failing.is_empty() {
                            CheckOutcome::pass(format!("{} check run(s), none failing", runs.len()))
                        } else {
                            CheckOutcome::fail(format!("{} failing check run(s): {}", failing.len(), failing.iter().map(|r| r.name.as_str()).collect::<Vec<_>>().join(", ")))
                        }
                    }
                    Err(error) => github_failure(&error),
                },
                _ => unreachable!(),
            }
        }
        other => CheckOutcome::unknown(format!("Unknown check {other}"), "not implemented"),
    }
}

/// Runs every enabled check for one project, stores execution records, and
/// keeps the attention queue in sync (open on problem, auto-resolve on pass).
pub fn run_project_checks(
    storage: &Storage,
    git: &dyn GitEngine,
    github: Option<&dyn GithubClient>,
    project_id: &ProjectId,
    actor: &Actor,
) -> Result<RunSummary, StorageError> {
    ensure_catalog(storage)?;
    let project = storage
        .get_project(project_id)?
        .ok_or_else(|| StorageError::NotFound {
            entity: "project",
            id: project_id.to_string(),
        })?;
    let workspace = storage.get_workspace(project_id)?;
    let repositories = storage.list_repositories(project_id)?;
    let prd_versions = storage.list_prd_versions(project_id)?.len();
    let requirements = storage.list_requirements(project_id)?;
    let identities = storage.list_github_identities()?;
    let definitions = storage.list_check_definitions()?;

    let mut summary = RunSummary {
        project_id: project.id.clone(),
        runs: 0,
        passed: 0,
        failed: 0,
        warnings: 0,
        skipped: 0,
        unknown: 0,
    };

    for definition in definitions.iter().filter(|definition| definition.enabled) {
        let started_at = Utc::now();
        let outcome = evaluate(
            definition,
            &project,
            workspace.as_ref(),
            &repositories,
            prd_versions,
            &requirements,
            &identities,
            git,
            github,
        );
        let run = CheckRun {
            id: uuid::Uuid::new_v4().to_string(),
            check_id: definition.id.clone(),
            project_id: project.id.clone(),
            started_at,
            finished_at: Some(Utc::now()),
            result: outcome.result,
            evidence: outcome.evidence,
            error: outcome.error,
            tool_version: format!("poc {}", crate::APP_VERSION),
        };
        storage.record_check_run(&run)?;
        summary.runs += 1;
        match run.result {
            CheckResult::Pass => {
                summary.passed += 1;
                storage.resolve_action_by_source(
                    project_id,
                    &format!("check:{}", definition.id),
                    actor,
                )?;
            }
            CheckResult::Fail | CheckResult::Warning => {
                if run.result == CheckResult::Fail {
                    summary.failed += 1;
                } else {
                    summary.warnings += 1;
                }
                let severity = if run.result == CheckResult::Fail {
                    Severity::High
                } else {
                    Severity::Medium
                };
                let action = ActionItem::new(
                    ActionItemId::generate(),
                    project.id.clone(),
                    format!("Check: {}", definition.name),
                    format!("check:{}", definition.id),
                    severity,
                    Utc::now(),
                );
                storage.upsert_action(&action)?;
            }
            CheckResult::Skipped => summary.skipped += 1,
            CheckResult::Unknown => summary.unknown += 1,
        }
    }
    Ok(summary)
}

pub async fn run_operator_checks(
    state: std::sync::Arc<AppState>,
    actor: Actor,
    project: poc_core::domain::Project,
) -> crate::error::ApiResult<RunSummary> {
    crate::api::require_project_capability(
        &state,
        &actor,
        &project.id,
        poc_core::permissions::ProjectCapability::Edit,
    )?;
    // A broker outage skips GitHub checks while local checks remain usable.
    let github = crate::github_connection::client_for_operator(&state, &actor, &project)
        .await
        .ok()
        .flatten();
    tokio::task::spawn_blocking(move || {
        run_project_checks(
            &state.storage,
            &CliGitEngine::new(),
            github.as_deref(),
            &project.id,
            &actor,
        )
        .map_err(crate::error::ApiError::from)
    })
    .await
    .map_err(|_| crate::error::ApiError::internal("Project check task failed"))?
}

/// Runs checks for every active project. One project's failure never stops
/// another project's checks.
pub fn run_all_checks(
    state: &AppState,
    actor: &Actor,
    git: &dyn GitEngine,
) -> Result<BatchRunReport, StorageError> {
    let projects = state.storage.list_projects(false)?;
    let mut report = BatchRunReport::default();
    for project in projects {
        // Each project uses its pinned identity, or the active one.
        let github = crate::github_connection::client_for_project(state, &project.id)
            .ok()
            .flatten();
        match run_project_checks(&state.storage, git, github.as_deref(), &project.id, actor) {
            Ok(summary) => accumulate_summary(&mut report, summary),
            Err(error) => report.errors.push(format!("{}: {error}", project.id)),
        }
    }
    Ok(report)
}

pub async fn run_all_operator_checks(
    state: std::sync::Arc<AppState>,
    actor: Actor,
) -> Result<BatchRunReport, StorageError> {
    let projects = state.storage.list_projects(false)?;
    let mut report = BatchRunReport::default();
    for project in projects {
        let project_id = project.id.clone();
        match run_operator_checks(state.clone(), actor.clone(), project).await {
            Ok(summary) => accumulate_summary(&mut report, summary),
            Err(error) => report.errors.push(format!("{project_id}: {error}")),
        }
    }
    Ok(report)
}

fn accumulate_summary(report: &mut BatchRunReport, summary: RunSummary) {
    report.projects += 1;
    report.checks += summary.runs;
    report.failures += summary.failed;
    report.warnings += summary.warnings;
}

const LAST_BACKUP_SETTING: &str = "last_backup_at";
/// Scheduled backups older than this many are pruned (newest are kept).
const KEEP_SCHEDULED_BACKUPS: usize = 14;
/// The dashboard warns when the last verified backup is older than this.
pub const BACKUP_STALE_AFTER_HOURS: i64 = 48;

/// Creates and verifies a backup, then records when it happened so the
/// dashboard can warn if backups stop. `prefix` separates scheduled files
/// (pruned) from manual ones (never pruned).
pub fn run_backup(
    state: &AppState,
    prefix: &str,
) -> Result<poc_storage::BackupReport, poc_storage::StorageError> {
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let dir = state.data_dir.join("backups");
    let report = state
        .storage
        .backup_to(dir.join(format!("{prefix}-{stamp}.sqlite3")))?;
    state
        .storage
        .set_setting(LAST_BACKUP_SETTING, &Utc::now().to_rfc3339())?;
    if prefix == "auto-backup" {
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("auto-backup-"))
            .map(|e| e.path())
            .collect();
        files.sort();
        let excess = files.len().saturating_sub(KEEP_SCHEDULED_BACKUPS);
        for old in files.into_iter().take(excess) {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(report)
}

/// Last-backup info for the dashboard: (timestamp, stale warning).
pub fn backup_status(
    storage: &poc_storage::Storage,
    now: chrono::DateTime<Utc>,
) -> Result<(Option<String>, bool), poc_storage::StorageError> {
    let last = storage.get_setting(LAST_BACKUP_SETTING)?;
    let stale = match last
        .as_deref()
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
    {
        Some(at) => {
            now - at.with_timezone(&Utc) > chrono::Duration::hours(BACKUP_STALE_AFTER_HOURS)
        }
        None => true,
    };
    Ok((last, stale))
}

/// Spawns the scheduled backup loop used by `poc serve`. Runs one backup
/// shortly after startup if none has been recorded in the last interval.
pub fn spawn_backup_scheduler(state: std::sync::Arc<AppState>, interval: std::time::Duration) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let state = state.clone();
            let result = tokio::task::spawn_blocking(move || {
                let due = match backup_status(&state.storage, Utc::now()) {
                    Ok((Some(last), _)) => chrono::DateTime::parse_from_rfc3339(&last)
                        .map(|at| {
                            Utc::now() - at.with_timezone(&Utc)
                                >= chrono::Duration::from_std(interval).unwrap_or_default()
                        })
                        .unwrap_or(true),
                    _ => true,
                };
                if due {
                    run_backup(&state, "auto-backup").map(Some)
                } else {
                    Ok(None)
                }
            })
            .await;
            match result {
                Ok(Ok(Some(report))) => {
                    tracing::info!(path = %report.path, "scheduled backup verified")
                }
                Ok(Ok(None)) => {}
                Ok(Err(error)) => tracing::warn!(%error, "scheduled backup failed"),
                Err(error) => tracing::warn!(%error, "scheduled backup task panicked"),
            }
        }
    });
}

/// Spawns the background check loop used by `poc serve`. The first tick is
/// skipped so startup is not blocked by a full sweep.
pub fn spawn_scheduler(state: std::sync::Arc<AppState>, interval: std::time::Duration) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let state = state.clone();
            let result = tokio::task::spawn_blocking(move || {
                let git = CliGitEngine::new();
                // Recover any local change whose event record was interrupted,
                // then run the deterministic check sweep.
                let _ = state
                    .storage
                    .flush_dirty_events(&Actor::automation("outbox-recovery"), 100);
                let result = run_all_checks(&state, &Actor::automation("scheduler"), &git);
                let _ = run_deadline_sweep(&state.storage, Utc::now());
                let _ = state
                    .storage
                    .compact_synced_outbox(Utc::now() - chrono::Duration::days(30));
                result
            })
            .await;
            match result {
                Ok(Ok(report)) => {
                    tracing::info!(
                        projects = report.projects,
                        checks = report.checks,
                        failures = report.failures,
                        warnings = report.warnings,
                        "background check sweep finished"
                    );
                    for error in report.errors {
                        tracing::warn!(%error, "background check sweep project error");
                    }
                }
                Ok(Err(error)) => tracing::warn!(%error, "background check sweep failed"),
                Err(error) => tracing::warn!(%error, "background check task panicked"),
            }
        }
    });
}

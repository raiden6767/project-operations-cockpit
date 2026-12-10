use chrono::{Duration, Utc};
use poc_core::actions::{ActionItem, ActionStatus, Severity};
use poc_core::actors::Actor;
use poc_core::domain::{HandoffNote, Project, ProjectStatus, Student};
use poc_core::events::{ApplyOutcome, EventEnvelope};
use poc_core::ids::{ActionItemId, NoteId, ProjectId, RequirementId, StudentId, VerificationId};
use poc_core::requirements::{
    Priority, Requirement, RequirementStatus, VerificationMethod, VerificationRecord,
};
use poc_storage::Storage;

fn storage() -> Storage {
    let storage = Storage::open_in_memory().unwrap();
    storage.migrate().unwrap();
    storage
}

fn seed_project(storage: &Storage) -> Project {
    let now = Utc::now();
    let operator = Actor::operator_a();
    let student = Student::new(StudentId::new("student-024").unwrap(), "Ada Student", now);
    storage.upsert_student(&student, &operator).unwrap();
    let mut project = Project::new(ProjectId::new("proj-024").unwrap(), "Compiler project", now);
    project.student_ids = vec![student.id.clone()];
    project.tech_stack = vec!["Rust".to_string(), "SQLite".to_string()];
    project.status = ProjectStatus::InDevelopment;
    storage.upsert_project(&project, &operator).unwrap();
    project
}

fn requirement_event(requirement: &Requirement, version: i64) -> EventEnvelope {
    EventEnvelope::new(
        &Actor::operator_a(),
        "requirement",
        requirement.entity_key(),
        "status_changed",
        serde_json::json!({ "snapshot": requirement }),
        version,
        Utc::now(),
    )
    .for_project(requirement.project_id.as_str())
}

#[test]
fn migrations_are_versioned_and_idempotent() {
    let storage = storage();
    assert_eq!(storage.schema_version().unwrap(), 15);
    let report = storage.migrate().unwrap();
    assert!(report.applied.is_empty());
    assert_eq!(report.to_version, 15);
    assert_eq!(storage.integrity_check().unwrap(), "ok");
}

#[test]
fn registry_records_round_trip_and_are_searchable() {
    let storage = storage();
    let project = seed_project(&storage);

    let loaded = storage.get_project(&project.id).unwrap().unwrap();
    assert_eq!(loaded.name, "Compiler project");
    assert_eq!(loaded.student_ids.len(), 1);
    assert_eq!(loaded.tech_stack, vec!["Rust", "SQLite"]);
    assert_eq!(storage.list_projects(false).unwrap().len(), 1);
    assert_eq!(storage.list_students(false).unwrap().len(), 1);

    let hits = storage.search("compiler", 10).unwrap();
    assert!(hits.iter().any(|hit| hit.entity_type == "project"));
    let hits = storage.search("ada", 10).unwrap();
    assert!(hits.iter().any(|hit| hit.entity_type == "student"));
    assert!(storage.search("!!!", 10).unwrap().is_empty());
}

#[test]
fn project_status_changes_are_validated_and_recorded() {
    let storage = storage();
    let project = seed_project(&storage);
    let operator = Actor::operator_b();
    storage
        .set_project_status(&project.id, ProjectStatus::InReview, &operator)
        .unwrap();
    let loaded = storage.get_project(&project.id).unwrap().unwrap();
    assert_eq!(loaded.status, ProjectStatus::InReview);

    let counts = storage.project_status_counts().unwrap();
    assert!(counts
        .iter()
        .any(|(status, count)| status == "in_review" && *count == 1));
    let activity = storage.list_activity(10, Some(&project.id)).unwrap();
    assert!(activity
        .iter()
        .any(|event| event.operation == "status_changed" && event.actor.id == "operator-b"));
}

#[test]
fn requirement_verification_requires_evidence_and_records_history() {
    let storage = storage();
    let project = seed_project(&storage);
    let operator = Actor::operator_a();
    let now = Utc::now();
    let requirement = Requirement::new(
        project.id.clone(),
        RequirementId::new("AUTH-001").unwrap(),
        "Operator login",
        Priority::P0,
        1,
        now,
    );
    storage.upsert_requirement(&requirement, &operator).unwrap();

    storage
        .transition_requirement(
            &project.id,
            &requirement.id,
            RequirementStatus::Merged,
            &operator,
            None,
        )
        .unwrap();

    let err = storage
        .transition_requirement(
            &project.id,
            &requirement.id,
            RequirementStatus::Verified,
            &operator,
            None,
        )
        .unwrap_err();
    assert!(err.to_string().contains("verification evidence"));

    let verification = VerificationRecord {
        id: VerificationId::new("ver-001").unwrap(),
        project_id: project.id.clone(),
        requirement_id: requirement.id.clone(),
        performed_by: operator.clone(),
        method: VerificationMethod::TestExecution,
        evidence: "cargo test auth::login -- 3 passed".to_string(),
        created_at: Utc::now(),
    };
    let verified = storage
        .transition_requirement(
            &project.id,
            &requirement.id,
            RequirementStatus::Verified,
            &operator,
            Some(&verification),
        )
        .unwrap();
    assert_eq!(verified.status, RequirementStatus::Verified);

    let detail = storage
        .requirement_detail(&project.id, &requirement.id)
        .unwrap()
        .unwrap();
    assert_eq!(detail.history.len(), 2);
    assert_eq!(detail.verifications.len(), 1);
    assert_eq!(
        detail.verifications[0].method,
        VerificationMethod::TestExecution
    );

    // Reopen after new evidence shows the requirement is broken.
    storage
        .transition_requirement(
            &project.id,
            &requirement.id,
            RequirementStatus::Reopened,
            &operator,
            None,
        )
        .unwrap();
    assert_eq!(detail.history.len(), 2); // detail was a snapshot
    let history = storage
        .requirement_history(&project.id, &requirement.id)
        .unwrap();
    assert_eq!(history.len(), 3);
}

#[test]
fn prd_versions_are_append_only() {
    let storage = storage();
    let project = seed_project(&storage);
    let operator = Actor::operator_a();
    let v1 = storage
        .save_prd_version(&project.id, "# PRD v1", &operator)
        .unwrap();
    let v2 = storage
        .save_prd_version(&project.id, "# PRD v2", &operator)
        .unwrap();
    assert_eq!((v1.version, v2.version), (1, 2));
    let versions = storage.list_prd_versions(&project.id).unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].content, "# PRD v2");
    assert_eq!(versions[1].content, "# PRD v1");
}

#[test]
fn requirement_links_are_unique() {
    let storage = storage();
    let project = seed_project(&storage);
    let operator = Actor::operator_a();
    let requirement = Requirement::new(
        project.id.clone(),
        RequirementId::new("AUTH-001").unwrap(),
        "Login",
        Priority::P0,
        1,
        Utc::now(),
    );
    storage.upsert_requirement(&requirement, &operator).unwrap();
    storage
        .add_requirement_link(
            &project.id,
            &requirement.id,
            "pr",
            "owner/repo#12",
            &operator,
        )
        .unwrap();
    storage
        .add_requirement_link(
            &project.id,
            &requirement.id,
            "pr",
            "owner/repo#12",
            &operator,
        )
        .unwrap();
    let links = storage
        .list_requirement_links(&project.id, &requirement.id)
        .unwrap();
    assert_eq!(links.len(), 1);
    assert!(storage
        .add_requirement_link(&project.id, &requirement.id, "bogus", "x", &operator)
        .is_err());
}

#[test]
fn actions_are_deduplicated_while_open() {
    let storage = storage();
    let project = seed_project(&storage);
    let now = Utc::now();
    let first = ActionItem::new(
        ActionItemId::new("act-1").unwrap(),
        project.id.clone(),
        "Workflow failing",
        "github:check_failed:proj-024",
        Severity::High,
        now,
    );
    let second = ActionItem::new(
        ActionItemId::new("act-2").unwrap(),
        project.id.clone(),
        "Workflow still failing",
        "github:check_failed:proj-024",
        Severity::Critical,
        now,
    );
    assert!(storage.upsert_action(&first).unwrap().created);
    let upsert = storage.upsert_action(&second).unwrap();
    assert!(!upsert.created);
    assert_eq!(upsert.id, first.id);
    assert_eq!(storage.list_actions(None, None, 10).unwrap().len(), 1);

    storage
        .update_action_status(&first.id, ActionStatus::Resolved, &Actor::operator_a())
        .unwrap();
    // A new failure after resolution may open a fresh item.
    assert!(storage.upsert_action(&second).unwrap().created);
}

#[test]
fn handoff_notes_preserve_all_five_questions() {
    let storage = storage();
    let project = seed_project(&storage);
    let note = HandoffNote {
        id: NoteId::new("note-1").unwrap(),
        project_id: project.id.clone(),
        author: Actor::operator_a(),
        inspected: "PR #12 and failing CI".to_string(),
        found: "Auth test is flaky".to_string(),
        action_taken: "Opened action item".to_string(),
        unresolved: "Need to reproduce locally".to_string(),
        next_step: "Operator B runs the test suite twice".to_string(),
        created_at: Utc::now(),
    };
    storage.add_handoff_note(&note).unwrap();
    let notes = storage.list_handoff_notes(&project.id, 10).unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0], note);
}

#[test]
fn events_are_idempotent_and_reordered_events_are_queued() {
    let storage = storage();
    let project = seed_project(&storage);
    let mut requirement = Requirement::new(
        project.id.clone(),
        RequirementId::new("AUTH-001").unwrap(),
        "Login",
        Priority::P0,
        1,
        Utc::now(),
    );
    requirement.status = RequirementStatus::InDevelopment;
    let v1 = requirement_event(&requirement, 1);
    requirement.status = RequirementStatus::Merged;
    let v2 = requirement_event(&requirement, 2);

    // v2 arrives first.
    let outcome = storage.apply_incoming_event(&v2).unwrap();
    assert!(matches!(outcome, ApplyOutcome::QueuedOutOfOrder { .. }));
    assert_eq!(storage.pending_inbox_count().unwrap(), 1);

    // v1 arrives and unblocks v2.
    let outcome = storage.apply_incoming_event(&v1).unwrap();
    assert_eq!(outcome, ApplyOutcome::Applied);
    assert_eq!(storage.pending_inbox_count().unwrap(), 0);
    let loaded = storage
        .get_requirement(&project.id, &RequirementId::new("AUTH-001").unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(loaded.status, RequirementStatus::Merged);

    // Duplicate delivery is harmless.
    assert_eq!(
        storage.apply_incoming_event(&v1).unwrap(),
        ApplyOutcome::Duplicate
    );
}

#[test]
fn concurrent_edits_create_explicit_conflicts_with_manual_resolution() {
    let storage = storage();
    let project = seed_project(&storage);
    let mut requirement = Requirement::new(
        project.id.clone(),
        RequirementId::new("AUTH-001").unwrap(),
        "Login",
        Priority::P0,
        1,
        Utc::now(),
    );
    requirement.status = RequirementStatus::InDevelopment;
    let v1 = requirement_event(&requirement, 1);
    storage.apply_incoming_event(&v1).unwrap();

    // A different event claims the same entity version.
    let mut conflicting = requirement.clone();
    conflicting.status = RequirementStatus::Reopened;
    let mut conflict_event = requirement_event(&conflicting, 1);
    assert_ne!(conflict_event.event_id, v1.event_id);
    conflict_event.actor_id = "operator-b".to_string();
    let outcome = storage.apply_incoming_event(&conflict_event).unwrap();
    assert!(matches!(outcome, ApplyOutcome::Conflict { .. }));
    assert_eq!(storage.open_conflicts().unwrap().len(), 1);

    // Keep local: local status is unchanged.
    let conflict_id = storage.open_conflicts().unwrap()[0].id;
    storage.resolve_conflict(conflict_id, "keep_local").unwrap();
    assert!(storage.open_conflicts().unwrap().is_empty());
    let loaded = storage
        .get_requirement(&project.id, &RequirementId::new("AUTH-001").unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(loaded.status, RequirementStatus::InDevelopment);

    // A second conflict, accepted from the peer this time.
    let mut remote = requirement.clone();
    remote.status = RequirementStatus::ReadyForVerification;
    let remote_event = requirement_event(&remote, 1);
    storage.apply_incoming_event(&remote_event).unwrap();
    let conflict_id = storage.open_conflicts().unwrap()[0].id;
    storage
        .resolve_conflict(conflict_id, "accept_remote")
        .unwrap();
    let loaded = storage
        .get_requirement(&project.id, &RequirementId::new("AUTH-001").unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(loaded.status, RequirementStatus::ReadyForVerification);
}

#[test]
fn peer_directory_sync_exchanges_events_between_two_replicas() {
    let dir = tempfile::tempdir().unwrap();
    let peer_dir = dir.path().join("peer");
    let a = storage();
    let b = storage();
    seed_project(&a);
    seed_project(&b);

    let mut requirement = Requirement::new(
        ProjectId::new("proj-024").unwrap(),
        RequirementId::new("AUTH-001").unwrap(),
        "Login",
        Priority::P0,
        1,
        Utc::now(),
    );
    requirement.status = RequirementStatus::InDevelopment;
    a.enqueue_event(&requirement_event(&requirement, 1))
        .unwrap();

    let report_a = a.sync_with_peer(&peer_dir, "operator-a").unwrap();
    assert_eq!(report_a.exported, 1);

    let report_b = b.sync_with_peer(&peer_dir, "operator-b").unwrap();
    assert_eq!(report_b.applied, 1);
    assert!(b
        .get_requirement(
            &ProjectId::new("proj-024").unwrap(),
            &RequirementId::new("AUTH-001").unwrap()
        )
        .unwrap()
        .is_some());

    // B edits the requirement and sends version 2 back.
    let mut updated = b
        .get_requirement(
            &ProjectId::new("proj-024").unwrap(),
            &RequirementId::new("AUTH-001").unwrap(),
        )
        .unwrap()
        .unwrap();
    updated.status = RequirementStatus::Merged;
    b.enqueue_event(&requirement_event(&updated, 2)).unwrap();
    b.sync_with_peer(&peer_dir, "operator-b").unwrap();
    let report_a = a.sync_with_peer(&peer_dir, "operator-a").unwrap();
    assert_eq!(report_a.applied, 1);

    let final_req = a
        .get_requirement(
            &ProjectId::new("proj-024").unwrap(),
            &RequirementId::new("AUTH-001").unwrap(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(final_req.status, RequirementStatus::Merged);
}

#[test]
fn backups_are_verified_and_restorable_export_is_complete() {
    let storage = storage();
    let project = seed_project(&storage);
    let dir = tempfile::tempdir().unwrap();
    let backup_path = dir.path().join("backup.sqlite3");
    let report = storage.backup_to(&backup_path).unwrap();
    assert!(report.verified);
    assert_eq!(report.integrity, "ok");

    let restored_path = dir.path().join("restored.sqlite3");
    let restored_report = storage.restore_to(&backup_path, &restored_path).unwrap();
    assert!(restored_report.verified);

    let restored = Storage::open(&restored_path).unwrap();
    assert_eq!(restored.schema_version().unwrap(), 15);
    assert!(restored.get_project(&project.id).unwrap().is_some());

    let export_path = dir.path().join("export.json");
    storage.export_json_to(&export_path).unwrap();
    let export: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&export_path).unwrap()).unwrap();
    assert_eq!(export["format"], "poc-export-v1");
    assert_eq!(export["tables"]["projects"].as_array().unwrap().len(), 1);
    assert!(!export.to_string().contains("ghp_"));

    let diagnostics = storage.diagnostics("0.1.0").unwrap();
    assert_eq!(diagnostics.integrity, "ok");
    assert_eq!(diagnostics.counts["projects"], 1);
    let markdown = diagnostics.to_markdown();
    assert!(markdown.contains("Schema version: 15"));
    assert!(!markdown.contains("ghp_"));
}

#[test]
fn verification_evidence_travels_with_synced_status_change() {
    let source = storage();
    let replica = storage();
    seed_project(&source);
    seed_project(&replica);
    let operator = Actor::operator_a();
    let mut requirement = Requirement::new(
        ProjectId::new("proj-024").unwrap(),
        RequirementId::new("AUTH-009").unwrap(),
        "Evidence travels with verification",
        Priority::P0,
        1,
        Utc::now(),
    );
    requirement.status = RequirementStatus::Verified;
    let verification = VerificationRecord {
        id: VerificationId::new("ver-sync-1").unwrap(),
        project_id: requirement.project_id.clone(),
        requirement_id: requirement.id.clone(),
        performed_by: operator.clone(),
        method: VerificationMethod::TestExecution,
        evidence: "cargo test auth::evidence -- 2 passed".to_string(),
        created_at: Utc::now(),
    };
    let event = EventEnvelope::new(
        &operator,
        "requirement",
        requirement.entity_key(),
        "status_changed",
        serde_json::json!({ "snapshot": requirement, "verification": verification }),
        1,
        Utc::now(),
    )
    .for_project("proj-024");

    assert_eq!(
        replica.apply_incoming_event(&event).unwrap(),
        ApplyOutcome::Applied
    );
    let loaded = replica
        .get_requirement(
            &ProjectId::new("proj-024").unwrap(),
            &RequirementId::new("AUTH-009").unwrap(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(loaded.status, RequirementStatus::Verified);
    let verifications = replica
        .list_verifications(
            &ProjectId::new("proj-024").unwrap(),
            &RequirementId::new("AUTH-009").unwrap(),
        )
        .unwrap();
    assert_eq!(verifications.len(), 1);
    assert_eq!(
        verifications[0].evidence,
        "cargo test auth::evidence -- 2 passed"
    );
}

#[test]
fn milestone_queries_are_ordered_by_due_date() {
    use poc_core::domain::{Milestone, MilestoneStatus};
    use poc_core::ids::MilestoneId;

    let storage = storage();
    let project = seed_project(&storage);
    let now = Utc::now();
    let later = Milestone {
        id: MilestoneId::new("ms-later").unwrap(),
        project_id: project.id.clone(),
        title: "Later".to_string(),
        due_at: Some(now + Duration::days(10)),
        status: MilestoneStatus::Open,
        created_at: now,
        updated_at: now,
    };
    let sooner = Milestone {
        id: MilestoneId::new("ms-sooner").unwrap(),
        project_id: project.id.clone(),
        title: "Sooner".to_string(),
        due_at: Some(now + Duration::days(2)),
        status: MilestoneStatus::Open,
        created_at: now,
        updated_at: now,
    };
    storage.upsert_milestone(&later).unwrap();
    storage.upsert_milestone(&sooner).unwrap();
    let upcoming = storage.upcoming_milestones(10).unwrap();
    assert_eq!(upcoming[0].title, "Sooner");
    assert_eq!(upcoming[1].title, "Later");
}

#[test]
fn operator_accounts_and_sessions_round_trip() {
    use chrono::Duration;

    let storage = storage();
    let accounts = storage.list_operator_accounts().unwrap();
    assert_eq!(accounts.len(), 2);
    assert!(accounts.iter().all(|account| !account.password_set()));

    storage
        .set_operator_password("operator-a", "$argon2id$v=19$test-only")
        .unwrap();
    assert!(storage
        .get_operator_account("operator-a")
        .unwrap()
        .unwrap()
        .password_set());

    let expires = Utc::now() + Duration::days(7);
    storage
        .create_session("hash-1", "operator-a", expires)
        .unwrap();
    let session = storage.find_session("hash-1").unwrap().unwrap();
    assert_eq!(session.operator_id, "operator-a");
    assert_eq!(session.expires_at, expires);

    assert_eq!(
        storage.delete_sessions_for_operator("operator-a").unwrap(),
        1
    );
    assert!(storage.find_session("hash-1").unwrap().is_none());

    storage
        .create_session("hash-2", "operator-a", Utc::now() - Duration::hours(1))
        .unwrap();
    assert_eq!(storage.delete_expired_sessions(Utc::now()).unwrap(), 1);
    assert_eq!(storage.session_count().unwrap(), 0);
}

#[test]
fn github_job_queue_claims_retries_and_recovers() {
    let storage = storage();
    let job = storage
        .enqueue_github_job("repository_refresh", None, serde_json::json!({}), 100)
        .unwrap();
    assert_eq!(job.status, poc_storage::GithubJobStatus::Pending);

    let claimed = storage.claim_next_github_job(Utc::now()).unwrap().unwrap();
    assert_eq!(claimed.id, job.id);
    assert_eq!(claimed.status, poc_storage::GithubJobStatus::Running);
    assert_eq!(claimed.attempts, 1);
    assert!(storage.claim_next_github_job(Utc::now()).unwrap().is_none());

    let status = storage
        .retry_github_job(
            &job.id,
            "primary rate limit",
            Utc::now() + Duration::seconds(120),
            false,
        )
        .unwrap();
    assert_eq!(status, poc_storage::GithubJobStatus::Pending);
    // Not ready before run_after.
    assert!(storage.claim_next_github_job(Utc::now()).unwrap().is_none());
    let claimed = storage
        .claim_next_github_job(Utc::now() + Duration::seconds(121))
        .unwrap()
        .unwrap();
    assert_eq!(claimed.attempts, 2);

    storage.complete_github_job(&job.id).unwrap();
    assert_eq!(
        storage.get_github_job(&job.id).unwrap().unwrap().status,
        poc_storage::GithubJobStatus::Done
    );

    // Permanent failures stop retrying.
    let job2 = storage
        .enqueue_github_job("repository_refresh", None, serde_json::json!({}), 100)
        .unwrap();
    storage.claim_next_github_job(Utc::now()).unwrap();
    let status = storage
        .retry_github_job(&job2.id, "bad credentials", Utc::now(), true)
        .unwrap();
    assert_eq!(status, poc_storage::GithubJobStatus::Failed);

    // Crash recovery returns running jobs to pending.
    let job3 = storage
        .enqueue_github_job("repository_refresh", None, serde_json::json!({}), 100)
        .unwrap();
    storage.claim_next_github_job(Utc::now()).unwrap();
    assert_eq!(storage.recover_running_github_jobs().unwrap(), 1);
    assert_eq!(
        storage.get_github_job(&job3.id).unwrap().unwrap().status,
        poc_storage::GithubJobStatus::Pending
    );
}

#[test]
fn dirty_markers_flush_once_and_inbound_events_do_not_echo() {
    let storage = storage();
    let project = seed_project(&storage);
    // The student and project inserts are marked atomically by triggers.
    assert_eq!(storage.dirty_count().unwrap(), 2);
    let recovery = Actor::automation("outbox-recovery");
    assert_eq!(storage.flush_dirty_events(&recovery, 100).unwrap(), 2);
    assert_eq!(storage.dirty_count().unwrap(), 0);
    assert_eq!(storage.outbox_stats().unwrap().pending, 2);
    // Flushing again does not duplicate events.
    assert_eq!(storage.flush_dirty_events(&recovery, 100).unwrap(), 0);

    let requirement = Requirement::new(
        project.id.clone(),
        RequirementId::new("AUTH-001").unwrap(),
        "Login",
        Priority::P0,
        1,
        Utc::now(),
    );
    storage
        .upsert_requirement(&requirement, &Actor::operator_a())
        .unwrap();
    assert_eq!(storage.dirty_count().unwrap(), 1);

    // Applying the inbound snapshot clears the marker instead of echoing it.
    storage
        .apply_incoming_event(&requirement_event(&requirement, 1))
        .unwrap();
    assert_eq!(storage.dirty_count().unwrap(), 0);
    assert_eq!(storage.flush_dirty_events(&recovery, 100).unwrap(), 0);
}

#[test]
fn requirement_sync_keys_do_not_collide_across_projects() {
    let storage = storage();
    let now = Utc::now();
    let operator = Actor::operator_a();
    for project_id in ["proj-1", "proj-2"] {
        let project = Project::new(
            ProjectId::new(project_id).unwrap(),
            format!("Project {project_id}"),
            now,
        );
        storage.upsert_project(&project, &operator).unwrap();
        let requirement = Requirement::new(
            project.id.clone(),
            RequirementId::new("AUTH-001").unwrap(),
            "Login",
            Priority::P0,
            1,
            now,
        );
        storage.upsert_requirement(&requirement, &operator).unwrap();
    }

    storage
        .flush_dirty_events(&Actor::automation("outbox-recovery"), 100)
        .unwrap();
    let requirement_keys: Vec<String> = storage
        .pending_events(100)
        .unwrap()
        .into_iter()
        .filter(|stored| stored.envelope.entity_type == "requirement")
        .map(|stored| stored.envelope.entity_id)
        .collect();
    assert_eq!(requirement_keys.len(), 2);
    assert!(requirement_keys.contains(&"proj-1/AUTH-001".to_string()));
    assert!(requirement_keys.contains(&"proj-2/AUTH-001".to_string()));
}

#[test]
fn activity_records_are_searchable() {
    let storage = storage();
    let project = seed_project(&storage);
    let hits = storage.search("Compiler", 20).unwrap();
    assert!(hits.iter().any(|hit| hit.entity_type == "activity"
        && hit.project_id.as_deref() == Some(project.id.as_str())));
}

#[test]
fn bulk_runs_track_items_retries_and_cancellation() {
    use poc_storage::{BulkItemStatus, BulkRunStatus};

    let storage = storage();
    let now = Utc::now();
    let project_a = Project::new(ProjectId::new("proj-a").unwrap(), "A", now);
    let project_b = Project::new(ProjectId::new("proj-b").unwrap(), "B", now);
    storage
        .upsert_project(&project_a, &Actor::operator_a())
        .unwrap();
    storage
        .upsert_project(&project_b, &Actor::operator_a())
        .unwrap();

    let (run, items) = storage
        .create_bulk_run(
            "checks",
            &[project_a.id.clone(), project_b.id.clone()],
            "operator-a",
        )
        .unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(run.status, BulkRunStatus::Pending);
    assert!(storage.start_bulk_run(&run.id).unwrap());

    let first = storage.claim_next_bulk_item(&run.id).unwrap().unwrap();
    assert_eq!(first.status, BulkItemStatus::Running);
    storage
        .finish_bulk_item(&first.id, BulkItemStatus::Failed, None, Some("boom"))
        .unwrap();
    let second = storage.claim_next_bulk_item(&run.id).unwrap().unwrap();
    storage
        .finish_bulk_item(
            &second.id,
            BulkItemStatus::Succeeded,
            Some(&serde_json::json!({ "runs": 1 })),
            None,
        )
        .unwrap();
    assert!(storage.claim_next_bulk_item(&run.id).unwrap().is_none());

    let progress = storage.bulk_progress(&run.id).unwrap();
    assert_eq!((progress.succeeded, progress.failed), (1, 1));
    assert_eq!(
        storage.finalize_bulk_run(&run.id).unwrap(),
        Some(BulkRunStatus::Failed)
    );

    // Retry requeues only the failed item; successful work is preserved.
    assert_eq!(storage.retry_failed_bulk_items(&run.id).unwrap(), 1);
    let retried = storage.claim_next_bulk_item(&run.id).unwrap().unwrap();
    assert_eq!(retried.id, first.id);
    assert_eq!(retried.attempts, 2);
    storage
        .finish_bulk_item(&retried.id, BulkItemStatus::Succeeded, None, None)
        .unwrap();
    assert_eq!(
        storage.finalize_bulk_run(&run.id).unwrap(),
        Some(BulkRunStatus::Completed)
    );

    // Cancellation marks pending items and prevents further claims.
    let (cancelled_run, _) = storage
        .create_bulk_run("checks", std::slice::from_ref(&project_a.id), "operator-a")
        .unwrap();
    storage.cancel_bulk_run(&cancelled_run.id).unwrap();
    assert_eq!(
        storage
            .get_bulk_run(&cancelled_run.id)
            .unwrap()
            .unwrap()
            .status,
        BulkRunStatus::Cancelled
    );
    assert!(storage
        .claim_next_bulk_item(&cancelled_run.id)
        .unwrap()
        .is_none());
}

#[test]
fn notifications_can_be_created_listed_and_marked_read() {
    let storage = storage();
    let notification = storage
        .create_notification("test", "Hello", "Body", None)
        .unwrap();
    assert_eq!(storage.unread_notification_count().unwrap(), 1);
    assert_eq!(storage.list_notifications(true, 10).unwrap().len(), 1);
    assert!(storage.mark_notification_read(&notification.id).unwrap());
    assert_eq!(storage.unread_notification_count().unwrap(), 0);
    assert!(!storage.mark_notification_read(&notification.id).unwrap());

    storage
        .create_notification("test", "Second", "Body", None)
        .unwrap();
    assert_eq!(storage.mark_all_notifications_read().unwrap(), 1);
    assert_eq!(storage.unread_notification_count().unwrap(), 0);
}

#[test]
fn diagnostic_bundles_are_written_with_secrets_redacted() {
    let storage = storage();
    let project = seed_project(&storage);
    let mut record = storage.get_project(&project.id).unwrap().unwrap();
    record.notes = "token ghp_abcdefghijklmnopqrstuvwxyz0123456789".to_string();
    storage
        .upsert_project(&record, &Actor::operator_a())
        .unwrap();

    let directory = tempfile::tempdir().unwrap();
    let files = storage
        .write_diagnostic_bundle(directory.path(), "0.1.0")
        .unwrap();
    assert!(files.len() >= 4);
    for file in files {
        let content = std::fs::read_to_string(&file).unwrap();
        assert!(
            !content.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
            "{} leaked a token",
            file.display()
        );
    }
}

#[test]
fn registry_bundles_round_trip_with_dry_run_and_overwrite() {
    let source = storage();
    let project = seed_project(&source);
    let bundle = source.export_registry().unwrap();
    assert_eq!(bundle.format, "poc-registry-v1");
    assert_eq!(bundle.projects.len(), 1);

    let directory = tempfile::tempdir().unwrap();
    let target = Storage::open(directory.path().join("target.sqlite3")).unwrap();
    target.migrate().unwrap();

    let dry = target
        .import_registry(&bundle, poc_storage::ImportMode::Merge, true)
        .unwrap();
    assert_eq!(dry.students.created, 1);
    assert_eq!(dry.projects.created, 1);
    assert!(target.list_projects(false).unwrap().is_empty());

    let applied = target
        .import_registry(&bundle, poc_storage::ImportMode::Merge, false)
        .unwrap();
    assert_eq!(applied.projects.created, 1);
    assert!(target.get_project(&project.id).unwrap().is_some());

    let again = target
        .import_registry(&bundle, poc_storage::ImportMode::Merge, false)
        .unwrap();
    assert_eq!(again.projects.skipped, 1);

    let mut renamed = bundle.clone();
    renamed.projects[0].name = "Renamed project".to_string();
    let overwrite = target
        .import_registry(&renamed, poc_storage::ImportMode::Overwrite, false)
        .unwrap();
    assert_eq!(overwrite.projects.updated, 1);
    assert_eq!(
        target.get_project(&project.id).unwrap().unwrap().name,
        "Renamed project"
    );
}

#[test]
fn prd_revisions_notify_when_existing_requirements_change() {
    let storage = storage();
    let project = seed_project(&storage);
    let operator = Actor::operator_a();

    storage
        .save_prd_version(
            &project.id,
            "### 7.1 A\n\n**Priority: P0**\n\nold\n",
            &operator,
        )
        .unwrap();
    assert_eq!(storage.unread_notification_count().unwrap(), 0);

    storage
        .save_prd_version(
            &project.id,
            "### 7.1 A\n\n**Priority: P0**\n\nnew\n",
            &operator,
        )
        .unwrap();
    let notifications = storage.list_notifications(true, 10).unwrap();
    assert_eq!(notifications.len(), 1);
    assert!(notifications[0].body.contains("REQ-7.1"));

    // Added-only revisions do not notify about *existing* requirement changes.
    storage
        .save_prd_version(
            &project.id,
            "### 7.1 A\n\n**Priority: P0**\n\nnew\n\n### 7.9 B\n\n**Priority: P2**\n\nadded\n",
            &operator,
        )
        .unwrap();
    assert_eq!(storage.list_notifications(true, 10).unwrap().len(), 1);
}

#[test]
fn student_github_identity_is_verified_and_audited() {
    use poc_core::domain::GithubAuthorizationState;

    let storage = storage();
    let now = Utc::now();
    let student = Student::new(StudentId::new("student-024").unwrap(), "Ada", now);
    storage
        .upsert_student(&student, &Actor::operator_a())
        .unwrap();
    let operator = Actor::operator_a();

    let updated = storage
        .set_student_github_identity(
            &student.id,
            Some("ada-gh"),
            Some("424242"),
            Some("https://github.com/ada-gh"),
            GithubAuthorizationState::Authorized,
            &operator,
            Some("initial verification"),
            false,
        )
        .unwrap();
    assert_eq!(updated.github_account_id.as_deref(), Some("424242"));
    assert_eq!(updated.github_username.as_deref(), Some("ada-gh"));
    assert_eq!(
        storage.student_github_history(&student.id).unwrap().len(),
        1
    );

    // A username change is safe and audited.
    storage
        .set_student_github_identity(
            &student.id,
            Some("ada-renamed"),
            Some("424242"),
            Some("https://github.com/ada-renamed"),
            GithubAuthorizationState::Authorized,
            &operator,
            Some("username change"),
            false,
        )
        .unwrap();
    assert_eq!(
        storage.student_github_history(&student.id).unwrap().len(),
        2
    );

    // Rebinding to a different numeric account requires explicit confirmation.
    let reassign = storage.set_student_github_identity(
        &student.id,
        Some("someone-else"),
        Some("999999"),
        None,
        GithubAuthorizationState::Pending,
        &operator,
        Some("wrong account"),
        false,
    );
    assert!(reassign.is_err());
    storage
        .set_student_github_identity(
            &student.id,
            Some("someone-else"),
            Some("999999"),
            None,
            GithubAuthorizationState::Pending,
            &operator,
            Some("confirmed reassignment"),
            true,
        )
        .unwrap();
    assert_eq!(
        storage.student_github_history(&student.id).unwrap().len(),
        3
    );
    let identity = storage
        .student_github_identity(&student.id)
        .unwrap()
        .unwrap();
    assert_eq!(identity.account_id.as_deref(), Some("999999"));
    assert_eq!(
        identity.authorization_state,
        GithubAuthorizationState::Pending
    );
}

#[test]
fn device_and_actor_attribution_survive_replication() {
    let source = storage();
    let replica = storage();
    let now = Utc::now();
    let student = Student::new(StudentId::new("student-1").unwrap(), "Ada", now);
    let event = EventEnvelope::new(
        &Actor::operator_a(),
        "student",
        student.id.as_str(),
        "upserted",
        serde_json::json!({ "snapshot": student }),
        1,
        now,
    )
    .with_device("device-a");

    source.enqueue_event(&event).unwrap();
    let pending = source.pending_events(10).unwrap();
    assert_eq!(pending[0].envelope.device_id.as_deref(), Some("device-a"));
    assert_eq!(pending[0].envelope.actor_id, "operator-a");

    replica.apply_incoming_event(&event).unwrap();
    let inbox = replica.inbox_event(&event.event_id).unwrap().unwrap();
    assert_eq!(inbox.actor_id, "operator-a");
    assert_eq!(inbox.device_id.as_deref(), Some("device-a"));

    // Pre-v13 events without the optional field remain readable.
    let mut legacy = serde_json::to_value(&event).unwrap();
    legacy.as_object_mut().unwrap().remove("device_id");
    let legacy_event: EventEnvelope = serde_json::from_value(legacy).unwrap();
    assert!(legacy_event.device_id.is_none());
}

#[test]
fn browser_profile_metadata_replication_is_device_scoped() {
    let source = storage();
    let replica = storage();
    let student = Student::new(
        StudentId::new("student-browser-sync").unwrap(),
        "Ada",
        Utc::now(),
    );
    source
        .upsert_student(&student, &Actor::operator_a())
        .unwrap();
    replica
        .upsert_student(&student, &Actor::operator_a())
        .unwrap();
    source
        .upsert_browser_profile(
            &student.id,
            Some("424242"),
            "device-a",
            "device-a-student-browser-sync",
            "closed",
        )
        .unwrap();
    let confirmed = source
        .confirm_browser_session(&student.id, "device-a", "signed_in", "operator-a")
        .unwrap();
    let event = EventEnvelope::new(
        &Actor::operator_a(),
        "browser_profile",
        student.id.as_str(),
        "session_confirmed",
        serde_json::json!({ "snapshot": confirmed }),
        1,
        Utc::now(),
    )
    .with_device("device-a");

    // A replica with no local profile row accepts the event but creates no
    // launchable profile and no cross-device directory reference.
    assert_eq!(
        replica.apply_incoming_event(&event).unwrap(),
        ApplyOutcome::Applied
    );
    assert!(replica
        .browser_profile(&student.id, "device-a")
        .unwrap()
        .is_none());

    // An existing local row for the same device receives only metadata.
    replica
        .upsert_browser_profile(
            &student.id,
            None,
            "device-a",
            "device-a-student-browser-sync",
            "closed",
        )
        .unwrap();
    let mut follow_up = event.clone();
    follow_up.event_id = uuid::Uuid::new_v4().to_string();
    follow_up.entity_version = 2;
    assert_eq!(
        replica.apply_incoming_event(&follow_up).unwrap(),
        ApplyOutcome::Applied
    );
    let updated = replica
        .browser_profile(&student.id, "device-a")
        .unwrap()
        .unwrap();
    assert_eq!(updated.confirmed_session_state, "signed_in");
    assert_eq!(updated.session_confirmed_by.as_deref(), Some("operator-a"));
    assert_eq!(updated.local_profile_key, "device-a-student-browser-sync");
    assert_eq!(updated.status, "closed");
}

#[test]
fn compaction_removes_only_old_synced_outbox_rows() {
    let storage = storage();
    seed_project(&storage);
    let recovery = Actor::automation("outbox-recovery");
    storage.flush_dirty_events(&recovery, 100).unwrap();
    let ids: Vec<String> = storage
        .pending_events(1)
        .unwrap()
        .into_iter()
        .map(|e| e.envelope.event_id)
        .collect();
    storage.mark_events_synced(&ids).unwrap();
    // Too recent: kept. Older cutoff passed: removed. Unsynced row always kept.
    assert_eq!(storage.compact_synced_outbox(Utc::now() - chrono::Duration::days(30)).unwrap(), 0);
    assert_eq!(storage.compact_synced_outbox(Utc::now() + chrono::Duration::days(1)).unwrap(), 1);
    assert_eq!(storage.outbox_stats().unwrap().pending, 1);
}

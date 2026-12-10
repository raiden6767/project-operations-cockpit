use crate::browser_profiles::BrowserProfile;
use crate::db::{parse_time, Storage};
use crate::error::{Result, StorageError};
use crate::models::{OutboxStats, StoredEvent, SyncConflict};
use crate::registry::{conv_err, parse_actor_type, parse_enum};
use crate::support::{index_entity, record_activity};
use chrono::{DateTime, Utc};
use poc_core::actions::ActionItem;
use poc_core::activity::ActivityEvent;
use poc_core::actors::Actor;
use poc_core::domain::{HandoffNote, Project, Student};
use poc_core::events::{ApplyOutcome, EventEnvelope};
use poc_core::ids::ProjectId;
use poc_core::requirements::{Requirement, VerificationRecord};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::de::DeserializeOwned;
use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub exported: usize,
    pub applied: usize,
    pub duplicates: usize,
    pub queued: usize,
    pub conflicts: usize,
}

fn event_actor(envelope: &EventEnvelope) -> Actor {
    Actor {
        id: envelope.actor_id.clone(),
        actor_type: envelope.actor_type,
        display_name: envelope.actor_id.clone(),
    }
}

fn snapshot<T: DeserializeOwned>(envelope: &EventEnvelope) -> Result<T> {
    let value = envelope
        .payload
        .get("snapshot")
        .ok_or_else(|| StorageError::Corrupt("event payload has no `snapshot`".to_string()))?
        .clone();
    serde_json::from_value(value).map_err(StorageError::Json)
}

fn current_version(conn: &Connection, entity_type: &str, entity_id: &str) -> Result<i64> {
    Ok(conn
        .query_row(
            "SELECT version FROM entity_versions WHERE entity_type = ?1 AND entity_id = ?2",
            params![entity_type, entity_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

fn set_version(conn: &Connection, entity_type: &str, entity_id: &str, version: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO entity_versions (entity_type, entity_id, version) VALUES (?1, ?2, ?3)
         ON CONFLICT(entity_type, entity_id) DO UPDATE SET version = excluded.version",
        params![entity_type, entity_id, version],
    )?;
    Ok(())
}

fn record_sync_activity(conn: &Connection, envelope: &EventEnvelope) -> Result<()> {
    let activity = ActivityEvent::new(
        event_actor(envelope),
        envelope.entity_type.clone(),
        envelope.entity_id.clone(),
        "sync_applied",
        format!(
            "Applied synchronized event {} for {} {} (v{})",
            envelope.event_id, envelope.entity_type, envelope.entity_id, envelope.entity_version
        ),
        Utc::now(),
    )
    .with_payload(serde_json::json!({
        "event_id": envelope.event_id,
        "operation": envelope.operation,
        "entity_version": envelope.entity_version,
    }));
    let activity = match &envelope.project_id {
        Some(project_id) => activity.for_project(ProjectId::new(project_id.clone())?),
        None => activity,
    };
    record_activity(conn, &activity)
}

/// Writes a synchronized entity snapshot into the local replica. This is
/// deliberately limited to the replicated operational entities.
fn apply_snapshot(conn: &Connection, envelope: &EventEnvelope) -> Result<()> {
    match envelope.entity_type.as_str() {
        "student" => {
            let student: Student = snapshot(envelope)?;
            conn.execute(
                "INSERT INTO students
                    (id, display_name, alias, contact_ref, notes, archived, github_username,
                     github_account_id, github_profile_url, github_authorization_state,
                     github_last_checked_at, created_at, updated_at, intake_status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                 ON CONFLICT(id) DO UPDATE SET
                    display_name = excluded.display_name, alias = excluded.alias,
                    contact_ref = excluded.contact_ref, notes = excluded.notes,
                    archived = excluded.archived, github_username = excluded.github_username,
                    github_account_id = excluded.github_account_id,
                    github_profile_url = excluded.github_profile_url,
                    github_authorization_state = excluded.github_authorization_state,
                    github_last_checked_at = excluded.github_last_checked_at,
                    intake_status = excluded.intake_status,
                    updated_at = excluded.updated_at",
                params![
                    student.id.as_str(),
                    student.display_name,
                    student.alias,
                    student.contact_ref,
                    student.notes,
                    crate::db::bool_to_int(student.archived),
                    student.github_username,
                    student.github_account_id,
                    student.github_profile_url,
                    student.github_authorization_state.as_str(),
                    student.github_last_checked_at.map(|t| t.to_rfc3339()),
                    student.created_at.to_rfc3339(),
                    student.updated_at.to_rfc3339(),
                    student.intake_status
                ],
            )?;
            index_entity(
                conn,
                "student",
                student.id.as_str(),
                None,
                &student.display_name,
                &format!(
                    "{} {}",
                    student.alias.as_deref().unwrap_or_default(),
                    student.notes
                ),
            )?;
        }
        "project" => {
            let project: Project = snapshot(envelope)?;
            conn.execute(
                "INSERT INTO projects
                    (id, name, description, status, owner_id, reviewer_id, tech_stack, notes,
                     archived, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name, description = excluded.description,
                    status = excluded.status, owner_id = excluded.owner_id,
                    reviewer_id = excluded.reviewer_id, tech_stack = excluded.tech_stack,
                    notes = excluded.notes, archived = excluded.archived,
                    updated_at = excluded.updated_at",
                params![
                    project.id.as_str(),
                    project.name,
                    project.description,
                    project.status.as_str(),
                    project.owner_id,
                    project.reviewer_id,
                    serde_json::to_string(&project.tech_stack)?,
                    project.notes,
                    crate::db::bool_to_int(project.archived),
                    project.created_at.to_rfc3339(),
                    project.updated_at.to_rfc3339()
                ],
            )?;
            conn.execute(
                "DELETE FROM project_students WHERE project_id = ?1",
                [project.id.as_str()],
            )?;
            for student_id in &project.student_ids {
                conn.execute(
                    "INSERT INTO project_students (project_id, student_id) VALUES (?1, ?2)",
                    params![project.id.as_str(), student_id.as_str()],
                )?;
            }
            index_entity(
                conn,
                "project",
                project.id.as_str(),
                Some(project.id.as_str()),
                &project.name,
                &format!(
                    "{} {} {}",
                    project.description,
                    project.tech_stack.join(" "),
                    project.notes
                ),
            )?;
        }
        "requirement" => {
            let requirement: Requirement = snapshot(envelope)?;
            let previous_status: Option<String> = conn
                .query_row(
                    "SELECT status FROM requirements WHERE project_id = ?1 AND id = ?2",
                    params![requirement.project_id.as_str(), requirement.id.as_str()],
                    |row| row.get(0),
                )
                .optional()?;
            conn.execute(
                "INSERT INTO requirements
                    (project_id, id, title, description, priority, status, prd_version,
                     notes, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(project_id, id) DO UPDATE SET
                    title = excluded.title, description = excluded.description,
                    priority = excluded.priority, status = excluded.status,
                    prd_version = excluded.prd_version, notes = excluded.notes,
                    updated_at = excluded.updated_at",
                params![
                    requirement.project_id.as_str(),
                    requirement.id.as_str(),
                    requirement.title,
                    requirement.description,
                    requirement.priority.as_str(),
                    requirement.status.as_str(),
                    requirement.prd_version,
                    requirement.notes,
                    requirement.created_at.to_rfc3339(),
                    requirement.updated_at.to_rfc3339()
                ],
            )?;
            if previous_status.as_deref() != Some(requirement.status.as_str()) {
                conn.execute(
                    "INSERT INTO requirement_history
                        (project_id, requirement_id, from_status, to_status, actor_id,
                         actor_type, evidence, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        requirement.project_id.as_str(),
                        requirement.id.as_str(),
                        previous_status.unwrap_or_else(|| "not_started".to_string()),
                        requirement.status.as_str(),
                        envelope.actor_id,
                        envelope.actor_type.as_str(),
                        format!("synchronized event {}", envelope.event_id),
                        Utc::now().to_rfc3339()
                    ],
                )?;
            }
            // Verification evidence travels with the status change so a
            // peer never shows `verified` without the evidence attached.
            if let Some(value) = envelope.payload.get("verification") {
                if !value.is_null() {
                    let verification: VerificationRecord = serde_json::from_value(value.clone())?;
                    conn.execute(
                        "INSERT OR IGNORE INTO verification_records
                            (id, project_id, requirement_id, performed_by_id, performed_by_type,
                             performed_by_name, method, evidence, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![
                            verification.id.as_str(),
                            verification.project_id.as_str(),
                            verification.requirement_id.as_str(),
                            verification.performed_by.id,
                            verification.performed_by.actor_type.as_str(),
                            verification.performed_by.display_name,
                            verification.method.as_str(),
                            verification.evidence,
                            verification.created_at.to_rfc3339(),
                        ],
                    )?;
                }
            }
            index_entity(
                conn,
                "requirement",
                requirement.id.as_str(),
                Some(requirement.project_id.as_str()),
                &format!("{} {}", requirement.id, requirement.title),
                &format!("{} {}", requirement.description, requirement.notes),
            )?;
        }
        "action_item" => {
            let action: ActionItem = snapshot(envelope)?;
            conn.execute(
                "INSERT INTO action_items
                    (id, project_id, title, detail, source, severity, status, assigned_to,
                     created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                    title = excluded.title, detail = excluded.detail,
                    severity = excluded.severity, status = excluded.status,
                    assigned_to = excluded.assigned_to, updated_at = excluded.updated_at",
                params![
                    action.id.as_str(),
                    action.project_id.as_str(),
                    action.title,
                    action.detail,
                    action.source,
                    action.severity.as_str(),
                    action.status.as_str(),
                    action.assigned_to,
                    action.created_at.to_rfc3339(),
                    action.updated_at.to_rfc3339()
                ],
            )?;
            index_entity(
                conn,
                "action",
                action.id.as_str(),
                Some(action.project_id.as_str()),
                &action.title,
                &action.detail,
            )?;
        }
        "note" => {
            let note: HandoffNote = snapshot(envelope)?;
            conn.execute(
                "INSERT INTO handoff_notes
                    (id, project_id, author_id, author_type, author_name, inspected, found,
                     action_taken, unresolved, next_step, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                    found = excluded.found, action_taken = excluded.action_taken,
                    unresolved = excluded.unresolved, next_step = excluded.next_step",
                params![
                    note.id.as_str(),
                    note.project_id.as_str(),
                    note.author.id,
                    note.author.actor_type.as_str(),
                    note.author.display_name,
                    note.inspected,
                    note.found,
                    note.action_taken,
                    note.unresolved,
                    note.next_step,
                    note.created_at.to_rfc3339()
                ],
            )?;
            index_entity(
                conn,
                "note",
                note.id.as_str(),
                Some(note.project_id.as_str()),
                &format!("Handoff: {}", note.found),
                &format!(
                    "{} {} {} {}",
                    note.inspected, note.action_taken, note.unresolved, note.next_step
                ),
            )?;
        }
        "browser_profile" => {
            let profile: BrowserProfile = snapshot(envelope)?;
            // Only already-present local metadata may change. A remote device
            // must never create a launchable profile or an incomplete student
            // row: the profile directory stays local to its own device.
            let has_local_row: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM browser_profiles
                  WHERE student_id = ?1 AND operator_device_id = ?2)",
                params![profile.student_id.as_str(), profile.operator_device_id],
                |row| row.get(0),
            )?;
            if has_local_row {
                conn.execute(
                    "UPDATE browser_profiles
                     SET status = ?3, confirmed_session_state = ?4,
                         session_confirmed_by = ?5, session_confirmed_at = ?6,
                         updated_at = ?7
                     WHERE student_id = ?1 AND operator_device_id = ?2",
                    params![
                        profile.student_id.as_str(),
                        profile.operator_device_id,
                        profile.status,
                        profile.confirmed_session_state,
                        profile.session_confirmed_by,
                        profile.session_confirmed_at.map(|time| time.to_rfc3339()),
                        profile.updated_at.to_rfc3339(),
                    ],
                )?;
            }
        }
        other => return Err(StorageError::UnsupportedEntity(other.to_string())),
    }
    // Applying an inbound event must not create a dirty marker (no echo).
    conn.execute(
        "DELETE FROM sync_dirty WHERE entity_type = ?1 AND entity_id = ?2",
        params![envelope.entity_type, envelope.entity_id],
    )?;
    Ok(())
}

fn drain_pending(conn: &Connection, entity_type: &str, entity_id: &str) -> Result<usize> {
    let mut applied = 0;
    loop {
        let version = current_version(conn, entity_type, entity_id)?;
        let next: Option<(String, String)> = conn
            .query_row(
                "SELECT event_id, envelope FROM event_pending
                 WHERE entity_type = ?1 AND entity_id = ?2 AND entity_version = ?3
                 ORDER BY entity_version LIMIT 1",
                params![entity_type, entity_id, version + 1],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((event_id, envelope_json)) = next else {
            break;
        };
        let envelope: EventEnvelope = serde_json::from_str(&envelope_json)?;
        apply_snapshot(conn, &envelope)?;
        set_version(conn, entity_type, entity_id, envelope.entity_version)?;
        conn.execute(
            "INSERT OR IGNORE INTO event_inbox
                (event_id, entity_type, entity_id, entity_version, payload, applied_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                event_id,
                entity_type,
                entity_id,
                envelope.entity_version,
                envelope_json,
                Utc::now().to_rfc3339()
            ],
        )?;
        conn.execute("DELETE FROM event_pending WHERE event_id = ?1", [&event_id])?;
        record_sync_activity(conn, &envelope)?;
        applied += 1;
    }
    Ok(applied)
}

fn apply_event_tx(conn: &Connection, envelope: &EventEnvelope) -> Result<ApplyOutcome> {
    envelope.validate()?;
    let seen: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM event_inbox WHERE event_id = ?1)",
        [&envelope.event_id],
        |row| row.get(0),
    )?;
    if seen {
        return Ok(ApplyOutcome::Duplicate);
    }

    let local_version = current_version(conn, &envelope.entity_type, &envelope.entity_id)?;

    if envelope.entity_version == local_version + 1 {
        apply_snapshot(conn, envelope)?;
        set_version(
            conn,
            &envelope.entity_type,
            &envelope.entity_id,
            envelope.entity_version,
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO event_inbox
                (event_id, entity_type, entity_id, entity_version, payload, applied_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                envelope.event_id,
                envelope.entity_type,
                envelope.entity_id,
                envelope.entity_version,
                serde_json::to_string(envelope)?,
                Utc::now().to_rfc3339()
            ],
        )?;
        record_sync_activity(conn, envelope)?;
        drain_pending(conn, &envelope.entity_type, &envelope.entity_id)?;
        return Ok(ApplyOutcome::Applied);
    }

    if envelope.entity_version <= local_version {
        let existing_conflict: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_conflicts
             WHERE incoming_event_id = ?1 AND status = 'open')",
            [&envelope.event_id],
            |row| row.get(0),
        )?;
        if !existing_conflict {
            conn.execute(
                "INSERT INTO sync_conflicts
                    (entity_type, entity_id, local_version, incoming_version,
                     incoming_event_id, payload, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'open', ?7)",
                params![
                    envelope.entity_type,
                    envelope.entity_id,
                    local_version,
                    envelope.entity_version,
                    envelope.event_id,
                    serde_json::to_string(envelope)?,
                    Utc::now().to_rfc3339()
                ],
            )?;
            conn.execute(
                "INSERT INTO notifications (id, kind, title, body, project_id, created_at)
                 VALUES (?1, 'sync_conflict', ?2, ?3, ?4, ?5)",
                params![
                    format!("ntf-{}", uuid::Uuid::new_v4().simple()),
                    format!(
                        "Sync conflict: {} {}",
                        envelope.entity_type, envelope.entity_id
                    ),
                    "Concurrent edits need a manual decision in Automations.",
                    envelope.project_id,
                    Utc::now().to_rfc3339()
                ],
            )?;
        }
        return Ok(ApplyOutcome::Conflict {
            local_version,
            incoming_version: envelope.entity_version,
        });
    }

    conn.execute(
        "INSERT OR IGNORE INTO event_pending
            (event_id, entity_type, entity_id, entity_version, envelope, received_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            envelope.event_id,
            envelope.entity_type,
            envelope.entity_id,
            envelope.entity_version,
            serde_json::to_string(envelope)?,
            Utc::now().to_rfc3339()
        ],
    )?;
    Ok(ApplyOutcome::QueuedOutOfOrder {
        expected: local_version + 1,
        received: envelope.entity_version,
    })
}

fn row_to_stored_event(row: &Row<'_>) -> rusqlite::Result<StoredEvent> {
    let device_id: Option<String> = row.get(12)?;
    let synced: Option<String> = row.get(13)?;
    Ok(StoredEvent {
        seq: row.get(0)?,
        envelope: EventEnvelope {
            event_id: row.get(1)?,
            project_id: row.get(2)?,
            actor_id: row.get(3)?,
            actor_type: parse_enum(row.get(4)?, parse_actor_type, "actor type")?,
            entity_type: row.get(5)?,
            entity_id: row.get(6)?,
            operation: row.get(7)?,
            payload: serde_json::from_str(&row.get::<_, String>(8)?).map_err(conv_err)?,
            entity_version: row.get(9)?,
            schema_version: row.get(10)?,
            created_at: parse_time(&row.get::<_, String>(11)?).map_err(conv_err)?,
            device_id,
        },
        synced: synced.is_some(),
    })
}

impl Storage {
    /// Records a locally produced event in the durable outbox and advances the
    /// local entity version so concurrent peer edits are detected.
    pub fn enqueue_event(&self, envelope: &EventEnvelope) -> Result<i64> {
        envelope.validate()?;
        let mut conn = self.conn()?;
        let tx = conn.transaction()?;
        let seq = Self::enqueue_event_tx(&tx, envelope)?;
        tx.commit()?;
        Ok(seq)
    }

    fn enqueue_event_tx(conn: &Connection, envelope: &EventEnvelope) -> Result<i64> {
        let existing: Option<i64> = conn
            .query_row(
                "SELECT seq FROM event_outbox WHERE event_id = ?1",
                [&envelope.event_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(seq) = existing {
            return Ok(seq);
        }
        conn.execute(
            "INSERT INTO event_outbox
                (event_id, project_id, actor_id, actor_type, entity_type, entity_id,
                 operation, payload, entity_version, schema_version, created_at, device_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                envelope.event_id,
                envelope.project_id,
                envelope.actor_id,
                envelope.actor_type.as_str(),
                envelope.entity_type,
                envelope.entity_id,
                envelope.operation,
                serde_json::to_string(&envelope.payload)?,
                envelope.entity_version,
                envelope.schema_version,
                envelope.created_at.to_rfc3339(),
                envelope.device_id
            ],
        )?;
        let seq = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO entity_versions (entity_type, entity_id, version) VALUES (?1, ?2, ?3)
             ON CONFLICT(entity_type, entity_id)
             DO UPDATE SET version = MAX(entity_versions.version, excluded.version)",
            params![
                envelope.entity_type,
                envelope.entity_id,
                envelope.entity_version
            ],
        )?;
        // The change is now journaled: clear its dirty marker atomically.
        conn.execute(
            "DELETE FROM sync_dirty WHERE entity_type = ?1 AND entity_id = ?2",
            params![envelope.entity_type, envelope.entity_id],
        )?;
        Ok(seq)
    }

    /// Reads the current replicated entity as a JSON snapshot.
    pub fn read_sync_snapshot(&self, entity_type: &str, entity_id: &str) -> Result<Option<Value>> {
        let conn = self.conn()?;
        Self::read_sync_snapshot_conn(&conn, entity_type, entity_id)
    }

    fn read_sync_snapshot_conn(
        conn: &Connection,
        entity_type: &str,
        entity_id: &str,
    ) -> Result<Option<Value>> {
        let value = match entity_type {
            "student" => crate::registry::load_student(conn, entity_id)?
                .map(serde_json::to_value)
                .transpose()?,
            "project" => crate::registry::load_project(conn, entity_id)?
                .map(serde_json::to_value)
                .transpose()?,
            "requirement" => {
                let (project_id, requirement_id) = entity_id.split_once('/').ok_or_else(|| {
                    StorageError::Corrupt(format!(
                        "requirement sync key must be project/requirement: {entity_id}"
                    ))
                })?;
                crate::requirements::load_requirement(conn, project_id, requirement_id)?
                    .map(serde_json::to_value)
                    .transpose()?
            }
            "action_item" => crate::queue::load_action(conn, entity_id)?
                .map(serde_json::to_value)
                .transpose()?,
            "note" => crate::queue::load_note(conn, entity_id)?
                .map(serde_json::to_value)
                .transpose()?,
            _ => None,
        };
        Ok(value)
    }

    pub fn dirty_count(&self) -> Result<i64> {
        let conn = self.conn()?;
        Ok(conn.query_row("SELECT COUNT(*) FROM sync_dirty", [], |row| row.get(0))?)
    }

    /// Atomically converts dirty markers into outbox events with the current
    /// entity snapshot. Runs at startup and periodically, so a committed local
    /// change is never silently missing from synchronization even if the
    /// process died between a mutation and its immediate event record.
    pub fn flush_dirty_events(&self, actor: &Actor, limit: usize) -> Result<usize> {
        let mut conn = self.conn()?;
        let tx = conn.transaction()?;
        let rows: Vec<(String, String, Option<String>)> = {
            let mut stmt = tx.prepare(
                "SELECT entity_type, entity_id, project_id FROM sync_dirty
                 ORDER BY changed_at LIMIT ?1",
            )?;
            let mapped = stmt.query_map([limit as i64], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut flushed = 0;
        for (entity_type, entity_id, project_id) in rows {
            let Some(snapshot) = Self::read_sync_snapshot_conn(&tx, &entity_type, &entity_id)?
            else {
                // The entity was deleted; nothing to synchronize.
                tx.execute(
                    "DELETE FROM sync_dirty WHERE entity_type = ?1 AND entity_id = ?2",
                    params![entity_type, entity_id],
                )?;
                continue;
            };
            let version = current_version(&tx, &entity_type, &entity_id)? + 1;
            let envelope = EventEnvelope::new(
                actor,
                entity_type.as_str(),
                entity_id.as_str(),
                "recovered_change",
                serde_json::json!({ "snapshot": snapshot }),
                version,
                Utc::now(),
            );
            let envelope = match project_id {
                Some(project) => envelope.for_project(project),
                None => envelope,
            };
            Self::enqueue_event_tx(&tx, &envelope)?;
            flushed += 1;
        }
        tx.commit()?;
        Ok(flushed)
    }

    pub fn pending_events(&self, limit: usize) -> Result<Vec<StoredEvent>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT seq, event_id, project_id, actor_id, actor_type, entity_type, entity_id,
                    operation, payload, entity_version, schema_version, created_at, device_id,
                    synced_at
             FROM event_outbox WHERE synced_at IS NULL ORDER BY seq LIMIT ?1",
        )?;
        let events = stmt
            .query_map([limit as i64], row_to_stored_event)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(events)
    }

    /// The next event version for an entity, used when recording a local change.
    pub fn next_entity_version(&self, entity_type: &str, entity_id: &str) -> Result<i64> {
        let conn = self.conn()?;
        Ok(current_version(&conn, entity_type, entity_id)? + 1)
    }

    pub fn entity_version(&self, entity_type: &str, entity_id: &str) -> Result<i64> {
        let conn = self.conn()?;
        current_version(&conn, entity_type, entity_id)
    }

    /// Whether an event has already passed through this replica's outbox or
    /// inbox. Used to avoid re-applying our own replayed relay events.
    pub fn event_seen(&self, event_id: &str) -> Result<bool> {
        let conn = self.conn()?;
        Ok(conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM event_outbox WHERE event_id = ?1
                UNION SELECT 1 FROM event_inbox WHERE event_id = ?1
             )",
            [event_id],
            |row| row.get(0),
        )?)
    }

    /// Reads an applied event back from the inbox (used for attribution tests
    /// and diagnostics).
    pub fn inbox_event(&self, event_id: &str) -> Result<Option<EventEnvelope>> {
        let conn = self.conn()?;
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload FROM event_inbox WHERE event_id = ?1",
                [event_id],
                |row| row.get(0),
            )
            .optional()?;
        match payload {
            Some(payload) => Ok(Some(serde_json::from_str(&payload)?)),
            None => Ok(None),
        }
    }

    pub fn mark_events_synced(&self, event_ids: &[String]) -> Result<usize> {
        let mut conn = self.conn()?;
        let tx = conn.transaction()?;
        let mut marked = 0;
        for event_id in event_ids {
            marked += tx.execute(
                "UPDATE event_outbox SET synced_at = ?2 WHERE event_id = ?1 AND synced_at IS NULL",
                params![event_id, Utc::now().to_rfc3339()],
            )?;
        }
        tx.commit()?;
        Ok(marked)
    }

    /// Deletes outbox rows that were synced before `cutoff`. Entity versions live in
    /// `entity_versions`, so only the replay-dedup record for old events is lost.
    // ponytail: age-only retention; add a per-peer ack check if peers can lag past it.
    pub fn compact_synced_outbox(&self, cutoff: DateTime<Utc>) -> Result<usize> {
        let conn = self.conn()?;
        Ok(conn.execute(
            "DELETE FROM event_outbox WHERE synced_at IS NOT NULL AND synced_at < ?1",
            [cutoff.to_rfc3339()],
        )?)
    }

    pub fn outbox_stats(&self) -> Result<OutboxStats> {
        let conn = self.conn()?;
        let pending: i64 = conn.query_row(
            "SELECT COUNT(*) FROM event_outbox WHERE synced_at IS NULL",
            [],
            |row| row.get(0),
        )?;
        let synced: i64 = conn.query_row(
            "SELECT COUNT(*) FROM event_outbox WHERE synced_at IS NOT NULL",
            [],
            |row| row.get(0),
        )?;
        Ok(OutboxStats { pending, synced })
    }

    pub fn apply_incoming_event(&self, envelope: &EventEnvelope) -> Result<ApplyOutcome> {
        let mut conn = self.conn()?;
        let tx = conn.transaction()?;
        let outcome = apply_event_tx(&tx, envelope)?;
        tx.commit()?;
        Ok(outcome)
    }

    pub fn pending_inbox_count(&self) -> Result<i64> {
        let conn = self.conn()?;
        Ok(conn.query_row("SELECT COUNT(*) FROM event_pending", [], |row| row.get(0))?)
    }

    pub fn open_conflicts(&self) -> Result<Vec<SyncConflict>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, entity_type, entity_id, local_version, incoming_version,
                    incoming_event_id, payload, status, created_at
             FROM sync_conflicts WHERE status = 'open' ORDER BY id",
        )?;
        let conflicts = stmt
            .query_map([], |row| {
                let payload: String = row.get(6)?;
                Ok(SyncConflict {
                    id: row.get(0)?,
                    entity_type: row.get(1)?,
                    entity_id: row.get(2)?,
                    local_version: row.get(3)?,
                    incoming_version: row.get(4)?,
                    incoming_event_id: row.get(5)?,
                    payload: serde_json::from_str(&payload).map_err(conv_err)?,
                    status: row.get(7)?,
                    created_at: parse_time(&row.get::<_, String>(8)?).map_err(conv_err)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(conflicts)
    }

    /// Manual conflict resolution. `accept_remote` applies the peer snapshot;
    /// `keep_local` records the peer event as seen without changing local data.
    pub fn resolve_conflict(&self, conflict_id: i64, resolution: &str) -> Result<()> {
        if !matches!(resolution, "accept_remote" | "keep_local") {
            return Err(StorageError::InvalidState(format!(
                "unsupported conflict resolution: {resolution}"
            )));
        }
        let mut conn = self.conn()?;
        let tx = conn.transaction()?;
        let row: Option<(String, String, i64, String)> = tx
            .query_row(
                "SELECT payload, status, incoming_version, incoming_event_id
                 FROM sync_conflicts WHERE id = ?1",
                [conflict_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((payload, status, incoming_version, incoming_event_id)) = row else {
            return Err(StorageError::NotFound {
                entity: "sync conflict",
                id: conflict_id.to_string(),
            });
        };
        if status != "open" {
            return Err(StorageError::InvalidState(format!(
                "sync conflict {conflict_id} is already {status}"
            )));
        }
        let envelope: EventEnvelope = serde_json::from_str(&payload)?;
        match resolution {
            "accept_remote" => {
                apply_snapshot(&tx, &envelope)?;
                set_version(
                    &tx,
                    &envelope.entity_type,
                    &envelope.entity_id,
                    incoming_version,
                )?;
                drain_pending(&tx, &envelope.entity_type, &envelope.entity_id)?;
            }
            "keep_local" => {
                // Mark the peer event as seen so it is not re-reported forever.
                tx.execute(
                    "INSERT OR IGNORE INTO event_inbox
                        (event_id, entity_type, entity_id, entity_version, payload, applied_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        incoming_event_id,
                        envelope.entity_type,
                        envelope.entity_id,
                        envelope.entity_version,
                        payload,
                        Utc::now().to_rfc3339()
                    ],
                )?;
            }
            _ => unreachable!(),
        }
        tx.execute(
            "UPDATE sync_conflicts SET status = ?2, resolution = ?2, resolved_at = ?3 WHERE id = ?1",
            params![conflict_id, resolution, Utc::now().to_rfc3339()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn sync_state_get(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn()?;
        Ok(conn
            .query_row(
                "SELECT value FROM sync_state WHERE key = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn sync_state_set(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn()?;
        conn.execute(
            "INSERT INTO sync_state (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    /// File-directory peer synchronization: a stand-in transport that proves
    /// the event protocol is provider-independent. The same protocol can be
    /// carried by Tailscale or a Cloudflare relay adapter.
    pub fn sync_with_peer(
        &self,
        directory: impl AsRef<std::path::Path>,
        peer_name: &str,
    ) -> Result<SyncReport> {
        let directory = directory.as_ref();
        std::fs::create_dir_all(directory)?;
        let mut report = SyncReport::default();

        let pending = self.pending_events(10_000)?;
        let own_file_name = format!("outbox-{peer_name}.jsonl");
        let own_file = directory.join(&own_file_name);
        let mut lines = String::new();
        let mut exported_ids = Vec::new();
        for stored in &pending {
            lines.push_str(&serde_json::to_string(&stored.envelope)?);
            lines.push('\n');
            exported_ids.push(stored.envelope.event_id.clone());
        }
        if !exported_ids.is_empty() {
            // Append rather than overwrite: a previous batch may not have been
            // read by the peer yet. Duplicate delivery is harmless (idempotent).
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&own_file)?;
            file.write_all(lines.as_bytes())?;
            file.flush()?;
            self.mark_events_synced(&exported_ids)?;
        }
        report.exported = exported_ids.len();

        let entries = std::fs::read_dir(directory)?;
        for entry in entries {
            let path = entry?.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !file_name.starts_with("outbox-")
                || !file_name.ends_with(".jsonl")
                || file_name == own_file_name
            {
                continue;
            }
            let content = std::fs::read_to_string(&path)?;
            let mut all_handled = true;
            for line in content.lines().filter(|line| !line.trim().is_empty()) {
                match serde_json::from_str::<EventEnvelope>(line) {
                    Ok(envelope) => match self.apply_incoming_event(&envelope)? {
                        ApplyOutcome::Applied => report.applied += 1,
                        ApplyOutcome::Duplicate => report.duplicates += 1,
                        ApplyOutcome::QueuedOutOfOrder { .. } => report.queued += 1,
                        ApplyOutcome::Conflict { .. } => report.conflicts += 1,
                    },
                    Err(_) => all_handled = false,
                }
            }
            if all_handled {
                std::fs::remove_file(&path)?;
            }
        }

        self.sync_state_set("last_sync_at", &Utc::now().to_rfc3339())?;
        Ok(report)
    }
}

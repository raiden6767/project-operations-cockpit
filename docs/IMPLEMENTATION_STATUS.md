# Implementation status

Baseline: the Project Operations Cockpit PRD. This document records what is implemented,
partially implemented, or deliberately deferred, plus known limitations and deviations.

Date of this status: 2026-12-09. Build: `0.1.0`.

> **Revision 2:** this document describes the original PRD baseline. Rivet Revision 2
> (broker, student identity, browser profiles, audit backup/recovery) is tracked in
> `docs/RIVET_REVISION_2_PLAN.md`, with recovery details in
> `docs/BROKER_BACKUP_RECOVERY.md` and browser details in `docs/BROWSER_PROFILES.md`.

## Summary

The repository is a working **local pilot implementation**: a Rust application with a tested
domain model, SQLite persistence, an event-synchronization journal (file and HTTP peer
transports), deterministic health checks with a background runner, Git operation workflows, a
read-only GitHub inspection client and views, operational reports, authenticated operator
sessions, and an operator UI covering the registry, requirements, attention queue, activity,
workspaces, browser profiles, and settings. Baseline functional requirements and most
Revision 2 implementation items are present; remaining release gates are live-provider and
target-machine validation called out below.

Latest verification: **169 automated tests passed** across the workspace (29 core, 35 adapters,
32 storage, 59 app, 13 broker, and 1 browser test). `cargo fmt --all --check` also passes.

## Phase 0 spike status

| PRD spike | Status |
| --- | --- |
| GitHub authorization and permission model | **Partial**: OAuth device flow from CLI and UI, credential store, scope capture, live re-inspection, revocation, and a durable request queue. GitHub App authorization and validation against a real GitHub account remain environment-dependent. |
| Multiple Git identities with safe author configuration | **Done**: per-repository identity, pre-commit verification, tests. |
| Native GitHub repository/PR inspection | **Done**: API client + repository/PR/issue/commit views, review comments, diffs. |
| Local SQLite schema and event journal | **Done**: versioned migrations, outbox/inbox, conflicts, backup/restore. |
| Two-machine synchronization proof of concept | **Done**: file transport and HTTP peer exchange with acknowledgement. |
| Tailscale peer connectivity | **Partial**: the app-level HTTP transport and `--host` binding are ready for a tailnet; actual tailnet connectivity is not validated in this environment. |
| Cloudflare Durable Object WebSocket and replay proof of concept | **Done at protocol level**: a Rust WebSocket relay client (durable ordered log, sender-only append acknowledgement, cursor replay) is validated against an in-process relay; a deployable Worker + Durable Object implementation is in `infra/cloudflare-relay/`. Actual Cloudflare deployment is not validated (no account in this environment). |
| Terminal and workspace isolation on target operating systems | **Partial**: workspace isolation is enforced and tested; a real PTY shell, WebSocket streaming, and xterm.js UI are implemented and tested on Windows. macOS/Linux PTY behaviour and the final OS matrix are unconfirmed. |

## PRD functional requirements

| PRD | Status | Notes |
| --- | --- | --- |
| 7.1 Operations dashboard (P0) | **Done** | Counts by project status, attention items, requirements summary, milestones, recent activity, sync/integration health, recent projects via Projects page. Shows check-derived data, not a blanket "healthy" claim. |
| 7.2 Student and project registry (P0) | **Done** | Create/update/archive, search, multi-student projects, owner/reviewer, stable internal IDs, status changes recorded with actor. Google Forms-style CSV intake supports dry-run preview, validated import, project linking and credential rejection. Domain-shaped registry bundles can also be exported/imported with dry-run, merge/overwrite, per-record report and foreign-key validation. |
| 7.3 GitHub identity and repository management (P0) | **Done (core)** | Identity metadata registration, credential-reference model, OS credential store, repository association, read-only REST client with ETag caching and rate-limit state, OAuth device-flow authorization from the CLI and the UI (`POC_GITHUB_CLIENT_ID`), captured authorization scopes, live permission re-inspection, revocation, a durable rate-limit-aware request queue, and multi-identity session storage with active-identity switching. Repositories can pin an identity; a pinned-but-disconnected identity is an error rather than a silent fallback. GitHub App authorization and live validation against a real account remain environment-dependent. |
| 7.4 Integrated GitHub inspection (P0) | **Done (core)** | Native views via the GitHub API adapter: repository overview, branches, commit history + commit-detail diffs, pull-request list and detail with changed files/patches, PR conversation and inline review comments, issues, check runs, README preview, external links. The operator UI is itself a browser, so GitHub links open in the system browser instead of an embedded WebView. |
| 7.5 Project-scoped Git operations (P0) | **Done (engine + UI)** | `GitEngine` trait + CLI implementation: status, branches, guarded checkout, branch creation, staging, identity-verified commit, remote-verified push, fetch/pull, clone, diff stat, log, per-repo identity configuration, confirmation-gated hard reset and force-with-lease push. The project Workspace tab exposes status/switch/branch/stage/commit/push/diff/reset with confirmations. |
| 7.6 Isolated project workspaces (P0) | **Done (core)** | Workspace metadata persisted per project; overlapping/duplicate paths rejected at the API; per-project identity fields; secrets stored as references; external editor/file-manager launch with server-configured commands; safe context restoration (saved branch restored only when the tree is clean, missing/dirty state recorded instead of overwriting work). Process restoration after a restart is explicitly not promised by the PRD and remains out of scope. |
| 7.7 Integrated terminal (P1) | **Done (core)** | PTY-backed shell per project workspace (ConPTY on Windows), session create/list/attach/detach/terminate, labels, multiple sessions, resize, WebSocket streaming, xterm.js UI, and per-session output logs for diagnostics. Command/exit-status history stays with the shell; per-command metadata is not extracted yet. |
| 7.8 PRD and requirement traceability (P0) | **Done** | Immutable PRD versions, deterministic version diffs (added/removed/changed requirements), stable requirement IDs, statuses, history, verification records, PR/commit/test links, and deterministic PRD requirement extraction with a preview/selection import. GitHub refresh automatically links requirement IDs found in PR titles/bodies and commit messages, advances early requirements to `linked_to_pr`, and keeps PR review items in sync. Merge never auto-verifies; agents cannot verify; automation needs a deterministic record. |
| 7.9 Shared action/review queue (P0) | **Done** | Deduplicated open items, severity, statuses, assignment, project links, acknowledgement/resolution. Check failures create items and passing checks auto-resolve them; open GitHub pull requests create review items, and closed PR items auto-resolve on refresh. |
| 7.10 Activity timeline and handoff (P0) | **Done** | Global and project timelines with actor attribution; handoff notes capture all five PRD questions. |
| 7.11 Deterministic health monitoring (P1) | **Done (core)** | 14 rule-based checks (workspace, Git identity/remote/cleanliness, README, CI workflow, PRD, requirements, repository, GitHub reachability/default branch/PR age/workflow) with definitions, execution IDs, timestamps, results, evidence, and tool version. The background sweep also opens attention items for overdue milestones and neglected active projects, and resolves them when the condition clears. GitHub-dependent checks return `skipped` until a live client is connected; nothing is presented as healthy without evidence. |
| 7.12 Background jobs and bulk operations (P1) | **Done (core)** | Background check sweep, durable GitHub job worker, and bulk check runs: preview/dry-run that writes nothing, per-project progress, cancellation between items, retry of only failed items, partial-failure reporting, and project-edit permission checks. In-app notifications record bulk-run completion and synchronization conflicts. Scheduling is interval-based rather than a cron expression language. |
| 7.13 Global search and command palette (P1) | **Done (core)** | FTS5 search across students, projects, requirements, actions, notes, workspaces, and cached GitHub repository/branch/commit/PR/issue data; direct search over activity records; command palette with navigation, check, sync, backup, and sign-out commands, all respecting the same permission rules as the UI. The attention queue accepts query syntax (`status:`, `project:`, `severity:`, `source:`, `assigned:`, free text) with per-operator saved filters. GitHub entities are searchable after their views have been fetched once. |
| 7.14 AI-agent and MCP integration (P1) | **Done (core)** | Project-scoped MCP stdio gateway (`poc mcp --project <id>`) exposing 21 tools across the four phases (context, requirements, checks, milestones, repositories, Git status/diff, search, reports, terminals, GitHub identities/overview, handoff notes, GitHub refresh, check runs, action items). Protocol version negotiation and JSON-RPC batch support for mainstream clients; ready-to-paste configs for Claude Code, Codex, OpenCode, Cursor, Windsurf, Gemini CLI, and generic JSON clients via `poc mcp-config`. Allowlists per session, project binding no tool argument can escape, untrusted-content wrapping, secret redaction, every call recorded, and operator approval for mutating tools. `poc launch` prepares a workspace-local OpenCode MCP config (git-excluded) and starts OpenCode in the project workspace. Approvals and session history are managed from Automations. |
| 7.15 Reporting and exports (P1) | **Done (initial)** | Per-project Markdown report with submission-readiness checklist, requirements CSV (optionally project-scoped), deadlines CSV, activity CSV, JSON export, Markdown diagnostics. Reports show generation time and a freshness caveat. |
| 7.16 Backup, restore, diagnostics (P0) | **Done** | Online backup, verification, restore-to-separate-location check, integrity check, redacted diagnostics, diagnostic bundle export (diagnostics, export, activity, conflicts - all redacted), versioned migrations. Rollback of a failed migration is covered by per-migration transactions. `poc serve` also runs scheduled automatic backups (`--backup-interval <seconds>`, default 86400, 0 disables) into `backups/auto-backup-*`, keeping the newest 14; the dashboard warns when the last backup is over 48 hours old. |

## Synchronization (PRD 8)

- Versioned envelope, outbox/inbox, idempotent apply, per-entity versions, duplicate detection,
  out-of-order queueing, explicit conflicts with manual resolution, offline outbox, sync status,
  and three peer transports are implemented and tested:
  - a shared-directory JSONL transport;
  - an HTTP peer-exchange endpoint with a per-replica bearer token and acknowledgement-based
    at-least-once delivery (`poc sync-http`, `poc sync-token`). `poc serve --host <tailscale-ip>`
    makes the endpoint reachable over a private network;
  - a WebSocket relay transport (`poc sync-relay`) with a durable ordered log, sender-only
    append acknowledgements, and cursor replay. The Cloudflare Worker/Durable Object
    implementation is in `infra/cloudflare-relay/`; its protocol is validated locally against
    an in-process relay, but it has not been deployed.
- Mutations and their synchronization events are now linked by SQLite triggers: every change to
  a replicated entity writes a dirty marker in the same transaction, and a periodic recovery
  pass converts markers into outbox events. A crash between a mutation and its immediate event
  record can no longer silently lose the change from sync.
- Requirement sync keys are `project/requirement`, so ids like `AUTH-001` cannot collide across
  two projects.
- The HTTP transport is Tailscale-ready (Tailscale is the private network layer), but actual
  tailnet connectivity is not validated in this environment. The UI can run both HTTP peer sync
  and relay sync using the URLs/tokens stored in Settings, and the listen host/port are Settings
  values applied on restart.
- The Cloudflare relay implementation is deployable but not deployed/validated against a live
  Cloudflare account.
- “Sync now” attempts the configured Cloudflare relay and falls back to the configured HTTP
  peer on relay failure; fallback is locally integration-tested. Actual tailnet connectivity
  and provider outage behavior still need live validation.
- Retention/compaction of the outbox is not implemented; rows are retained (synced rows keep
  their timestamp).
- Conflict UI is a basic table with Keep local / Accept remote.

## Security (PRD 9)

Implemented:

- Secret wrapper with no serialization and redacted `Debug`.
- OS credential store interface + keyring implementation; in-memory store for tests.
- Credential references only in records; API denies unknown token-like fields on identity
  registration.
- Project-scoped workspace overlap rejection.
- Git identity and remote verification before consequential operations.
- Confirmation type for destructive Git operations.
- Actor-based authorization: automation/agent restrictions; agents denied verification,
  destructive Git, credential management, settings, and approvals.
- Redaction of token shapes, key/value secrets, bearer headers, and private-key blocks.
- Request bodies are never logged with secrets; tracing is at the HTTP layer.
- Individual operator accounts: Argon2id password hashes, 256-bit session tokens stored only as
  SHA-256 hashes, `HttpOnly; SameSite=Strict` cookies, login throttling, and logout/password-change
  session invalidation. All `/api` routes except health, sign-in/status, and peer sync require a
  session.
- Integration credentials can be pasted in Settings, but they are write-only: secrets go to the
  OS credential store, the API returns only "set/not set", and they are never logged, exported,
  or written to SQLite. GitHub token entry activates the client without a restart.
- Peer sync uses a per-replica bearer token compared in constant time; it never accepts an
  operator cookie.

Not yet enforced:

- First-run setup is trust-on-first-use: whoever reaches an unconfigured account first sets its
  password. There is no password recovery; the local database is the account store.
- GitHub App (as opposed to OAuth App device-flow) authorization and live permission
  re-inspection against a real account.
- Per-project roles govern capabilities (owner/reviewer/viewer, enforced on project edits,
  requirements, notes, repositories, workspaces, Git, terminals, and access management), but
  both authenticated operators still share read access to the registry, as PRD 4.2 requires.

## Non-functional (PRD 10)

- Reliability: transactions, foreign keys, integrity checks, idempotent jobs (journal),
  backup verification, and trigger-backed dirty markers that recover any committed local change
  missed by the immediate outbox write. Crash-recovery is covered by SQLite WAL/transactions; no
  fsync fault-injection suite yet.
- Performance: local metadata queries; 100+ projects supported by indexed SQLite queries; no
  repository contents are loaded into the dashboard.
- Scalability: one project can have many repositories; no language/framework assumptions.
- Portability: core is UI- and OS-independent; Windows is the verified target. macOS/Linux are
  expected to work but are untested; keyring and PTY behaviour differ per platform.
- Maintainability: versioned DB and event schemas, structured errors, adapter interfaces,
  documented recovery/export.

## Deviations from the PRD (documented)

1. **Local web UI instead of a desktop shell.** The PRD leaves framework/packaging open
   (open decision 3). Axum + embedded HTML avoids a native WebView dependency and is fully
   local. A desktop shell can wrap the same API later.
2. **Git via the CLI behind a trait** rather than `git2`/`gix`. The PRD explicitly requires the
   engine to be behind an internal interface; the CLI is the first implementation, and the tests
   exercise real Git repositories. Replacing it does not change the rest of the product.
3. **Peer-directory sync transport** instead of Tailscale/Cloudflare. The PRD requires provider
   independence; the file transport proves the protocol without cloud accounts.
4. **Live GitHub service validation remains outstanding.** The versioned REST client, views,
   authorization flows, rate-limit handling and mock coverage are implemented, but this
   environment has not exercised them with a real account.
5. **Single SQLite connection behind a mutex.** Adequate for two operators and 40–100 projects;
   connection pooling is a later optimization.
6. **Local web app deployment model.** Operators authenticate with local accounts and sessions;
   broker authentication is separate. A production deployment still needs an explicit network
   exposure and account-recovery policy.

## Known limitations

- Operator GitHub data requires an identity with a token stored in the OS credential store; the
  REST client is read-only and its ETag cache is in-memory (per process). Student authorization
  is handled separately by the broker. Neither flow has been validated against a live account.
  Rate-limit state is tracked, and the durable job queue delays work when limited.
- GitHub-dependent checks return `skipped` until a client is connected.
- The check scheduler is an interval sweep rather than a cron language. Bulk check runs provide
  preview, cancellation between projects, progress and retry of failed projects.
- Git operations execute synchronously inside API handlers; large repositories can briefly block
  a request.
- Terminal sessions run the operator's shell with the operator's OS permissions. The working
  directory is bound to the project workspace, but this is not an OS sandbox, and raw terminal
  output is logged under the data directory without redaction.
- The PTY backend, Git operations, checks, and API flows are covered by automated tests, but the
  browser-side terminal rendering and the device-flow modal are validated only by JavaScript
  syntax checks in this environment (no browser harness).
- External editor launch requires an editor command on the server and was tested through an
  injected opener, not by launching a real editor.
- GitHub search results are cached when a view is fetched; nothing is fetched in the background.
- Search covers registry, operational records, cached GitHub entities and activity; GitHub data
  becomes searchable after it has been fetched.
- One UI theme (dark); responsive down to tablet width.
- macOS/Linux builds are unverified.

## Suggested next milestones

1. **Close Phase 0:** deploy and validate the relay against a Cloudflare account; live Tailscale
   and live GitHub-authorization validation with real accounts; confirm the target OS matrix
   (PTY behaviour on macOS/Linux).
2. **Phase 2:** complete (all listed build items implemented). Remaining validation is live
   Cloudflare/Tailscale connectivity.
3. **Phase 3–4:** pilot rollout with the two operators and real projects (the local MCP gateway,
   approvals, execution records, failure-injection tests, and readiness gate are implemented).

## Verification commands

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets
cargo fmt --all -- --check
```

Manual smoke test performed:

- `poc init`, `poc seed`, `poc check`, `poc serve --port 8899`
- `GET /api/health`, `/api/dashboard`, `/api/projects`, `/api/projects/proj-compiler`,
  `/api/search?q=compiler`, `/` (UI)
- Requirement transition `merged` → `verified` rejected without evidence, accepted with evidence
- Workspace overlap rejected with a clear 400
- `POST /api/backup` returned a verified backup
- `POST /api/sync/exchange` exported 3 events; a second instance applied all 3 and showed the
  verified requirement with its evidence
- Upgrading an existing schema-v1 database in place to schema v2 via `poc check`
- Git workflow through the HTTP API: status → stage → identity-verified commit → branch →
  remote-verified push → confirmation-gated hard reset
- Check sweep: 14 checks recorded, GitHub checks skipped without a client, failed checks opened
  deduplicated attention items, Markdown/CSV reports generated

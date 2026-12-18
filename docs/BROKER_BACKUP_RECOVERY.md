# Broker backup, recovery and audit integrity

The broker is a separate trust boundary: it owns the long-lived student GitHub
credentials, its own operator tokens and its own audit database. Its recovery
procedure is deliberately stricter than the cockpit database procedure, because
a database restored without its credential store produces students that look
authorized but cannot perform Git operations.

Status: **implemented + mock-tested**. No live broker host, Tailscale link or OS
credential-store restore has been exercised here.

## What is backed up

`poc-broker backup [--path <dir>]` writes a verified SQLite copy plus a
`manifest.json`:

- `broker.sqlite3` — operators, students (metadata only), repository grants and
  the hash-chained audit trail. No token values are stored in this database;
  only opaque `credential_ref` strings.
- `manifest.json` — integrity result, audit-chain result, entry count and the
  list of credential references. **No secrets.**

The OS credential store (Windows Credential Manager on the pilot host, service
`RivetBroker:github`) is backed up separately. A database backup alone is not a
restorable broker.

## Audit integrity

Every row in `broker_audit` stores `previous_hash` and `entry_hash`. The hash is
a SHA-256 over length-prefixed values of the previous hash, operator, student,
project, repository, operation, outcome, redacted detail and timestamp. All
audit writes (including operator-attributed account reassignment and
revocation) go through the same writer, so no row can be inserted outside the
chain.

`poc-broker verify-audit` recomputes the chain and prints:

```json
{ "valid": true, "entries": 42, "broken_at": null, "reason": null }
```

A tampered detail, a deleted middle row or a reordered row is reported with the
id of the first broken entry and a non-zero exit code. `backup` refuses to write
a backup whose integrity check or audit chain fails.

## Restore procedure

1. Stop the broker (`serve`) so no write can race the copy.
2. Restore the OS credential store entries listed in `manifest.json` first.
3. `poc-broker restore-check --backup <backup-dir>` — read-only. It runs
   `PRAGMA integrity_check`, verifies the audit chain, and checks that every
   `credential_ref` in the candidate database resolves in the current credential
   store. Anything missing is printed and the command fails.
4. `poc-broker restore --backup <backup-dir>` — repeats the preflight and only
   then replaces `broker.sqlite3`. The previous live database is preserved as
   `broker.pre-restore.sqlite3`, and stale `-wal`/`-shm` files are removed so a
   old WAL cannot be replayed over the restored file.
5. Re-run `verify-audit` and `check-credentials` on the restored database.

`restore` never repairs an inconsistency: it refuses to write anything and
prints the preflight issues.

## Inconsistent-restore behavior

| Situation | Behavior |
|---|---|
| Broker DB restored, credential store not restored | `restore-check`/`restore` report `missing_credential` and refuse. If someone bypasses the CLI and copies the file directly, the broker still fails closed: Git lease creation sees a missing credential and returns a conflict, and `check-credentials` reports the issue. No student is silently treated as authorized with a usable token. |
| Credential store present, broker DB absent or fresh (`init`) | Orphan credentials are inert: no student row references them, so no API can use them. The keyring backend cannot enumerate accounts, so Rivet does not guess or delete them; an operator must remove them explicitly when decommissioning a broker. A backup's `manifest.json` records the refs that belonged to that backup, which makes manual cleanup deterministic. |
| Audit chain invalid in the candidate | Preflight reports `audit_chain_invalid` with the broken entry id and refuses. |
| `PRAGMA integrity_check` not `ok` | Preflight reports `database_integrity` and refuses. |
| Authorized student with no `credential_ref` | Reported as `missing_credential_reference` by `check-credentials` and preflight. |

## Revocation

- `poc-broker revoke-student --student <id> [--by <operator>]` deletes the
  credential, sets status `revoked` and writes an audited event. The HTTP
  `POST /v1/students/:id/revoke` uses the same method.
- `poc-broker disable-operator --operator <id>` (alias `revoke-operator`) marks
  operator tokens invalid; all broker endpoints then return 401.

Both are covered by tests that confirm a later Git lease is refused. These are
protocol/mock tests, not live GitHub tests.

## Upgrade Git transport

Back up and verify the broker database before installing the new broker. The
upgrade adds a table for Git grants scoped to an operator, project, student,
repository and access level. Earlier repository grants remain in the backup
and database. Issue explicit scoped grants before resuming brokered Git.
Keep the broker on loopback, HTTPS, or a private Tailscale connection.

For each authorized operator, the broker administrator can provision a grant
with the verified GitHub repository and owner IDs. Include `--write` only for
operators permitted to push.

```sh
poc-broker grant --operator operator-a --project proj-1 --student student-1 \
  --repository learner/example --repository-id 12345 --owner-account-id 424242
```

Point Git at the broker remote, for example
`https://broker.example/v2/git/learner/example.git`. Use the same broker base
URL in Rivet settings. The following shell example uses command-scoped Git
configuration and expects `poc` on the executable search path.

```sh
git -c credential.helper= -c credential.useHttpPath=true \
  -c 'credential.helper=!f() { poc git-credential "$1" --operator operator-a --project proj-1 --student student-1 --repository learner/example --repository-id 12345 --owner-account-id 424242; }; f' \
  clone https://broker.example/v2/git/learner/example.git
```

Use the same configuration for fetch and pull. A push requires `--write` in
both the grant and the helper arguments. Git sends the opaque lease only to
the matching broker URL. The broker rechecks access, verifies the repository
and owner IDs with GitHub, and forwards smart HTTP traffic. The student
credential is sent only to GitHub by the broker. The old lease redemption
route is removed, so update the broker and CLI together.

For cockpit Fetch, Pull, Push and Force Push, keep the canonical GitHub URL as the
workspace remote and link that repository to the project. If the project
has students, the GitHub repository owner must match exactly one of its
verified student accounts and the operator must have a matching broker grant. Push and Force Push require
write access. Pull fast-forwards the current branch after fetching its origin
upstream. The cockpit uses the broker for the network operation. Local status, commits,
and other local operations continue during a broker outage.

To start from a clean cockpit workspace, save a new absolute directory path
and the canonical GitHub URL in the project workspace, then select **Clone
linked student repository**. Clone uses a read grant and publishes the
checkout once Git succeeds. Choose a path that does not already exist.

## Scheduled backups of the app database

`poc serve` backs up the app database on a timer: `--backup-interval <seconds>`
(default 86400; `0` disables). Each run writes a verified copy to
`<data-dir>/backups/auto-backup-<timestamp>.sqlite3`, records the time, and keeps
only the newest 14 `auto-backup-*` files; manual backups are never pruned. The
dashboard warns when the last backup is older than 48 hours. This does not cover
the broker database or credential store, which `poc-broker backup` handles above.

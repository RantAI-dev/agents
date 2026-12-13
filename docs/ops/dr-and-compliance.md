# RantAI Agents v2 — Disaster Recovery, KEK Rotation & ISO Compliance Runbook

## 1. Disaster Recovery (RPO ≤ 15 min, RTO ≤ 1 hour)

### Backup Topology
- **PostgreSQL 18 (`pgBackRest` PITR):** Continuous WAL archiving to encrypted object storage (`S3`/`MinIO` with Object Lock & versioning) + daily full/differential backups.
- **S3 / MinIO Artifacts:** Versioning enabled on `{tenant_id}/prisms/...` and `{tenant_id}/files/...`. Host-local `CubeCoW` snapshots are ephemeral caches rebuildable from S3 `prism_versions`.
- **KEK Separation:** Key Encryption Keys (KMS/Vault/File) are backed up **separately** from Postgres and S3; losing the KEK renders `mcp_connections` and `identity_providers` secrets unrecoverable.

### PITR Restore + Post-Restore Deletion Replay Drill
1. Provision a fresh PG 18 cluster from `pgBackRest --type=time --target="<timestamp>"`.
2. Verify all 3 roles exist with `rolsuper = false` and `rolbypassrls = false`:
   ```sql
   SELECT rolname, rolsuper, rolbypassrls FROM pg_roles WHERE rolname LIKE 'rantai_%';
   ```
3. **Mandatory UU PDP / GDPR Erasure Replay (never skip):** Before opening traffic, feed the durable external tombstone log (`agents_worker::erasure::PostRestoreDeletionLog`) through `replay_deletions_after_pitr_restore` against restored `tenants` so any tenant purged after the restore point is immediately re-purged and never resurrected.
4. Run `agents-db` RLS smoke verification and `agents-server /v1/health` before DNS cutover.

## 2. Zero-Downtime KEK Rotation Drill (`agents-crypto`)
1. Generate a new 32-byte KEK (`installer --generate-kek`) as version `N+1` and confirm off-host backup.
2. Add version `N+1` to `KeyRingKekProvider` while keeping version `N` active for reads; promote `active_version = N+1` so all new writes seal under `N+1`.
3. Run background maintenance re-seal job over `mcp_connections` and `identity_providers` (`key_version = N -> N+1`).
4. Verify zero rows remain at `key_version = N`, then retire version `N`.

## 3. Cell-Based Multi-Cluster Portability (`home_cell_id`)
- Every row uses globally unique **UUID v7** PKs (zero sequences), every table is scoped by `tenant_id` under `FORCE RLS`, and every S3 object is prefixed `{tenant_id}/...`.
- Migrating a tenant from a shared cell (`cell-jkt`) to a dedicated enterprise cell requires zero schema changes: pause writes, logical export scoped by `tenant_id`, sync `{tenant_id}/` S3 prefix, update `tenants.home_cell_id`, and resume.

## 4. ISO Standards Technical Control Matrix
- **ISO/IEC 27001:2022 (+ Amd 1:2024):** 5-layer RBAC (`agents-core`/`agents-db`), `FORCE RLS` + `WITH CHECK`, AES-256-GCM + AAD (`agents-crypto`), DNS-pinning SSRF guard (`agents-egress`), immutable `audit_events`, air-gapped SHA-256 bundle checks (`installer/`), CI `cargo deny` & strict lints.
- **ISO/IEC 27701:2025 (PIMS / UU PDP / GDPR):** `tenant_retention_policies` + `legal_hold` + 30-day erasure state machine (`agents-worker`), append-only `consent_records`, DB-immutable `is_incognito` chats, zero-PII opaque-UUID `usage_events`/`audit_events`, and Incognito telemetry suppression (`agents-telemetry`).
- **ISO/IEC 42001:2023 (AIMS):** `agents` risk inventory (`risk_tier`, `intended_purpose`, `owner_user_id`, `approved_by`), user-reported `ai_incidents`, execution-time re-authorization & JCS approval binding (`agents-mcp`/`agents-pipeline`), and deterministic PR replay evals (`agents-eval`).

## 5. File Deletion (`agents-worker`)
- **Rows:** every minute `agents-worker` deletes the file rows nobody can reach: expired Incognito uploads, and the files of deleted chats, projects and agents. A tenant under `legal_hold` keeps its rows and objects until the hold ends.
- **Objects:** triggers write the key of every deleted or replaced file row to `object_deletions`, in the same transaction. The worker deletes the object and drops the key once the store has confirmed; a failure retries after 1 minute, doubling to 6 hours.
- **Configuration:** `agents-worker` needs a `DATABASE_URL` for `rantai_maintenance` and the same `S3_ENDPOINT`, `S3_BUCKET`, `S3_REGION`, `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY` as `agents-server`, or the same `RANTAI_STORAGE_DIR` on a shared volume. `agents-server` writes an id to `system/store-id` in its store, and the worker deletes only from a store that carries it. With a missing or wrong store it logs `stored files are not being deleted` every minute and the keys wait.
- **Knowledge service:** what a deleted document or knowledge base leaves in `rantai-kb` is queued in `kb_deletion_outbox` and deleted by `agents-worker`, which also follows documents that are still indexing. It needs the same `RANTAI_KB_URL`, `RANTAI_KB_API_KEY` and `RANTAI_KB_ALLOW_PRIVATE` as `agents-server`, and they must name the same service: a `404` counts as deleted. Without them the queue waits and the worker logs `remote knowledge waits to be deleted`.
- **Backlog:** `SELECT count(*), max(attempts), min(created_at) FROM object_deletions;`
- **Versioned buckets** (section 1) keep the bytes of a deleted object as a noncurrent version. Set a lifecycle rule that expires noncurrent versions, or the bytes never go.

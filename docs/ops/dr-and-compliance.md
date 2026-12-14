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
- **Files of a running turn:** a turn reserves the files it accepts for two hours (`chat_attachments.reserved_until`), so the sweep leaves them until its message names them. A turn that crashed lets go of them after that.
- **Configuration:** `agents-worker` needs a `DATABASE_URL` for `rantai_maintenance` and the same `S3_ENDPOINT`, `S3_BUCKET`, `S3_REGION`, `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY` as `agents-server`, or the same `RANTAI_STORAGE_DIR` on a shared volume. `agents-server` writes an id to `system/store-id` in its store, and every queued key carries the id of the store it was queued for. Servers that start together register the store one after the other, and a store that does not answer within 5 seconds lets the next one go first. A key that was queued while the first store was being registered has no store id; the worker gives it the id of the store that was registered first. The worker finishes only the keys of the store it runs on. With a missing or wrong store it logs `stored files are not being deleted` every minute and the keys wait.
- **Moving to another store:**
  1. Stop `agents-server` and `agents-worker`.
  2. Copy every object to the new store, `system/store-id` included. The new store is then the same store to the queue, and the keys that wait are deleted there.
  3. Point both at the new store and start them.
  4. Delete the old store when you no longer need it as a backup. Nothing deletes single files from it any more.
- **After a move without `system/store-id`:** `agents-server` gives the empty store a new id, and the worker logs `stored files wait to be deleted from another object store than this worker uses`. Start a second `agents-worker` with the settings of the old store. It deletes only the keys of that store and then logs `this object storage is not the one the API server uses`; stop it when it does. A file uploaded before such a move and deleted after it is queued for the new store, so its bytes stay in the old one: delete the old store as a whole. Pointing both back at the old store also works, because a store keeps the id it carries.
- **Knowledge service:** what a deleted document or knowledge base leaves in `rantai-kb` is queued in `kb_deletion_outbox` and deleted by `agents-worker`, which also follows documents that are still indexing. A document that is indexed again keeps its earlier copy until the new one is ready, and only then is the earlier one queued. It needs the same `RANTAI_KB_URL`, `RANTAI_KB_API_KEY` and `RANTAI_KB_ALLOW_PRIVATE` as `agents-server`, and they must name the same service: a `404` counts as deleted. An entry with the error `job_succeeded_without_document` made a document that the service does not name: the worker keeps asking, and somebody has to look it up in the service. Without them the queue waits and the worker logs `remote knowledge waits to be deleted`.
- **Backlog:** `SELECT store_id, count(*), max(attempts), min(created_at) FROM object_deletions GROUP BY store_id;` The current store is `SELECT store_id FROM object_store_identities;`
- **Keys without a store id:** a database whose store had already been changed before migration `0051` does not know its first store, so rows with an empty `store_id` stay there. Find out which store held those files before you set the id by hand.
- **Versioned buckets** (section 1) keep the bytes of a deleted object as a noncurrent version. Set a lifecycle rule that expires noncurrent versions, or the bytes never go.

## 6. Knowledge Service (`rantai-kb`)
What a `rantai-kb` needs before Agents can use it:
- **API key:** `RANTAI_KB_API_KEY` needs the scopes `kb:read,kb:write,kb:assert-principals`. The last one lets Agents say for whom it reads (`X-KB-Principals`). Without it uploads work while every search and every read is refused. `agents-server` asks at startup and logs an error that names the scopes. `GET /v1/kb/capabilities` shows `configProblem`: `key_rejected` (the service does not know the key) or `key_scope_missing`. The check reads only, so a key that lacks just `kb:write` shows up in the log at the first upload.
- **`KB_UPLOAD_DEDUPE=off`** on the service. Otherwise it answers `409` to a file it already holds, so reindexing and uploading the same file to a second knowledge base fail with `upstream_failed`, and `agents-server` logs an error that names the setting. Agents compares files itself, where it knows who may read them.
- **Same settings twice:** `RANTAI_KB_URL`, `RANTAI_KB_API_KEY` and `RANTAI_KB_ALLOW_PRIVATE` must be the same for `agents-server` and `agents-worker` (section 5).
- **File size:** a document may have up to 16 MiB, whatever the service accepts.

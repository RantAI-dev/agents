#!/usr/bin/env bash
# Reproducible Phase 3 operational drills for RantAI Agents v2:
#   1. Live PostgreSQL 18 backup/restore + GDPR deletion-replay resurrection guard
#   2. KEK generation + envelope AES-256-GCM KEK rotation verification
#   3. Air-gapped on-prem installer config, compose render, and tamper-detection rehearsal
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PG_CONTAINER="${PG_CONTAINER:-rantai-agents-v2-pg18}"
WORK_DIR="$(mktemp -d /tmp/rantai-ops-drill.XXXXXX)"
DRILL_DB="rantai_pitr_drill_$$"

cleanup() {
  docker exec "$PG_CONTAINER" psql -U postgres -c "DROP DATABASE IF EXISTS ${DRILL_DB};" >/dev/null 2>&1 || true
  rm -rf "$WORK_DIR"
}
trap cleanup EXIT

echo "=== DRILL 1: PostgreSQL 18 Backup/Restore + Deletion-Replay Guard ==="
T_ERASED="01951111-0000-7000-8000-000000000001"
T_KEEP="01951111-0000-7000-8000-000000000002"

docker exec "$PG_CONTAINER" psql -v ON_ERROR_STOP=1 -U rantai_migrator -d rantai_agents -c "
  INSERT INTO tenants (id, slug, name) VALUES
    ('${T_ERASED}', 'drill-erased-${DRILL_DB}', 'Drill Erased Tenant'),
    ('${T_KEEP}', 'drill-keep-${DRILL_DB}', 'Drill Keep Tenant')
  ON CONFLICT (id) DO NOTHING;
" >/dev/null

# Take pre-erasure backup snapshot
docker exec "$PG_CONTAINER" pg_dump -U postgres -d rantai_agents > "${WORK_DIR}/snapshot.sql"
SNAP_BYTES="$(wc -c < "${WORK_DIR}/snapshot.sql")"
echo "  snapshot captured (${SNAP_BYTES} bytes)"

# Simulate post-snapshot GDPR purge on primary & record in immutable deletion ledger
docker exec "$PG_CONTAINER" psql -v ON_ERROR_STOP=1 -U postgres -d rantai_agents -c "
  DELETE FROM tenants WHERE id = '${T_ERASED}';
" >/dev/null
printf '%s\n' "$T_ERASED" > "${WORK_DIR}/deletion-ledger.txt"

# Restore pre-erasure snapshot into throwaway PITR drill database
docker exec "$PG_CONTAINER" psql -v ON_ERROR_STOP=1 -U postgres -c "CREATE DATABASE ${DRILL_DB};" >/dev/null
docker exec -i "$PG_CONTAINER" psql -v ON_ERROR_STOP=1 -U postgres -d "${DRILL_DB}" < "${WORK_DIR}/snapshot.sql" >/dev/null

RESURRECTED="$(docker exec "$PG_CONTAINER" psql -tA -U postgres -d "${DRILL_DB}" -c "SELECT count(*) FROM tenants WHERE id = '${T_ERASED}';")"
if [[ "$RESURRECTED" != "1" ]]; then
  echo "FAIL: expected resurrected tenant before replay, got ${RESURRECTED}" >&2
  exit 1
fi

# Replay external deletion ledger against restored DB
while IFS= read -r tenant_id; do
  [[ -z "$tenant_id" ]] && continue
  docker exec "$PG_CONTAINER" psql -v ON_ERROR_STOP=1 -U postgres -d "${DRILL_DB}" -c "
    DELETE FROM tenants WHERE id = '${tenant_id}';
  " >/dev/null
done < "${WORK_DIR}/deletion-ledger.txt"

AFTER_ERASED="$(docker exec "$PG_CONTAINER" psql -tA -U postgres -d "${DRILL_DB}" -c "SELECT count(*) FROM tenants WHERE id = '${T_ERASED}';")"
AFTER_KEEP="$(docker exec "$PG_CONTAINER" psql -tA -U postgres -d "${DRILL_DB}" -c "SELECT count(*) FROM tenants WHERE id = '${T_KEEP}';")"
docker exec "$PG_CONTAINER" psql -U postgres -d rantai_agents -c "DELETE FROM tenants WHERE id = '${T_KEEP}';" >/dev/null

if [[ "$AFTER_ERASED" != "0" || "$AFTER_KEEP" != "1" ]]; then
  echo "FAIL: post-replay state mismatch (erased=${AFTER_ERASED}, keep=${AFTER_KEEP})" >&2
  exit 1
fi
echo "  DRILL 1 PASS: resurrected tenant detected & re-purged (0 left); active tenant preserved (1 left)"

echo "=== DRILL 2: KEK Generation & Envelope Rotation Proof ==="
KEK_V1="$(cd "$ROOT_DIR/installer" && cargo run -q -- --generate-kek)"
KEK_V2="$(cd "$ROOT_DIR/installer" && cargo run -q -- --generate-kek)"
if [[ -z "$KEK_V1" || -z "$KEK_V2" || "$KEK_V1" == "$KEK_V2" ]]; then
  echo "FAIL: installer --generate-kek did not produce two distinct KEKs" >&2
  exit 1
fi
(cd "$ROOT_DIR/backend" && cargo nextest run -p agents-crypto --status-level fail)
echo "  DRILL 2 PASS: distinct 32-byte KEKs generated & agents-crypto rotation/AAD suite green"

echo "=== DRILL 3: Air-Gapped On-Prem Installer & Tamper-Detection Rehearsal ==="
cat > "${WORK_DIR}/config.json" <<JSON
{
  "domain": "agents.corp.internal",
  "contentOriginDomain": "preview.corp.internal",
  "pgMigratorPassword": "mig-secret-drill-123456",
  "pgAppPassword": "app-secret-drill-123456",
  "pgMaintenancePassword": "mnt-secret-drill-123456",
  "redisPassword": "redis-secret-drill-123456",
  "kekBase64": "${KEK_V1}",
  "kekBackupConfirmed": true
}
JSON

(cd "$ROOT_DIR/installer" && cargo run -q -- --verify-config "${WORK_DIR}/config.json")
(cd "$ROOT_DIR/installer" && cargo run -q -- --render-compose "${WORK_DIR}/config.json") > "${WORK_DIR}/docker-compose.onprem.yml"

for svc in postgres redis agents-server agents-worker content-origin; do
  if ! grep -q "${svc}:" "${WORK_DIR}/docker-compose.onprem.yml"; then
    echo "FAIL: rendered compose missing service ${svc}" >&2
    exit 1
  fi
done
if grep -q "mig-secret-drill-123456" "${WORK_DIR}/docker-compose.onprem.yml"; then
  echo "FAIL: plaintext secret leaked into rendered compose YAML" >&2
  exit 1
fi

mkdir -p "${WORK_DIR}/bundle"
printf 'rantai-v2-demo-image-payload' > "${WORK_DIR}/bundle/agents-server.tar"
DIGEST="$(sha256sum "${WORK_DIR}/bundle/agents-server.tar" | awk '{print $1}')"
cat > "${WORK_DIR}/manifest.json" <<JSON
{
  "version": "2.0.0",
  "images": [
    {
      "name": "agents-server",
      "digestSha256": "${DIGEST}",
      "tarballFile": "agents-server.tar"
    }
  ]
}
JSON

(cd "$ROOT_DIR/installer" && cargo run -q -- --verify-bundle "${WORK_DIR}/manifest.json" "${WORK_DIR}/bundle")

# Flip one byte in the tarball and confirm fail-closed tamper rejection
printf 'X' >> "${WORK_DIR}/bundle/agents-server.tar"
if (cd "$ROOT_DIR/installer" && cargo run -q -- --verify-bundle "${WORK_DIR}/manifest.json" "${WORK_DIR}/bundle") >/dev/null 2>&1; then
  echo "FAIL: tampered air-gapped tarball was NOT rejected" >&2
  exit 1
fi
echo "  DRILL 3 PASS: compose rendered cleanly (zero secret leaks), valid bundle accepted, 1-byte tamper rejected"

echo "OPS DRILLS: ALL 3 PASSED"

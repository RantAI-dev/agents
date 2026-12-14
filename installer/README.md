# `installer/` — On-Premise Enterprise Installer

A **separate Rust 2024 Cargo workspace** (own `Cargo.toml` + `Cargo.lock`) for the RantAI Agents
v2 on-premise installer CLI and preflight engine. Builds here never rebuild `backend/`.

Scope is infrastructure only: preflight, config validation, Compose generation and signed
air-gapped bundle verification. Product feature toggles live in `platform_settings` /
`tenant_features`, never in Compose.

## Commands

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace
```

## CLI

```bash
cargo run -- --preflight-json host-check.json
cargo run -- --verify-config onprem-config.json
cargo run -- --render-compose onprem-config.json > docker-compose.onprem.yml
cargo run -- --verify-bundle bundle-manifest.json ./bundles
cargo run -- --generate-kek
```

`<FILE|JSON>` arguments accept either a path to a JSON file or inline JSON starting with `{`.
Both camelCase and snake_case keys are accepted for the CLI input types.

### Host check input

```json
{
  "hasKvm": true,
  "fsType": "xfs",
  "hasXfsReflink": true,
  "hasRunsc": false,
  "hasDocker": true,
  "freeDiskGib": 64,
  "totalRamGib": 32
}
```

Preflight requires Docker, at least 20 GiB free disk, at least 8 GiB RAM, and one usable
sandbox backend. `cube_sandbox_kvm` is selected when `/dev/kvm` and XFS `reflink=1` are both
available; otherwise `gvisor_runsc` is selected with a warning when `runsc` is installed.
With neither, preflight fails with explicit remediation.

### Installer configuration

```json
{
  "domain": "app.example.co.id",
  "contentOriginDomain": "uc.example.co.id",
  "pgMigratorPassword": "...",
  "pgAppPassword": "...",
  "pgMaintenancePassword": "...",
  "redisPassword": "...",
  "kekBase64": "<44-char base64 of 32 random bytes>",
  "kekBackupConfirmed": true,
  "airgappedBundle": null,
  "otlpEndpoint": null
}
```

Validation enforces a separate content origin, three distinct PostgreSQL 18 role passwords,
a mandatory Redis password, a confirmed backup of a valid 32-byte file KEK, and an optional
OTLP HTTP(S) endpoint. Generated Compose references secrets only through mandatory environment
variables (`RANTAI_PG_*`, `RANTAI_REDIS_PASSWORD`, `RANTAI_KEK_BASE64`), so the YAML is safe to
commit. Images are pinned by immutable tag or by digest from the signed bundle; the
pull-always policy is prohibited.

Uploaded files are stored on the `files` volume, mounted at `/var/lib/rantai/files` in
`agents-server` and `agents-worker`. Back it up together with `pg_data`. Both images must run as a
user who can write there.

### Knowledge service (optional)

Documents are indexed in PostgreSQL unless a `rantai-kb` service is named in the environment file.
Generated Compose passes these to both `agents-server` and `agents-worker`; unset or empty means
that there is no such service.

| Variable | Meaning |
|---|---|
| `RANTAI_KB_URL` | Address of the service, for example `https://kb.example.co.id`. |
| `RANTAI_KB_API_KEY` | Its API key. Needs the scopes `kb:read`, `kb:write` and `kb:assert-principals`. |
| `RANTAI_KB_ALLOW_PRIVATE` | `true` accepts a private or loopback address, which is refused otherwise. |

The service itself must run with `KB_UPLOAD_DEDUPE=off`. See
[docs/ops/dr-and-compliance.md](../docs/ops/dr-and-compliance.md#6-knowledge-service-rantai-kb).

### Air-gapped bundle

```json
{
  "version": "2.0.0",
  "images": [
    {
      "name": "agents-server",
      "digestSha256": "<64 lowercase hex characters>",
      "tarballFile": "agents-server.tar"
    }
  ]
}
```

Every tarball is SHA-256 verified against the manifest before `docker load`. Missing,
duplicated, malformed, path-traversing or tampered entries fail closed.

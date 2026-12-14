//! Docker Compose generation for the on-premise stack (blueprint §4.2, §7.3, §7.6).
//!
//! Infrastructure only. Product feature toggles belong in `platform_settings` /
//! `tenant_features`; they are deliberately never emitted into compose.

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};

use crate::airgap::AirgappedBundleManifest;
use crate::error::InstallerError;

pub const POSTGRES_IMAGE: &str = "pgvector/pgvector:pg18";
pub const REDIS_IMAGE: &str = "redis:7.4.1-alpine";
pub const AGENTS_SERVER_IMAGE: &str = "ghcr.io/rantai-dev/agents-server:2.0.0";
pub const AGENTS_WORKER_IMAGE: &str = "ghcr.io/rantai-dev/agents-worker:2.0.0";
pub const CONTENT_ORIGIN_IMAGE: &str = "ghcr.io/rantai-dev/content-origin:2.0.0";

const KEK_LEN_BYTES: usize = 32;

/// Uploads live on a volume that the server and the worker both mount: the worker deletes the files
/// the server stored, and neither may lose them with its container.
const STORAGE_DIR: &str = "/var/lib/rantai/files";

/// The optional `rantai-kb` service. Without it documents are indexed in PostgreSQL.
const KNOWLEDGE_SERVICE_ENV: [&str; 3] = [
    "RANTAI_KB_URL",
    "RANTAI_KB_API_KEY",
    "RANTAI_KB_ALLOW_PRIVATE",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OnPremConfig {
    pub domain: String,
    #[serde(alias = "content_origin_domain")]
    pub content_origin_domain: String,
    #[serde(alias = "pg_migrator_password")]
    pub pg_migrator_password: String,
    #[serde(alias = "pg_app_password")]
    pub pg_app_password: String,
    #[serde(alias = "pg_maintenance_password")]
    pub pg_maintenance_password: String,
    #[serde(alias = "redis_password")]
    pub redis_password: String,
    #[serde(alias = "kek_base64")]
    pub kek_base64: String,
    #[serde(alias = "kek_backup_confirmed")]
    pub kek_backup_confirmed: bool,
    #[serde(alias = "airgapped_bundle")]
    pub airgapped_bundle: Option<AirgappedBundleManifest>,
    #[serde(alias = "otlp_endpoint")]
    pub otlp_endpoint: Option<String>,
}

fn valid_hostname(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    !lower.is_empty()
        && lower.len() <= 253
        && lower.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
        })
}

fn valid_otlp_endpoint(value: &str) -> bool {
    let trimmed = value.trim();
    (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        && trimmed.len() > "https://".len()
        && !trimmed.chars().any(char::is_whitespace)
}

/// Validate operator input before any compose file is produced. All errors are returned at once
/// so the installer can show the full remediation list in one pass.
pub fn validate_config(config: &OnPremConfig) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    let domain = config.domain.trim();
    let content_domain = config.content_origin_domain.trim();

    if !valid_hostname(domain) {
        errors.push(
            "domain must be a DNS hostname without scheme, port, path or whitespace".to_owned(),
        );
    }
    if !valid_hostname(content_domain) {
        errors.push(
            "contentOriginDomain must be a DNS hostname without scheme, port, path or whitespace"
                .to_owned(),
        );
    }
    if domain.eq_ignore_ascii_case(content_domain) {
        errors.push(
            "contentOriginDomain must differ from domain: a separate content origin is mandatory (blueprint §7.3)"
                .to_owned(),
        );
    }

    if !config.kek_backup_confirmed {
        errors.push(
            "kekBackupConfirmed must be true: back up the file KEK in a separate location before deploying".to_owned(),
        );
    }
    match BASE64.decode(config.kek_base64.trim()) {
        Ok(bytes) if bytes.len() == KEK_LEN_BYTES => {}
        Ok(bytes) => errors.push(format!(
            "kekBase64 must decode to exactly {KEK_LEN_BYTES} bytes (got {})",
            bytes.len()
        )),
        Err(_) => errors.push("kekBase64 must be standard base64".to_owned()),
    }

    for (role, password) in [
        ("rantai_migrator", config.pg_migrator_password.trim()),
        ("rantai_app", config.pg_app_password.trim()),
        ("rantai_maintenance", config.pg_maintenance_password.trim()),
        ("redis", config.redis_password.trim()),
    ] {
        if password.is_empty() {
            errors.push(format!("{role} password must not be empty"));
        }
    }

    let migrator = config.pg_migrator_password.trim();
    let app = config.pg_app_password.trim();
    let maintenance = config.pg_maintenance_password.trim();
    if migrator == app {
        errors.push("rantai_migrator and rantai_app passwords must differ".to_owned());
    }
    if migrator == maintenance {
        errors.push("rantai_migrator and rantai_maintenance passwords must differ".to_owned());
    }
    if app == maintenance {
        errors.push("rantai_app and rantai_maintenance passwords must differ".to_owned());
    }

    if let Some(endpoint) = config.otlp_endpoint.as_deref()
        && !valid_otlp_endpoint(endpoint)
    {
        errors.push("otlpEndpoint must be an http(s) URL without whitespace".to_owned());
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn required_env(name: &str) -> String {
    format!("${{{name}:?set {name} in the installer environment file}}")
}

/// Empty when it is not set, which the services read as not configured.
fn optional_env(name: &str) -> String {
    format!("${{{name}:-}}")
}

fn yaml_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Air-gapped deployments pin images by digest from the signed manifest; online deployments
/// pin by immutable tag. Neither path ever pulls "always".
fn resolved_image(config: &OnPremConfig, service: &str, pinned_tag: &str) -> String {
    config
        .airgapped_bundle
        .as_ref()
        .and_then(|bundle| bundle.images.iter().find(|image| image.name == service))
        .map_or_else(
            || pinned_tag.to_owned(),
            |image| format!("{}@sha256:{}", image.name, image.digest_sha256.trim()),
        )
}

fn common_app_env(
    lines: &mut Vec<String>,
    config: &OnPremConfig,
    db_role: &str,
    db_password_env: &str,
) {
    let indent = "      ";
    lines.push(format!("{indent}RANTAI_EDITION: onprem"));
    lines.push(format!("{indent}RANTAI_BILLING_MODE: noop"));
    lines.push(format!(
        "{indent}RANTAI_PUBLIC_ORIGIN: {}",
        yaml_string(&format!(
            "https://{}",
            config.domain.trim().to_ascii_lowercase()
        ))
    ));
    lines.push(format!(
        "{indent}RANTAI_CONTENT_ORIGIN: {}",
        yaml_string(&format!(
            "https://{}",
            config.content_origin_domain.trim().to_ascii_lowercase()
        ))
    ));
    lines.push(format!(
        "{indent}DATABASE_URL: {}",
        yaml_string(&format!(
            "postgresql://{db_role}:{}@postgres:5432/rantai_agents",
            required_env(db_password_env)
        ))
    ));
    lines.push(format!(
        "{indent}REDIS_URL: {}",
        yaml_string(&format!(
            "redis://:{}@redis:6379",
            required_env("RANTAI_REDIS_PASSWORD")
        ))
    ));
    lines.push(format!(
        "{indent}RANTAI_KEK_BASE64: {}",
        yaml_string(&required_env("RANTAI_KEK_BASE64"))
    ));
    lines.push(format!("{indent}RANTAI_STORAGE_DIR: {STORAGE_DIR}"));
    // The worker deletes and follows what the server stored there, so both need the same service.
    for name in KNOWLEDGE_SERVICE_ENV {
        lines.push(format!(
            "{indent}{name}: {}",
            yaml_string(&optional_env(name))
        ));
    }
    if let Some(endpoint) = config.otlp_endpoint.as_deref() {
        lines.push(format!(
            "{indent}OTEL_EXPORTER_OTLP_ENDPOINT: {}",
            yaml_string(endpoint.trim())
        ));
    }
}

/// Render `docker-compose.onprem.yml`. Secrets stay as mandatory environment references so the
/// generated file is safe to commit and no password or KEK is written into it.
pub fn render_docker_compose(config: &OnPremConfig) -> Result<String, InstallerError> {
    if let Err(errors) = validate_config(config) {
        return Err(InstallerError::InvalidConfig(errors.join("; ")));
    }

    let mut lines = Vec::with_capacity(120);
    lines.push(
        "# Generated by rantai-installer. Do not edit by hand; re-run the installer.".to_owned(),
    );
    lines.push("# Images are pinned by tag/digest; pull-always is prohibited.".to_owned());
    lines.push(
        "# Product feature toggles live in platform_settings / tenant_features, not compose."
            .to_owned(),
    );
    lines.push(
        "# Terminate TLS at the reverse proxy and route by the configured hostnames.".to_owned(),
    );
    lines.push("name: rantai-onprem".to_owned());
    lines.push(String::new());
    lines.push("services:".to_owned());

    lines.push("  postgres:".to_owned());
    lines.push(format!(
        "    image: {}",
        resolved_image(config, "postgres", POSTGRES_IMAGE)
    ));
    lines.push("    pull_policy: if_not_present".to_owned());
    lines.push("    restart: unless-stopped".to_owned());
    lines.push("    environment:".to_owned());
    lines.push("      POSTGRES_DB: rantai_agents".to_owned());
    lines.push("      POSTGRES_USER: rantai_migrator".to_owned());
    lines.push(format!(
        "      POSTGRES_PASSWORD: {}",
        required_env("RANTAI_PG_MIGRATOR_PASSWORD")
    ));
    lines.push(format!(
        "      RANTAI_APP_PASSWORD: {}",
        required_env("RANTAI_PG_APP_PASSWORD")
    ));
    lines.push(format!(
        "      RANTAI_MAINTENANCE_PASSWORD: {}",
        required_env("RANTAI_PG_MAINTENANCE_PASSWORD")
    ));
    lines.push("    command:".to_owned());
    lines.push("      - postgres".to_owned());
    lines.push("      - -c".to_owned());
    lines.push("      - shared_preload_libraries=pg_stat_statements,auto_explain".to_owned());
    lines.push("      - -c".to_owned());
    lines.push("      - log_min_duration_statement=500".to_owned());
    lines.push("      - -c".to_owned());
    lines.push("      - auto_explain.log_min_duration=500ms".to_owned());
    lines.push("      - -c".to_owned());
    lines.push("      - auto_explain.log_parameter_max_length=0".to_owned());
    lines.push("      - -c".to_owned());
    lines.push("      - max_connections=200".to_owned());
    lines.push("    volumes:".to_owned());
    lines.push("      - pg_data:/var/lib/postgresql/data".to_owned());
    lines.push(
        "      - ./configs/init-roles.sql:/docker-entrypoint-initdb.d/01-init-roles.sql:ro"
            .to_owned(),
    );
    lines.push("    healthcheck:".to_owned());
    lines.push(
        "      test: [\"CMD-SHELL\", \"pg_isready -U rantai_migrator -d rantai_agents\"]"
            .to_owned(),
    );
    lines.push("      interval: 2s".to_owned());
    lines.push("      timeout: 3s".to_owned());
    lines.push("      retries: 30".to_owned());
    lines.push("    networks:".to_owned());
    lines.push("      - rantai_internal".to_owned());
    lines.push(String::new());

    lines.push("  redis:".to_owned());
    lines.push(format!(
        "    image: {}",
        resolved_image(config, "redis", REDIS_IMAGE)
    ));
    lines.push("    pull_policy: if_not_present".to_owned());
    lines.push("    restart: unless-stopped".to_owned());
    lines.push("    environment:".to_owned());
    lines.push(format!(
        "      RANTAI_REDIS_PASSWORD: {}",
        required_env("RANTAI_REDIS_PASSWORD")
    ));
    lines.push("    command:".to_owned());
    lines.push("      - redis-server".to_owned());
    lines.push("      - --appendonly".to_owned());
    lines.push("      - \"yes\"".to_owned());
    lines.push("      - --requirepass".to_owned());
    lines.push(format!("      - {}", required_env("RANTAI_REDIS_PASSWORD")));
    lines.push("    healthcheck:".to_owned());
    lines.push(
        "      test: [\"CMD-SHELL\", \"redis-cli -a \\\"$$RANTAI_REDIS_PASSWORD\\\" ping | grep -q PONG\"]"
            .to_owned(),
    );
    lines.push("      interval: 2s".to_owned());
    lines.push("      timeout: 3s".to_owned());
    lines.push("      retries: 30".to_owned());
    lines.push("    volumes:".to_owned());
    lines.push("      - redis_data:/data".to_owned());
    lines.push("    networks:".to_owned());
    lines.push("      - rantai_internal".to_owned());
    lines.push(String::new());

    lines.push("  agents-server:".to_owned());
    lines.push(format!(
        "    image: {}",
        resolved_image(config, "agents-server", AGENTS_SERVER_IMAGE)
    ));
    lines.push("    pull_policy: if_not_present".to_owned());
    lines.push("    restart: unless-stopped".to_owned());
    lines.push("    depends_on:".to_owned());
    lines.push("      postgres:".to_owned());
    lines.push("        condition: service_healthy".to_owned());
    lines.push("      redis:".to_owned());
    lines.push("        condition: service_healthy".to_owned());
    lines.push("    environment:".to_owned());
    common_app_env(&mut lines, config, "rantai_app", "RANTAI_PG_APP_PASSWORD");
    lines.push("    volumes:".to_owned());
    lines.push(format!("      - files:{STORAGE_DIR}"));
    lines.push("    ports:".to_owned());
    lines.push("      - \"127.0.0.1:8080:8080\"".to_owned());
    lines.push("    networks:".to_owned());
    lines.push("      - rantai_internal".to_owned());
    lines.push(String::new());

    lines.push("  agents-worker:".to_owned());
    lines.push(format!(
        "    image: {}",
        resolved_image(config, "agents-worker", AGENTS_WORKER_IMAGE)
    ));
    lines.push("    pull_policy: if_not_present".to_owned());
    lines.push("    restart: unless-stopped".to_owned());
    lines.push("    depends_on:".to_owned());
    lines.push("      postgres:".to_owned());
    lines.push("        condition: service_healthy".to_owned());
    lines.push("      redis:".to_owned());
    lines.push("        condition: service_healthy".to_owned());
    lines.push("    environment:".to_owned());
    // The worker sweeps every tenant, which the application role cannot do.
    common_app_env(
        &mut lines,
        config,
        "rantai_maintenance",
        "RANTAI_PG_MAINTENANCE_PASSWORD",
    );
    lines.push("    volumes:".to_owned());
    lines.push(format!("      - files:{STORAGE_DIR}"));
    lines.push("    networks:".to_owned());
    lines.push("      - rantai_internal".to_owned());
    lines.push(String::new());

    lines.push("  content-origin:".to_owned());
    lines.push(format!(
        "    image: {}",
        resolved_image(config, "content-origin", CONTENT_ORIGIN_IMAGE)
    ));
    lines.push("    pull_policy: if_not_present".to_owned());
    lines.push("    restart: unless-stopped".to_owned());
    lines.push("    environment:".to_owned());
    lines.push(format!(
        "      RANTAI_PUBLIC_ORIGIN: {}",
        yaml_string(&format!(
            "https://{}",
            config.domain.trim().to_ascii_lowercase()
        ))
    ));
    lines.push(format!(
        "      RANTAI_CONTENT_ORIGIN: {}",
        yaml_string(&format!(
            "https://{}",
            config.content_origin_domain.trim().to_ascii_lowercase()
        ))
    ));
    lines.push("      RANTAI_CSP: \"sandbox allow-scripts\"".to_owned());
    lines.push("    ports:".to_owned());
    lines.push("      - \"127.0.0.1:8082:8080\"".to_owned());
    lines.push("    networks:".to_owned());
    lines.push("      - rantai_internal".to_owned());
    lines.push(String::new());

    lines.push("volumes:".to_owned());
    lines.push("  pg_data:".to_owned());
    lines.push("  redis_data:".to_owned());
    lines.push("  files:".to_owned());
    lines.push(String::new());
    lines.push("networks:".to_owned());
    lines.push("  rantai_internal:".to_owned());
    lines.push("    driver: bridge".to_owned());

    let mut output = lines.join("\n");
    output.push('\n');
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::airgap::{AirgappedBundleManifest, BundleImage};

    fn valid_config() -> OnPremConfig {
        OnPremConfig {
            domain: "app.example.co.id".to_owned(),
            content_origin_domain: "uc.example.co.id".to_owned(),
            pg_migrator_password: "migrator-secret".to_owned(),
            pg_app_password: "app-secret".to_owned(),
            pg_maintenance_password: "maintenance-secret".to_owned(),
            redis_password: "redis-secret".to_owned(),
            kek_base64: BASE64.encode([7u8; KEK_LEN_BYTES]),
            kek_backup_confirmed: true,
            airgapped_bundle: None,
            otlp_endpoint: None,
        }
    }

    fn errors(config: &OnPremConfig) -> Vec<String> {
        match validate_config(config) {
            Ok(()) => Vec::new(),
            Err(list) => list,
        }
    }

    #[test]
    fn valid_configuration_passes() {
        assert_eq!(validate_config(&valid_config()), Ok(()));
    }

    #[test]
    fn snake_case_json_round_trip() -> Result<(), serde_json::Error> {
        let config = valid_config();
        let snake = serde_json::to_string(&config)?;
        let decoded: OnPremConfig = serde_json::from_str(&snake)?;
        assert_eq!(decoded, config);
        Ok(())
    }

    #[test]
    fn same_content_origin_is_rejected() {
        let mut config = valid_config();
        config.content_origin_domain = config.domain.clone();
        assert!(
            errors(&config)
                .iter()
                .any(|error| error.contains("separate content origin"))
        );
    }

    #[test]
    fn case_different_same_origin_is_rejected() {
        let mut config = valid_config();
        config.content_origin_domain = "APP.EXAMPLE.CO.ID".to_owned();
        assert!(
            errors(&config)
                .iter()
                .any(|error| error.contains("separate content origin"))
        );
    }

    #[test]
    fn unconfirmed_kek_backup_is_rejected() {
        let mut config = valid_config();
        config.kek_backup_confirmed = false;
        assert!(
            errors(&config)
                .iter()
                .any(|error| error.contains("kekBackupConfirmed"))
        );
    }

    #[test]
    fn invalid_kek_is_rejected() {
        let mut config = valid_config();
        config.kek_base64 = "not base64!".to_owned();
        assert!(
            errors(&config)
                .iter()
                .any(|error| error.contains("standard base64"))
        );
    }

    #[test]
    fn wrong_length_kek_is_rejected() {
        let mut config = valid_config();
        config.kek_base64 = BASE64.encode([7u8; 16]);
        assert!(
            errors(&config)
                .iter()
                .any(|error| error.contains("exactly 32 bytes"))
        );
    }

    #[test]
    fn padded_32_byte_kek_is_accepted() {
        let mut config = valid_config();
        config.kek_base64 = BASE64.encode([9u8; KEK_LEN_BYTES]);
        assert_eq!(validate_config(&config), Ok(()));
    }

    #[test]
    fn duplicate_pg_passwords_are_rejected() {
        let mut config = valid_config();
        config.pg_app_password = config.pg_migrator_password.clone();
        let messages = errors(&config);
        assert!(
            messages
                .iter()
                .any(|error| error.contains("rantai_app passwords must differ"))
        );
        assert!(
            !messages
                .iter()
                .any(|error| error.contains("redis password"))
        );
    }

    #[test]
    fn all_three_pg_pairs_are_checked() {
        let mut config = valid_config();
        config.pg_maintenance_password = config.pg_migrator_password.clone();
        assert!(
            errors(&config)
                .iter()
                .any(|error| error.contains("rantai_maintenance passwords must differ"))
        );
        config = valid_config();
        config.pg_maintenance_password = config.pg_app_password.clone();
        assert!(
            errors(&config)
                .iter()
                .any(|error| error.contains("rantai_app and rantai_maintenance"))
        );
    }

    #[test]
    fn empty_passwords_are_rejected() {
        let mut config = valid_config();
        config.pg_migrator_password = "  ".to_owned();
        config.redis_password = String::new();
        let messages = errors(&config);
        assert!(
            messages
                .iter()
                .any(|error| error.contains("rantai_migrator password must not be empty"))
        );
        assert!(
            messages
                .iter()
                .any(|error| error.contains("redis password must not be empty"))
        );
    }

    #[test]
    fn scheme_in_domain_is_rejected() {
        let mut config = valid_config();
        config.domain = "https://app.example.co.id".to_owned();
        assert!(
            errors(&config)
                .iter()
                .any(|error| error.contains("domain must be a DNS hostname"))
        );
    }

    #[test]
    fn bad_otlp_endpoint_is_rejected() {
        let mut config = valid_config();
        config.otlp_endpoint = Some("ftp://collector:4318".to_owned());
        assert!(
            errors(&config)
                .iter()
                .any(|error| error.contains("otlpEndpoint"))
        );
    }

    #[test]
    fn all_errors_are_returned_together() {
        let mut config = valid_config();
        config.domain = config.content_origin_domain.clone();
        config.kek_backup_confirmed = false;
        config.redis_password = String::new();
        assert!(errors(&config).len() >= 3);
    }

    #[test]
    fn render_contains_all_required_services_and_pinned_images() -> Result<(), InstallerError> {
        let compose = render_docker_compose(&valid_config())?;
        for service in [
            "postgres:",
            "redis:",
            "agents-server:",
            "agents-worker:",
            "content-origin:",
        ] {
            assert!(compose.contains(service), "missing service {service}");
        }
        assert!(compose.contains(POSTGRES_IMAGE));
        assert!(compose.contains(REDIS_IMAGE));
        assert!(compose.contains(AGENTS_SERVER_IMAGE));
        assert!(compose.contains(AGENTS_WORKER_IMAGE));
        assert!(compose.contains(CONTENT_ORIGIN_IMAGE));
        Ok(())
    }

    #[test]
    fn worker_sweeps_as_maintenance_on_the_servers_files() -> Result<(), InstallerError> {
        let compose = render_docker_compose(&valid_config())?;
        let service = |name: &str, next: &str| {
            let start = compose.find(&format!("  {name}:\n"))?;
            let end = compose.find(&format!("  {next}:\n"))?;
            compose.get(start..end)
        };
        let server = service("agents-server", "agents-worker").unwrap_or_default();
        let worker = service("agents-worker", "content-origin").unwrap_or_default();
        assert!(server.contains("postgresql://rantai_app:${RANTAI_PG_APP_PASSWORD"));
        assert!(
            worker.contains("postgresql://rantai_maintenance:${RANTAI_PG_MAINTENANCE_PASSWORD")
        );
        for block in [server, worker] {
            assert!(block.contains("RANTAI_STORAGE_DIR: /var/lib/rantai/files\n"));
            assert!(block.contains("- files:/var/lib/rantai/files\n"));
            for name in KNOWLEDGE_SERVICE_ENV {
                // Optional: a plain `${NAME}` would warn, and `:?` would stop the whole stack.
                assert!(block.contains(&format!("      {name}: \"${{{name}:-}}\"\n")));
            }
        }
        assert!(compose.contains("  files:\n"));
        Ok(())
    }

    #[test]
    fn render_never_uses_pull_always() -> Result<(), InstallerError> {
        let compose = render_docker_compose(&valid_config())?;
        assert!(!compose.contains("--pull always"));
        assert!(compose.contains("pull_policy: if_not_present"));
        Ok(())
    }

    #[test]
    fn render_does_not_embed_secrets() -> Result<(), InstallerError> {
        let config = valid_config();
        let compose = render_docker_compose(&config)?;
        assert!(!compose.contains(&config.pg_migrator_password));
        assert!(!compose.contains(&config.pg_app_password));
        assert!(!compose.contains(&config.pg_maintenance_password));
        assert!(!compose.contains(&config.redis_password));
        assert!(!compose.contains(&config.kek_base64));
        assert!(compose.contains("RANTAI_PG_MIGRATOR_PASSWORD"));
        assert!(compose.contains("RANTAI_REDIS_PASSWORD"));
        assert!(compose.contains("RANTAI_KEK_BASE64"));
        Ok(())
    }

    #[test]
    fn render_contains_both_origins_and_no_feature_toggles() -> Result<(), InstallerError> {
        let compose = render_docker_compose(&valid_config())?;
        assert!(compose.contains("https://app.example.co.id"));
        assert!(compose.contains("https://uc.example.co.id"));
        assert!(compose.contains("platform_settings / tenant_features"));
        assert!(!compose.contains("FEATURE_"));
        assert!(compose.contains("RANTAI_CSP: \"sandbox allow-scripts\""));
        Ok(())
    }

    #[test]
    fn render_uses_optional_otlp_only_when_configured() -> Result<(), InstallerError> {
        let without = render_docker_compose(&valid_config())?;
        assert!(!without.contains("OTEL_EXPORTER_OTLP_ENDPOINT"));
        let mut config = valid_config();
        config.otlp_endpoint = Some("https://otel.example.co.id:4318".to_owned());
        let with = render_docker_compose(&config)?;
        assert_eq!(with.matches("OTEL_EXPORTER_OTLP_ENDPOINT").count(), 2);
        assert!(with.contains("https://otel.example.co.id:4318"));
        Ok(())
    }

    #[test]
    fn render_uses_airgap_digests() -> Result<(), InstallerError> {
        let mut config = valid_config();
        let digest = "d".repeat(crate::airgap::SHA256_HEX_LEN);
        config.airgapped_bundle = Some(AirgappedBundleManifest {
            version: "2.0.0".to_owned(),
            images: vec![BundleImage {
                name: "agents-server".to_owned(),
                digest_sha256: digest.clone(),
                tarball_file: "agents-server.tar".to_owned(),
            }],
        });
        let compose = render_docker_compose(&config)?;
        assert!(compose.contains(&format!("agents-server@sha256:{digest}")));
        assert!(compose.contains(AGENTS_WORKER_IMAGE));
        Ok(())
    }

    #[test]
    fn render_fails_on_invalid_config() {
        let mut config = valid_config();
        config.content_origin_domain = config.domain.clone();
        assert!(render_docker_compose(&config).is_err());
    }

    #[test]
    fn render_is_deterministic() -> Result<(), InstallerError> {
        assert_eq!(
            render_docker_compose(&valid_config())?,
            render_docker_compose(&valid_config())?
        );
        Ok(())
    }
}

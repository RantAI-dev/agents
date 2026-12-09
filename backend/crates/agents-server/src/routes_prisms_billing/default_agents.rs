//! Built-in workspace default agents (`Just Chat` and `Knowledge Chat`).
//!
//! Provisioned lazily and idempotently per tenant with deterministic UUIDs so every workspace
//! sees them in `/v1/agents` and can customize their instructions, model, knowledge bases, and
//! tools, while preventing accidental deletion.

use agents_db::TenantTx;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{ApiError, ErrorCode};
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use super::shared::hex_to_bytes;

pub(crate) const DEFAULT_JUST_CHAT_PURPOSE: &str = "default:just-chat";
pub(crate) const DEFAULT_KNOWLEDGE_CHAT_PURPOSE: &str = "default:knowledge-chat";

struct DefaultAgentSpec {
    slug: &'static str,
    purpose: &'static str,
    name: &'static str,
    description: &'static str,
    system_prompt: &'static str,
    model_id: &'static str,
    cite_sources: bool,
    opening_questions: &'static [&'static str],
    /// Example prompts the router matches on (§3.2). Empty keeps an agent out of the router's
    /// reach on examples alone; Just Chat is the fallback and does not need them.
    route_examples: &'static [&'static str],
}

const DEFAULT_SPECS: [DefaultAgentSpec; 2] = [
    DefaultAgentSpec {
        slug: "just-chat",
        purpose: DEFAULT_JUST_CHAT_PURPOSE,
        name: "Just Chat",
        description: "General assistant for writing, brainstorming, coding, and everyday tasks.",
        system_prompt: "You are a helpful, concise, and accurate AI assistant.",
        model_id: "auto",
        cite_sources: false,
        opening_questions: &[
            "Summarize the key points from my notes",
            "Help me draft a clear project update",
            "Break down a complex topic step by step",
        ],
        route_examples: &[],
    },
    DefaultAgentSpec {
        slug: "knowledge-chat",
        purpose: DEFAULT_KNOWLEDGE_CHAT_PURPOSE,
        name: "Knowledge Chat",
        description: "Grounded answers across your workspace knowledge bases with inline citations.",
        system_prompt: "You are Knowledge Chat. Answer using the retrieved workspace knowledge base excerpts and cite sources using [1], [2]. If the excerpts do not contain the answer, say so clearly.",
        model_id: "auto",
        cite_sources: true,
        opening_questions: &[
            "What policies or SOPs are in our knowledge base?",
            "Find key facts and cite the exact pages",
            "Compare details across our uploaded documents",
        ],
        // Bilingual on purpose: the workspace's documents and its users are both ID and EN (§6).
        route_examples: &[
            "Apa kebijakan cuti kita?",
            "What does our travel policy say?",
            "Cari SOP pengadaan barang di knowledge base.",
            "Show me the onboarding checklist from our documents.",
        ],
    },
];

fn default_agent_id(tenant_id: Uuid, slug: &str) -> Uuid {
    let digest = agents_mcp::sha256_hex(&format!("rantai:default-agent:{slug}:{tenant_id}"));
    let raw = hex_to_bytes(&digest);
    let mut bytes = [0u8; 16];
    for (slot, byte) in bytes.iter_mut().zip(raw.iter().copied()) {
        *slot = byte;
    }
    // Stamp canonical RFC 4122 name-based UUID version/variant bits.
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

pub(crate) fn just_chat_agent_id(tenant_id: Uuid) -> Uuid {
    default_agent_id(tenant_id, "just-chat")
}

pub(crate) fn knowledge_chat_agent_id(tenant_id: Uuid) -> Uuid {
    default_agent_id(tenant_id, "knowledge-chat")
}

pub(crate) fn is_default_agent(tenant_id: Uuid, agent_id: Uuid) -> bool {
    agent_id == just_chat_agent_id(tenant_id) || agent_id == knowledge_chat_agent_id(tenant_id)
}

/// Ensures both built-in default agents exist for `tenant_id` with workspace-wide edit access.
/// Gives built-in defaults created before route cards existed their example prompts. Migration
/// 0033 cannot do this: the migrator role does not bypass RLS, so its UPDATE sees no tenant rows.
/// Only empty lists are filled, so an admin's own examples are never overwritten. The published
/// snapshot is filled too because routing reads it; these two agents are system-owned seeds.
async fn backfill_route_examples(tx: &mut TenantTx<'_>, tenant_id: Uuid) -> Result<(), ApiError> {
    for spec in DEFAULT_SPECS
        .iter()
        .filter(|spec| !spec.route_examples.is_empty())
    {
        let id = default_agent_id(tenant_id, spec.slug);
        let examples: Vec<String> = spec
            .route_examples
            .iter()
            .map(|e| (*e).to_owned())
            .collect();
        sqlx::query(
            "UPDATE agents SET route_examples = $3 \
             WHERE tenant_id = $1 AND id = $2 AND cardinality(route_examples) = 0",
        )
        .bind(tenant_id)
        .bind(id)
        .bind(&examples)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        sqlx::query(
            "UPDATE agent_versions v SET route_examples = $3 \
             FROM agents a \
             WHERE v.tenant_id = $1 AND v.agent_id = $2 AND a.tenant_id = $1 AND a.id = $2 \
               AND v.id = a.published_version_id AND cardinality(v.route_examples) = 0",
        )
        .bind(tenant_id)
        .bind(id)
        .bind(&examples)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    }
    Ok(())
}

pub(crate) async fn ensure_default_agents(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
) -> Result<(), ApiError> {
    let ids = [
        just_chat_agent_id(tenant_id),
        knowledge_chat_agent_id(tenant_id),
    ];
    let existing: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agents WHERE tenant_id = $1 AND id = ANY($2) AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(&ids[..])
    .fetch_one(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    if existing == 2 {
        return backfill_route_examples(tx, tenant_id).await;
    }

    for spec in &DEFAULT_SPECS {
        let id = default_agent_id(tenant_id, spec.slug);
        let questions: Vec<String> = spec
            .opening_questions
            .iter()
            .map(|q| (*q).to_owned())
            .collect();
        let examples: Vec<String> = spec
            .route_examples
            .iter()
            .map(|q| (*q).to_owned())
            .collect();
        let inserted = sqlx::query(
            "INSERT INTO agents
               (id, tenant_id, owner_user_id, name, description, intended_purpose, risk_tier,
                system_prompt, model_id, opening_questions, route_examples, cite_sources,
                only_from_sources, memory_enabled, answer_length, refused_topics, status, kb_ids,
                tool_ids)
             VALUES ($1, $2, $3, $4, $5, $6, 'low', $7, $8, $9, $10, $11, false,
                     true, 'balanced', '', 'published', '{}', '{}')
             ON CONFLICT (tenant_id, id) DO NOTHING",
        )
        .bind(id)
        .bind(tenant_id)
        .bind(actor_user_id)
        .bind(spec.name)
        .bind(spec.description)
        .bind(spec.purpose)
        .bind(spec.system_prompt)
        .bind(spec.model_id)
        .bind(Jsonb(questions))
        .bind(&examples)
        .bind(spec.cite_sources)
        .execute(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        if inserted.rows_affected() > 0 {
            let version_id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO agent_versions (
                   id, tenant_id, agent_id, version, published_by, change_summary,
                   name, description, intended_purpose, risk_tier, system_prompt, model_id,
                   opening_questions, route_examples, cite_sources, only_from_sources,
                   memory_enabled, answer_length, refused_topics, kb_ids, tool_ids
                 )
                 VALUES (
                   $1, $2, $3, 1, $4, 'Built-in default',
                   $5, $6, $7, 'low', $8, $9,
                   $10, $11, $12, false, true, 'balanced', '', '{}', '{}'
                 )
                 ON CONFLICT (tenant_id, agent_id, version) DO NOTHING",
            )
            .bind(version_id)
            .bind(tenant_id)
            .bind(id)
            .bind(actor_user_id)
            .bind(spec.name)
            .bind(spec.description)
            .bind(spec.purpose)
            .bind(spec.system_prompt)
            .bind(spec.model_id)
            .bind(Jsonb(
                spec.opening_questions
                    .iter()
                    .map(|q| (*q).to_owned())
                    .collect::<Vec<_>>(),
            ))
            .bind(&examples)
            .bind(spec.cite_sources)
            .execute(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

            sqlx::query(
                "UPDATE agents SET published_version_id = $2, has_unpublished_changes = false \
                 WHERE id = $1 AND published_version_id IS NULL",
            )
            .bind(id)
            .bind(version_id)
            .execute(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

            // Tenant-wide members get View (use only); active tenant admins get Admin so only
            // admins can customize shared workspace defaults.
            RbacStore::upsert_resource_grant(
                tx,
                "agent",
                id,
                PrincipalKind::Tenant,
                tenant_id,
                AccessLevel::View,
            )
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

            let admins: Vec<Uuid> = sqlx::query_scalar(
                "SELECT user_id FROM tenant_memberships \
                 WHERE tenant_id = $1 AND role_slug = 'admin' AND status = 'active'",
            )
            .bind(tenant_id)
            .fetch_all(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            for admin_id in admins {
                RbacStore::upsert_resource_grant(
                    tx,
                    "agent",
                    id,
                    PrincipalKind::User,
                    admin_id,
                    AccessLevel::Admin,
                )
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            }
        }
    }
    Ok(())
}

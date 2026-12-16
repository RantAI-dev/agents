//! Side-call usage accounting shared by the API server and worker recovery.
//!
//! Chat writes its own row inside the persist transaction and names no purpose, so it stays
//! `chat` via the column default. Side calls (memory extraction, agent drafts, and later the
//! decision engine and guards) record here so their cost is never invisible.
//!
//! Incognito is skipped in one place, like `chat_stream` does, so no caller can forget it: a turn
//! that promised not to be kept must not leave a usage trace either.

use agents_db::TenantTx;
use agents_llm::TokenUsage;
use uuid::Uuid;

/// Purpose tag of a usage row. The strings match the `usage_events.purpose` check constraint; a
/// new purpose is added here with its first caller, never ahead of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsagePurpose {
    Memory,
    Draft,
    /// The per-turn routing + L1 policy call (`docs/design/decision-engine.md` §5).
    Decision,
    /// One L2 safety-model call (`docs/design/decision-engine.md` §4.2).
    Guard,
    /// One agent or judge call made by an eval run (`docs/design/agent-evals-v2.md`).
    Eval,
    /// The one automatic repair of a Prism whose build check failed.
    PrismRepair,
    /// One scoped Motion edit proposal generation call.
    PrismMotionProposal,
    /// One Motion storyboard Create draft scene generation call.
    PrismMotionStoryboard,
}

impl UsagePurpose {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Draft => "draft",
            Self::Decision => "decision",
            Self::Guard => "guard",
            Self::Eval => "eval",
            Self::PrismRepair => "prism_repair",
            Self::PrismMotionProposal => "prism_motion_proposal",
            Self::PrismMotionStoryboard => "prism_motion_storyboard",
        }
    }
}

/// The facts a side call knows about itself, apart from the tokens it spent.
#[derive(Debug, Clone, Copy)]
pub struct SideUsage<'a> {
    pub agent_id: Option<Uuid>,
    pub is_incognito: bool,
    pub provider_family: &'a str,
    pub catalog_model: &'a str,
    pub purpose: UsagePurpose,
    /// The provider's own price for this call in micro-USD, when it reported one. `0` means "not
    /// reported": the token columns are then the only record, which is all a chat provider gives.
    pub cost_micro_usd: i64,
}

/// Records one side call inside the caller's tenant transaction.
///
/// Tenant and user come from [`TenantTx`], which is already pinned to both and is the only source
/// guaranteed to satisfy RLS. The row is written with `occurred_at = now()`, so it lands in the
/// current monthly partition.
///
/// # Errors
/// Returns the `sqlx` error when the insert fails; callers decide whether accounting failure must
/// fail the request or only be logged.
pub async fn record_side_usage(
    tx: &mut TenantTx<'_>,
    side: SideUsage<'_>,
    usage: TokenUsage,
) -> Result<(), sqlx::Error> {
    if side.is_incognito {
        return Ok(());
    }
    let tenant_id = tx.tenant_id().as_uuid();
    let Some(user_id) = tx.user_id() else {
        // usage_events.user_id is NOT NULL; every side call runs inside a user-scoped tx.
        return Err(sqlx::Error::Protocol(
            "side usage needs a user-scoped tenant transaction".to_owned(),
        ));
    };
    let user_id = user_id.as_uuid();
    sqlx::query(
        "INSERT INTO usage_events \
         (id, tenant_id, user_id, run_id, provider_family, catalog_model, \
          input_tokens, cache_read_tokens, output_tokens, reasoning_tokens, \
          agent_id, purpose, cost_micro_usd, occurred_at) \
         VALUES ($1, $2, $3, NULL, $4, $5, $6, $7, $8, $9, $10, $11, $12, now())",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(user_id)
    .bind(side.provider_family)
    .bind(side.catalog_model)
    .bind(i64::try_from(usage.input_tokens).unwrap_or(i64::MAX))
    .bind(i64::try_from(usage.cache_read_tokens).unwrap_or(i64::MAX))
    .bind(i64::try_from(usage.output_tokens).unwrap_or(i64::MAX))
    .bind(i64::try_from(usage.reasoning_tokens).unwrap_or(i64::MAX))
    .bind(side.agent_id)
    .bind(side.purpose.as_str())
    .bind(side.cost_micro_usd.max(0))
    .execute(tx.conn())
    .await?;
    Ok(())
}

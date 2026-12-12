//! The candidate pool one routing turn offers the decision call (`docs/design/decision-engine.md`
//! §3.2, §3.3): the agents the caller may run, their route cards, and the lexical prefilter that
//! keeps a large pool cheap. Split from `decision.rs` so the turn orchestration stays readable.
//!
//! This module is data gathering only: it reads within the caller's `TenantTx`, and the model's
//! answer is still bounded by `agents_core::decision` before it can route anywhere.

use std::collections::{HashMap, HashSet};

use agents_auth::sessions::Principal;
use agents_core::decision::Candidate;
use agents_db::TenantTx;
use agents_kernel::{AgentId, ApiError};
use agents_runtime::routing::{AgentCard, RouteDecision as LexicalRoute, RoutingConfig, route};
use uuid::Uuid;

use super::chat_context::LIVE_TOOL_IDS;
use super::common::internal;
use crate::routes_kb_mcp::kb_grants::evaluate_kb_access;
use crate::routes_kb_mcp::mcp_grants::visible_among;
use crate::routes_kb_mcp::visible_resource_ids;

/// The most cards one decision call reads (§3.3). Only a larger pool is cut, by the lexical
/// prefilter. Keep it high: the prefilter compares words, so it drops the right agent whenever the
/// person phrases things differently, and no router can pick an agent it never saw.
pub(super) const POOL_MAX: usize = 40;

/// The agents the caller may run for one message, without those they turned off (`off`), narrowed
/// by the lexical prefilter (§3.3).
pub(super) async fn candidate_pool(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    default_agent_id: Uuid,
    off: &HashSet<Uuid>,
    query: &str,
) -> Result<(Vec<Candidate>, HashMap<Uuid, String>), ApiError> {
    let (mut cards, names) = pool_cards(tx, principal, default_agent_id).await?;
    cards.retain(|card| !off.contains(&card.agent_id.as_uuid()));
    Ok((prefilter(query, cards), names))
}

/// The caller's full routable pool, unfiltered: every published agent they may run, plus the
/// default. Agents the caller turned off are still here: routing tests measure the workspace, not
/// the admin's own choices. They read the cards once per run and prefilter per message from this list.
pub(super) async fn pool_cards(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    default_agent_id: Uuid,
) -> Result<(Vec<Candidate>, HashMap<Uuid, String>), ApiError> {
    // Read before the grants on purpose: an example added after a grant is revoked is then either
    // not read, or read and dropped. The other order could pair an old grant with new text.
    let workspace_examples = workspace_examples(tx).await?;
    let mut visible = visible_resource_ids(tx, principal.user_id, "agents", "agent", &[]).await?;
    let granted: HashSet<Uuid> = visible.iter().copied().collect();
    // The fallback must be answerable even when nobody granted it explicitly, and even when its
    // owner switched `routable` off: it is where the router abstains to.
    if !visible.contains(&default_agent_id) {
        visible.push(default_agent_id);
    }
    type CardRow = (
        Uuid,
        String,
        String,
        Vec<String>,
        Vec<Uuid>,
        Vec<Uuid>,
        Vec<Uuid>,
    );
    let rows: Vec<CardRow> = sqlx::query_as(&format!(
        "SELECT a.id, v.name, v.description, v.route_examples, v.kb_ids, {LIVE_TOOL_IDS}, \
                v.pipeline_ids \
         FROM agents a \
         JOIN agent_versions v ON v.tenant_id = a.tenant_id AND v.id = a.published_version_id \
         WHERE a.id = ANY($1) AND a.deleted_at IS NULL AND a.status = 'published' \
           AND (a.routable OR a.id = $2) \
         ORDER BY a.id",
    ))
    .bind(&visible)
    .bind(default_agent_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    if rows.is_empty() {
        return Ok((Vec::new(), HashMap::new()));
    }

    let agent_ids: Vec<Uuid> = rows.iter().map(|row| row.0).collect();
    // F4: a card may name only knowledge bases the chatting person may read; the rest count only.
    let kb_names = readable_kb_names(
        tx,
        principal.user_id,
        &rows
            .iter()
            .flat_map(|row| row.4.iter().copied())
            .collect::<Vec<_>>(),
    )
    .await?;
    let legacy_tool_ids: Vec<Uuid> = rows.iter().flat_map(|row| row.5.iter().copied()).collect();
    let legacy = tool_classifications(tx, &legacy_tool_ids).await?;
    let profile_tools = profile_tool_classifications(tx, &agent_ids).await?;
    let tool_servers: Vec<Uuid> = legacy
        .values()
        .chain(profile_tools.values().flatten())
        .map(|tool| tool.server_id)
        .collect();
    let visible_servers = visible_among(tx, principal.user_id, &tool_servers).await?;
    let mut names = HashMap::with_capacity(rows.len());
    let mut cards = Vec::with_capacity(rows.len());
    for (agent_id, name, description, mut examples, kb_ids, tool_ids, pipeline_ids) in rows {
        names.insert(agent_id, name.clone());
        // Workspace examples (`routing-examples.md`) follow the owner's published ones, repeats
        // skipped, and only for agents granted to the caller: the default is in the pool even
        // without a grant, and its examples must not follow it there.
        if granted.contains(&agent_id)
            && let Some(extra) = workspace_examples.get(&agent_id)
        {
            let mut seen: HashSet<String> = examples
                .iter()
                .map(|example| example.trim().to_lowercase())
                .collect();
            for example in extra {
                if seen.insert(example.trim().to_lowercase()) {
                    examples.push(example.clone());
                }
            }
        }
        let mut tool_names: Vec<String> = Vec::new();
        let mut hidden_tools: HashSet<Uuid> = HashSet::new();
        let mut writes = false;
        let bound = tool_ids.iter().filter_map(|id| legacy.get(id));
        for tool in bound.chain(profile_tools.get(&agent_id).into_iter().flatten()) {
            // Same rule as the knowledge bases: what the chatting person may not see only counts.
            if visible_servers.contains(&tool.server_id) {
                tool_names.push(tool.name.clone());
            } else {
                hidden_tools.insert(tool.id);
            }
            writes |= can_write_class(&tool.class);
        }
        // A pipeline is a workflow tool: it can act on the world, so two of them must never tie.
        writes |= !pipeline_ids.is_empty();
        let visible_kb_names: Vec<String> = kb_ids
            .iter()
            .filter_map(|kb_id| kb_names.get(kb_id).cloned())
            .collect();
        cards.push(Candidate {
            agent_id: AgentId::from_uuid(agent_id),
            name,
            description,
            examples,
            capabilities: capabilities_line(
                kb_ids.len(),
                &visible_kb_names,
                &tool_names,
                hidden_tools.len(),
                pipeline_ids.len(),
                writes,
            ),
            can_write: writes,
            is_default: agent_id == default_agent_id,
        });
    }
    Ok((cards, names))
}

/// Every workspace example in the tenant by agent, oldest first. At most eight per agent.
async fn workspace_examples(tx: &mut TenantTx<'_>) -> Result<HashMap<Uuid, Vec<String>>, ApiError> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT agent_id, text FROM routing_examples ORDER BY created_at ASC, id ASC",
    )
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let mut by_agent: HashMap<Uuid, Vec<String>> = HashMap::new();
    for (agent_id, text) in rows {
        by_agent.entry(agent_id).or_default().push(text);
    }
    Ok(by_agent)
}

/// Narrows a full pool for one message (§3.3). Routing tests prefilter each message from cards
/// read once, so this is the same narrowing chat applies.
pub(super) fn prefilter_cards(query: &str, cards: Vec<Candidate>) -> Vec<Candidate> {
    prefilter(query, cards)
}

/// The single card a fixed session offers the call: the agent that will answer anyway.
pub(super) async fn single_card(
    tx: &mut TenantTx<'_>,
    agent_id: Uuid,
    default_agent_id: Uuid,
) -> Result<Vec<Candidate>, ApiError> {
    type CardRow = (Uuid, String, String, Vec<String>);
    let row: Option<CardRow> = sqlx::query_as(
        "SELECT a.id, v.name, v.description, v.route_examples \
         FROM agents a \
         JOIN agent_versions v ON v.tenant_id = a.tenant_id AND v.id = a.published_version_id \
         WHERE a.id = $1 AND a.deleted_at IS NULL",
    )
    .bind(agent_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(row
        .map(|(id, name, description, examples)| Candidate {
            agent_id: AgentId::from_uuid(id),
            name,
            description,
            examples,
            capabilities: String::new(),
            can_write: false,
            is_default: id == default_agent_id,
        })
        .into_iter()
        .collect())
}

#[derive(Clone, sqlx::FromRow)]
struct PoolTool {
    id: Uuid,
    server_id: Uuid,
    name: String,
    class: String,
}

/// The MCP tools a version binds directly, by tool id.
async fn tool_classifications(
    tx: &mut TenantTx<'_>,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, PoolTool>, ApiError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<PoolTool> = sqlx::query_as(
        "SELECT id, server_id, tool_name AS name, capability_classification AS class \
         FROM mcp_tools WHERE id = ANY($1) AND approval_policy <> 'disabled'",
    )
    .bind(ids)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(rows.into_iter().map(|tool| (tool.id, tool)).collect())
}

/// The tools reachable through an agent's MCP profiles, by agent id.
async fn profile_tool_classifications(
    tx: &mut TenantTx<'_>,
    agent_ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<PoolTool>>, ApiError> {
    let rows: Vec<(Uuid, Uuid, Uuid, String, String)> = sqlx::query_as(
        "SELECT p.agent_id, t.id, t.server_id, t.tool_name, t.capability_classification \
         FROM agent_mcp_profiles p \
         JOIN mcp_tools t ON t.tenant_id = p.tenant_id AND t.server_id = p.server_id \
         WHERE p.agent_id = ANY($1) AND p.is_enabled AND p.hitl_policy <> 'disabled' \
           AND t.approval_policy <> 'disabled'",
    )
    .bind(agent_ids)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let mut by_agent: HashMap<Uuid, Vec<PoolTool>> = HashMap::new();
    for (agent_id, id, server_id, name, class) in rows {
        by_agent.entry(agent_id).or_default().push(PoolTool {
            id,
            server_id,
            name,
            class,
        });
    }
    Ok(by_agent)
}

/// `write` and `destructive` act on the world. `unknown` is treated as `write`: a tool whose
/// classification nobody has established must not be assumed harmless (§3.5).
fn can_write_class(class: &str) -> bool {
    matches!(class, "write" | "destructive" | "unknown")
}

/// The names of the given knowledge bases the user may read, keyed by KB id (F4). A base the
/// caller cannot read is absent here, so its name can never reach a card; it is only counted.
async fn readable_kb_names(
    tx: &mut TenantTx<'_>,
    user: agents_kernel::UserId,
    kb_ids: &[Uuid],
) -> Result<HashMap<Uuid, String>, ApiError> {
    let mut unique: Vec<Uuid> = kb_ids.to_vec();
    unique.sort_unstable();
    unique.dedup();
    if unique.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, name FROM knowledge_base_refs WHERE id = ANY($1)")
            .bind(&unique)
            .fetch_all(tx.conn())
            .await
            .map_err(|_| internal())?;
    let mut readable = HashMap::new();
    for (kb_id, name) in rows {
        let can_view = evaluate_kb_access(tx, user, kb_id)
            .await?
            .is_some_and(|access| access.can_view);
        if can_view {
            readable.insert(kb_id, name);
        }
    }
    Ok(readable)
}

/// One KB name as the card may show it: folded to a single line and cut to 60 characters (F4).
fn fold_kb_name(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(60)
        .collect()
}

/// One line describing what an agent can use, so the router can tell "answers from documents" from
/// "sends mail". Knowledge bases the caller may read are named (up to three, sorted); every other
/// base the agent has is only counted in the `(+N more)` tail (F4).
fn capabilities_line(
    kb_count: usize,
    visible_kb_names: &[String],
    tool_names: &[String],
    hidden_tool_count: usize,
    pipeline_count: usize,
    writes: bool,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut folded: Vec<String> = visible_kb_names
        .iter()
        .map(|name| fold_kb_name(name))
        .filter(|name| !name.is_empty())
        .collect();
    folded.sort_unstable();
    folded.dedup();
    if kb_count > 0 && folded.is_empty() {
        // Nothing the caller may read is named: the bases are only counted, as before F4.
        if kb_count == 1 {
            parts.push("1 knowledge base".to_owned());
        } else {
            parts.push(format!("{kb_count} knowledge bases"));
        }
    } else if !folded.is_empty() {
        let shown = folded.len().min(3);
        let shown_names: Vec<&str> = folded.iter().take(shown).map(String::as_str).collect();
        let mut part = format!("knowledge: {}", shown_names.join(", "));
        let unnamed = kb_count.saturating_sub(shown);
        if unnamed > 0 {
            part.push_str(&format!(" (+{unnamed} more)"));
        }
        parts.push(part);
    }
    if pipeline_count > 0 {
        parts.push(format!("{pipeline_count} workflows"));
    }
    let mut shown: Vec<&str> = tool_names
        .iter()
        .map(String::as_str)
        .filter(|name| !name.trim().is_empty())
        .collect();
    shown.sort_unstable();
    shown.dedup();
    shown.truncate(3);
    match (shown.is_empty(), hidden_tool_count) {
        (true, 0) => {}
        (true, 1) => parts.push("1 tool".to_owned()),
        (true, count) => parts.push(format!("{count} tools")),
        (false, 0) => parts.push(format!("tools: {}", shown.join(", "))),
        (false, count) => parts.push(format!("tools: {} (+{count} more)", shown.join(", "))),
    }
    if parts.is_empty() {
        return "no knowledge bases or tools".to_owned();
    }
    if writes {
        parts.push("can act".to_owned());
    }
    parts.join(" · ")
}

/// Narrow a large pool to the agents that share the most words with the turn (§3.3).
///
/// Reuses the runtime's lexical router, which is already the eval harness's matcher: the prefilter
/// only has to be cheap and roughly right, because the decision call makes the real choice. The
/// default agents always survive it, since they are where an abstention lands.
fn prefilter(query: &str, cards: Vec<Candidate>) -> Vec<Candidate> {
    if cards.len() <= POOL_MAX {
        return cards;
    }
    let mut kept: Vec<Candidate> = cards
        .iter()
        .filter(|card| card.is_default)
        .cloned()
        .collect();
    let mut rest: Vec<Candidate> = cards.into_iter().filter(|card| !card.is_default).collect();
    while kept.len() < POOL_MAX && !rest.is_empty() {
        let lexical: Vec<AgentCard> = rest.iter().map(lexical_card).collect();
        let Some(first) = lexical.first().map(|card| card.agent_id) else {
            break;
        };
        let chosen = match route(
            query,
            &lexical,
            RoutingConfig {
                // Zero keeps every score a match, so the function returns the best candidate even
                // when the turn shares no word with it; a prefilter must always make progress.
                similarity_threshold: 0.0,
                default_agent_id: first,
            },
        ) {
            LexicalRoute::Matched { agent_id, .. } | LexicalRoute::Default { agent_id } => agent_id,
        };
        let Some(position) = rest.iter().position(|card| card.agent_id == chosen) else {
            break;
        };
        kept.push(rest.remove(position));
    }
    kept
}

fn lexical_card(card: &Candidate) -> AgentCard {
    AgentCard {
        agent_id: card.agent_id,
        name: card.name.clone(),
        description: format!("{} {}", card.description, card.capabilities),
        tags: card.examples.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(name: &str, default: bool) -> Candidate {
        Candidate {
            agent_id: AgentId::new(),
            name: name.to_owned(),
            description: "answers from documents".to_owned(),
            examples: vec!["What does our policy say?".to_owned()],
            capabilities: "1 knowledge base".to_owned(),
            can_write: false,
            is_default: default,
        }
    }

    #[test]
    fn a_small_pool_is_left_alone() {
        let cards: Vec<Candidate> = (0..POOL_MAX).map(|_| card("a", false)).collect();
        assert_eq!(prefilter("anything", cards.clone()).len(), cards.len());
    }

    #[test]
    fn a_large_pool_is_cut_and_always_keeps_the_default() {
        let mut cards: Vec<Candidate> = (0..POOL_MAX + 8)
            .map(|_| card("specialist", false))
            .collect();
        let default = card("Just Chat", true);
        let default_id = default.agent_id;
        cards.push(default);
        let kept = prefilter("leave policy", cards);
        assert_eq!(kept.len(), POOL_MAX);
        assert!(kept.iter().any(|card| card.agent_id == default_id));
    }

    #[test]
    fn an_unknown_capability_class_counts_as_writing() {
        assert!(can_write_class("unknown"));
        assert!(can_write_class("write"));
        assert!(can_write_class("destructive"));
        assert!(!can_write_class("read_only"));
    }

    #[test]
    fn the_capability_line_says_what_the_agent_can_use() {
        assert_eq!(
            capabilities_line(2, &[], &["send_email".to_owned()], 0, 0, true),
            "2 knowledge bases · tools: send_email · can act"
        );
        assert_eq!(
            capabilities_line(0, &[], &[], 0, 0, false),
            "no knowledge bases or tools"
        );
        assert_eq!(
            capabilities_line(0, &[], &["send_email".to_owned()], 2, 0, true),
            "tools: send_email (+2 more) · can act"
        );
        assert_eq!(capabilities_line(0, &[], &[], 1, 0, false), "1 tool");
        assert_eq!(
            capabilities_line(1, &[], &[], 0, 1, true),
            "1 knowledge base · 1 workflows · can act"
        );
    }

    #[test]
    fn readable_knowledge_bases_are_named_sorted_and_the_rest_counted() {
        // F4: names the caller may read, folded to one line, sorted, at most three shown; bases
        // beyond those (unreadable or unnamed) surface only as the (+N more) count.
        assert_eq!(
            capabilities_line(
                4,
                &[
                    "  Travel\nPolicy ".to_owned(),
                    "HR Policies".to_owned(),
                    "Payroll".to_owned(),
                    "Benefits".to_owned(),
                ],
                &[],
                0,
                0,
                false,
            ),
            "knowledge: Benefits, HR Policies, Payroll (+1 more)"
        );
        // One readable base plus one the caller cannot read: named once, counted once.
        assert_eq!(
            capabilities_line(2, &["HR Policies".to_owned()], &[], 0, 0, false),
            "knowledge: HR Policies (+1 more)"
        );
        let long = "a".repeat(70);
        let line = capabilities_line(1, &[long], &[], 0, 0, false);
        assert_eq!(line, format!("knowledge: {}", "a".repeat(60)));
    }
}

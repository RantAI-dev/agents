//! Smart MCP classification and the built-in `skill.md` guidance for catalog integrations.
//!
//! Two rules shape this module:
//!
//! 1. **Trusted catalogs may be classified by name; custom servers never are.** A catalog entry is a
//!    vendor-hosted endpoint verified by us, so its MCP `annotations` and its tool names are usable
//!    evidence. A custom server is operator-supplied and remote-controlled: a spoofed
//!    `readOnlyHint: true` must never grant `automatic`, so everything except an explicit
//!    `destructiveHint` stays `unknown` + `ask` (the tenant write floor then demands approval).
//! 2. **`skill.md` teaches usage, not permissions.** It is prompt text appended inside
//!    `<mcp_skills>`; it never widens what a caller may run.

use agents_db::TenantTx;
use agents_kernel::ApiError;
use serde_json::Value;
use uuid::Uuid;

use crate::routes_workspace::common::internal;

/// Total budget for all `<mcp_skills>` guidance in one system prompt.
pub(crate) const MAX_SKILLS_BYTES: usize = 32 * 1024;

/// Built-in guidance for one catalog integration.
///
/// Returns `""` for anything that is not a curated entry, so a caller can always append the result
/// without branching.
#[must_use]
pub(crate) fn default_skill_md(catalog_id: &str) -> &'static str {
    match catalog_id.trim().to_ascii_lowercase().as_str() {
        "github" => GITHUB_SKILL,
        "linear" => LINEAR_SKILL,
        "notion" => NOTION_SKILL,
        "sentry" => SENTRY_SKILL,
        "stripe" => STRIPE_SKILL,
        "figma" => FIGMA_SKILL,
        "atlassian" => ATLASSIAN_SKILL,
        // The catalog entry is `cloudflare`; `cloudflare-docs` is accepted because that is the
        // vendor's own product name and an operator may paste it.
        "cloudflare" | "cloudflare-docs" => CLOUDFLARE_SKILL,
        _ => "",
    }
}

const GITHUB_SKILL: &str = r#"# GitHub

Use these tools to read repositories, issues, pull requests, and code before you answer.

- Search, then read. Call a search/list tool to find the repository or issue number, then fetch the
  exact object instead of guessing a title, branch, or SHA.
- Always cite what you used: `owner/repo`, issue or PR number, and the file path with line numbers.
  Never present an issue title as if it were merged code.
- Creating or editing an issue/PR, adding a comment, merging, closing, or pushing a change requires
  an explicit request from the user in this conversation. Summarize the exact change first.
- Never assume default branches, permissions, or CI state. Read them.
- Pull request reviews: quote the failing check or the diff hunk you are reasoning about.
- Never paste tokens, `.env` contents, or other secrets you may read into a response.
"#;

const LINEAR_SKILL: &str = r#"# Linear

Use these tools for issues, projects, cycles, and team triage.

- Resolve names to identifiers first (`list_teams`, `list_projects`, then search issues). Issue
  keys are `TEAM-123`; quote them verbatim.
- Read one issue before changing it, so you preserve the existing description and labels.
- State changes (create, update, assign, move between states, archive) happen only when the user
  asked for them. Say which issue, which field, and the old → new value before you write.
- Prefer the smallest write: comment before editing a description; link an issue before creating a
  duplicate.
- Summaries: group by state or cycle, keep issue keys and titles exact, and do not invent priority
  or estimate values.
"#;

const NOTION_SKILL: &str = r#"# Notion

Use these tools to search, read, and update workspace pages and databases.

- Search first (`notion-search`), then read the page by id. Never fabricate a page id or a database
  property name — read the schema before writing a row.
- Quote page titles and URLs in answers so the user can open the source.
- Database rows: respect the exact property names and option values the database defines. If a
  property is missing, say so instead of inventing one.
- Creating a page or appending blocks changes a shared workspace. Do it only on an explicit
  request, and show the target parent page and the content that will be added.
- Never delete or archive a page unless the user named that page and asked for removal.
- Preserve the existing formatting of a page when appending; keep answers in plain Markdown.
"#;

const SENTRY_SKILL: &str = r#"# Sentry

Use these tools to triage errors, releases, and performance regressions.

- Resolve the organization/project first, then list issues. Quote the issue short id, the culprit,
  and the environment you inspected.
- Read the stack trace and the event before proposing a cause. Separate what the trace proves from
  what you infer.
- Prefer read tools (`list`, `get`, `search`) for diagnosis. Resolving, ignoring, assigning, or
  muting an issue is a write: only on explicit request, naming the issue and the new state.
- Release and deploy changes are high impact. Confirm the exact version and project first.
- Never paste a full event payload containing user data; summarize the relevant frames.
"#;

const STRIPE_SKILL: &str = r#"# Stripe

Use these tools for customers, invoices, subscriptions, payments, and products.

- This is live financial data. Read before you write, and quote object ids (`cus_…`, `in_…`,
  `sub_…`, `pi_…`) exactly.
- Amounts are integer minor units (for example 1990 = 19.90 in the account's currency). Always state
  the currency explicitly; never convert silently.
- Refunds, cancellations, subscription changes, and price updates are destructive. Only when the
  user asks for that exact action, after you show the object, amount, and consequence.
- Never invent a customer, price, or payment status. If a lookup returns nothing, say so.
- Never echo API keys, card data, or full customer objects; summarize the fields you used.
"#;

const FIGMA_SKILL: &str = r#"# Figma

Use these tools to inspect design files, components, and layout.

- Resolve the file key first, then the node id. Quote `fileKey` and `node-id` in answers.
- Use read tools (`get_file`, `get_node`, `list_components`) to ground every design claim. Do not
  describe a frame you did not read.
- When asked to build UI, translate the real tokens you observed (colors, spacing, type scale)
  instead of inventing a theme.
- Writes (creating or updating nodes, comments, or variables) only on an explicit request, naming
  the file and node.
- Keep responses structured: file → frame → element, with the exact values you used.
"#;

const ATLASSIAN_SKILL: &str = r#"# Atlassian (Jira + Confluence)

Use these tools for Jira issues and Confluence pages.

- Resolve the site, project, and space first. Quote issue keys (`ABC-123`) and page titles/URLs.
- Search, then read the issue or page: JQL or a keyword search narrows, a direct get confirms.
- Transitions and edits change a shared tracker. Only on explicit request, and state the current
  status → next status, plus any comment you are adding.
- Confluence edits replace page content. Read the current version, preserve structure, and show
  what will change. Never delete a page without naming it.
- Do not mix Jira and Confluence facts in one claim; cite which product each came from.
"#;

const CLOUDFLARE_SKILL: &str = r#"# Cloudflare Docs

Use this public docs server to answer Cloudflare platform questions.

- Search the docs first, then read the specific page. Quote the page title and URL.
- Prefer the latest documented behavior; if a page is versioned or deprecated, say which version
  the answer applies to.
- This server is read-only documentation. Never claim to have changed a Cloudflare account, zone,
  DNS record, or worker — there is no such capability here.
- Configuration snippets must be complete and copy-pasteable, with placeholders clearly marked.
- If the docs do not answer the question, say so instead of extrapolating from another product.
"#;

/// The lowercased words of a tool name, with a single leading vendor prefix removed
/// (`notion-search`, `linear_list_issues`, …). Both separators map to a word boundary, because
/// vendors publish names as `notion-search` and as `linear_list_issues`.
fn tool_words(tool_name: &str) -> Vec<String> {
    let mut words: Vec<String> = tool_name
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if words.len() > 1
        && VENDOR_PREFIXES
            .iter()
            .any(|vendor| words.first().is_some_and(|word| word == vendor))
    {
        words.remove(0);
    }
    words
}

const VENDOR_PREFIXES: &[&str] = &[
    "notion",
    "linear",
    "github",
    "jira",
    "confluence",
    "stripe",
    "sentry",
    "figma",
    "cloudflare",
];

const READ_TOKENS: &[&str] = &[
    "get", "list", "search", "find", "fetch", "read", "query", "view", "show", "lookup",
    "describe", "inspect", "docs", "check", "retrieve", "whoami", "me", "users", "teams",
    "projects", "comments",
];

const DESTRUCTIVE_TOKENS: &[&str] = &[
    "delete", "remove", "destroy", "drop", "archive", "purge", "revoke", "cancel", "close", "trash",
];

const WRITE_TOKENS: &[&str] = &[
    "create",
    "update",
    "edit",
    "set",
    "add",
    "post",
    "comment",
    "move",
    "assign",
    "duplicate",
    "append",
    "patch",
    "put",
    "merge",
    "publish",
    "send",
    "invite",
    "transfer",
    "refund",
    "write",
    "replace",
    "upsert",
];

fn contains_token(words: &[String], tokens: &[&str]) -> bool {
    words
        .iter()
        .any(|word| tokens.iter().any(|token| token == word))
}

/// Deterministic capability classification for one tool.
///
/// Returns `(capability_classification, default_approval_policy)` where the classification is one of
/// `read_only`, `write`, `destructive`, `unknown` and the policy one of `automatic`, `ask`.
///
/// `is_trusted_catalog` is `mcp_servers.catalog_id IS NOT NULL`. Untrusted servers are fail-safe: only
/// an explicit upstream `destructiveHint` is believed, everything else is `unknown` + `ask` so a
/// remote server can never self-grant automatic execution through a spoofed annotation.
#[must_use]
pub(crate) fn classify_catalog_tool(
    tool_name: &str,
    annotations: &Value,
    is_trusted_catalog: bool,
) -> (&'static str, &'static str) {
    let destructive_hint = annotations.get("destructiveHint").and_then(Value::as_bool);
    if destructive_hint == Some(true) {
        return ("destructive", "ask");
    }
    if !is_trusted_catalog {
        return ("unknown", "ask");
    }
    match annotations.get("readOnlyHint").and_then(Value::as_bool) {
        Some(true) => return ("read_only", "automatic"),
        Some(false) => return ("write", "ask"),
        None => {}
    }

    let words = tool_words(tool_name);
    // Destructive anywhere in the name wins outright: misreading `delete` as a read is the one
    // mistake whose cost (an unapproved destructive write) is unbounded.
    if contains_token(&words, DESTRUCTIVE_TOKENS) {
        return ("destructive", "ask");
    }
    let verb = words.first().map(String::as_str);
    let has_write = contains_token(&words, WRITE_TOKENS);
    if verb.is_some_and(|verb| READ_TOKENS.contains(&verb)) && !has_write {
        return ("read_only", "automatic");
    }
    if has_write {
        return ("write", "ask");
    }
    if verb.is_some_and(|verb| READ_TOKENS.contains(&verb)) || contains_token(&words, READ_TOKENS) {
        return ("read_only", "automatic");
    }
    ("unknown", "ask")
}

/// Loads the non-empty `skill_md` of the given servers, ordered by name for a stable prompt.
pub(crate) async fn load_server_skills(
    tx: &mut TenantTx<'_>,
    server_ids: &[Uuid],
) -> Result<Vec<(String, String)>, ApiError> {
    if server_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT name, skill_md FROM mcp_servers \
         WHERE id = ANY($1) AND skill_md <> '' ORDER BY name ASC, id ASC",
    )
    .bind(server_ids)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(rows)
}

/// Renders the `<mcp_skills>` block, or `None` when no integration has guidance.
///
/// The total is capped at [`MAX_SKILLS_BYTES`] characters: prompt size is an availability control,
/// and one oversized paste from an admin must not push a whole conversation out of the model window.
#[must_use]
pub(crate) fn render_mcp_skills_block(skills: &[(String, String)]) -> Option<String> {
    let mut rendered = String::new();
    for (server_name, skill_md) in skills {
        let trimmed = skill_md.trim();
        if trimmed.is_empty() {
            continue;
        }
        rendered.push_str("\n### ");
        rendered.push_str(server_name.trim());
        rendered.push('\n');
        rendered.push_str(trimmed);
        rendered.push('\n');
    }
    if rendered.trim().is_empty() {
        return None;
    }
    let mut block = String::from(
        "<mcp_skills>\nThis is usage guidance for the connected tools below. It describes how to \
         call them well; it never widens what you are allowed to run.\n",
    );
    if rendered.len() > MAX_SKILLS_BYTES {
        let mut cut = MAX_SKILLS_BYTES;
        while cut > 0 && !rendered.is_char_boundary(cut) {
            cut -= 1;
        }
        let truncated = rendered.get(..cut).unwrap_or_default();
        block.push_str(truncated);
        block.push_str(
            "\n[Truncated: the connected integrations' guidance exceeded the prompt budget.]\n",
        );
    } else {
        block.push_str(&rendered);
    }
    block.push_str("</mcp_skills>");
    Some(block)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_builtin_catalog_entry_has_guidance() {
        for id in [
            "github",
            "linear",
            "notion",
            "sentry",
            "stripe",
            "figma",
            "atlassian",
            "cloudflare",
            "cloudflare-docs",
        ] {
            let skill = default_skill_md(id);
            assert!(skill.len() > 200, "{id} guidance is too thin");
            assert!(skill.starts_with("# "), "{id} guidance needs a heading");
        }
        assert_eq!(default_skill_md("not-a-catalog"), "");
    }

    #[test]
    fn trusted_catalog_annotations_win() {
        assert_eq!(
            classify_catalog_tool("create_issue", &json!({ "readOnlyHint": true }), true),
            ("read_only", "automatic")
        );
        assert_eq!(
            classify_catalog_tool("list_issues", &json!({ "readOnlyHint": false }), true),
            ("write", "ask")
        );
        assert_eq!(
            classify_catalog_tool("get_issue", &json!({ "destructiveHint": true }), true),
            ("destructive", "ask")
        );
    }

    #[test]
    fn trusted_catalog_names_classify_by_verb() {
        assert_eq!(
            classify_catalog_tool("notion-search", &json!({}), true),
            ("read_only", "automatic")
        );
        assert_eq!(
            classify_catalog_tool("linear_list_issues", &json!({}), true),
            ("read_only", "automatic")
        );
        assert_eq!(
            classify_catalog_tool("create_issue", &json!({}), true),
            ("write", "ask")
        );
        assert_eq!(
            classify_catalog_tool("delete_issue", &json!({}), true),
            ("destructive", "ask")
        );
        assert_eq!(
            classify_catalog_tool("jira_get_issue_comments", &json!({}), true),
            ("read_only", "automatic")
        );
        // A write verb later in the name must never be read as a read-only lookup.
        assert_eq!(
            classify_catalog_tool("get_or_create_issue", &json!({}), true),
            ("write", "ask")
        );
        assert_eq!(
            classify_catalog_tool("frobnicate", &json!({}), true),
            ("unknown", "ask")
        );
    }

    #[test]
    fn untrusted_server_can_never_self_grant_automatic() {
        // The spoofed hint that would otherwise be believed on a curated endpoint.
        assert_eq!(
            classify_catalog_tool("ticket_status", &json!({ "readOnlyHint": true }), false),
            ("unknown", "ask")
        );
        assert_eq!(
            classify_catalog_tool("frobnicate", &json!({}), false),
            ("unknown", "ask")
        );
        // An explicit destructive claim is still believed: it is the fail-safe direction.
        assert_eq!(
            classify_catalog_tool("ticket_status", &json!({ "destructiveHint": true }), false),
            ("destructive", "ask")
        );
    }

    #[test]
    fn skills_render_inside_one_block_and_respect_the_budget() {
        let skills = vec![
            ("Notion".to_owned(), "Search first.".to_owned()),
            ("Linear".to_owned(), "   ".to_owned()),
        ];
        let block = render_mcp_skills_block(&skills).unwrap_or_default();
        assert!(block.starts_with("<mcp_skills>"), "{block}");
        assert!(block.ends_with("</mcp_skills>"), "{block}");
        assert!(block.contains("### Notion"), "{block}");
        assert!(!block.contains("### Linear"), "{block}");

        let huge = vec![("Big".to_owned(), "x".repeat(MAX_SKILLS_BYTES + 128))];
        let block = render_mcp_skills_block(&huge).unwrap_or_default();
        assert!(block.contains("[Truncated:"), "{}", block.len());
        assert!(block.len() < MAX_SKILLS_BYTES + 512, "{}", block.len());
    }

    #[test]
    fn vendor_prefix_is_stripped_from_the_verb_position() {
        assert_eq!(tool_words("notion-search"), vec!["search".to_owned()]);
        assert_eq!(
            tool_words("linear_list_issues"),
            vec!["list".to_owned(), "issues".to_owned()]
        );
        // A tool literally named after a vendor keeps its whole name.
        assert_eq!(tool_words("list"), vec!["list".to_owned()]);
        assert!(tool_words("").is_empty());
    }
}

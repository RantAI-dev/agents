//! What a turn replays of the answers before it, and where the current Prism source replaces an
//! older copy.
//!
//! An answer keeps the source it wrote, and a model asked for a small change often copies the
//! nearest one, so whatever the person edited since was lost. Only the most recent answer that
//! saved the same Prism, as the same kind, shows the current source; every older answer keeps what
//! it actually wrote, so a comparison or an undo still sees the real history.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use agents_db::TenantTx;
use agents_kernel::ApiError;
use agents_sandbox::artifact_tags::{next_tag, parse_attributes, slugify};
use uuid::Uuid;

use super::answer_outcome::replayable_message;
use super::common::internal;
use super::prism_turn::SourceBudget;

/// A Prism whose whole current source this turn's prompt carries, as the model was shown it.
pub(crate) struct CurrentSource {
    /// The tag id the chat writes this Prism under.
    pub(crate) tag: String,
    pub(crate) prism_id: Uuid,
    /// Lowercase Prism kind, compared with an answer tag's `kind`.
    pub(crate) kind: String,
    pub(crate) body: String,
}

/// The replayable turns of a chat, oldest first, with each turn's message id.
pub(crate) struct ReplayHistory {
    pub(crate) turns: Vec<(String, String)>,
    ids: Vec<String>,
}

/// The last 24 replayable messages. Withdrawn answers and refused prompts never reach a model:
/// replaying that text would launder a policy violation into the next turn.
pub(crate) async fn load_replay_history(
    tx: &mut TenantTx<'_>,
    chat: Uuid,
) -> Result<ReplayHistory, ApiError> {
    // `#>> '{}'` unwraps the JSONB string column into plain text.
    let rows = sqlx::query_as::<_, (String, String, String)>(&format!(
        "SELECT m.id::text, m.role, m.content #>> '{{}}'::text[] FROM chat_messages m
         WHERE m.session_id = $1 AND {} ORDER BY m.seq DESC LIMIT 24",
        replayable_message()
    ))
    .bind(chat)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let (ids, turns) = rows
        .into_iter()
        .rev()
        .map(|(id, role, content)| (id, (role, content)))
        .unzip();
    Ok(ReplayHistory { turns, ids })
}

/// Puts the current source into the most recent answer that saved each Prism the prompt carries.
///
/// # Errors
/// A failed read of the chat's saved occurrences.
pub(crate) async fn refresh_older_sources(
    tx: &mut TenantTx<'_>,
    chat: Uuid,
    budget: &mut SourceBudget,
    history: &mut ReplayHistory,
) -> Result<(), ApiError> {
    if budget.whole.is_empty() {
        return Ok(());
    }
    let rows = sqlx::query_as::<_, (String, String, Uuid)>(
        "SELECT message_id, slug, prism_id FROM chat_prism_occurrences \
         WHERE tenant_id = $1 AND chat_id = $2 AND outcome = 'saved'",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(chat)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let saved: HashMap<(String, String), Uuid> = rows
        .into_iter()
        .map(|(message, slug, prism)| ((message, slug), prism))
        .collect();
    let mut remaining = budget.remaining;
    refresh_turns(history, &saved, &budget.whole, &mut remaining);
    budget.spend(budget.remaining.saturating_sub(remaining));
    Ok(())
}

/// The pure part of [`refresh_older_sources`]: `saved` maps a message id and binding slug to the
/// Prism that answer saved. A refreshed copy is spent from `remaining`; one that does not fit,
/// or whose body holds a closing tag, leaves the answer as written.
fn refresh_turns(
    history: &mut ReplayHistory,
    saved: &HashMap<(String, String), Uuid>,
    current: &[CurrentSource],
    remaining: &mut usize,
) {
    let mut done: HashSet<Uuid> = HashSet::new();
    for (index, (role, text)) in history.turns.iter_mut().enumerate().rev() {
        if role != "assistant" || done.len() == current.len() {
            continue;
        }
        let Some(message) = history.ids.get(index) else {
            continue;
        };
        let mut tags = Vec::new();
        let mut at = 0_usize;
        while let Some(tag) = next_tag(text, at) {
            at = tag.end;
            tags.push(tag);
        }
        // Newest first within an answer too: a later tag is the answer's final word on it.
        let mut replace: Vec<(usize, String)> = Vec::new();
        for (position, tag) in tags.iter().enumerate().rev() {
            if !tag.closed || tag.body.trim().is_empty() {
                continue;
            }
            let attrs = parse_attributes(&tag.attrs);
            let id = attrs.get("id").map(|id| slugify(id)).unwrap_or_default();
            let kind = attrs
                .get("kind")
                .map(|kind| kind.trim().to_ascii_lowercase())
                .unwrap_or_default();
            let Some(source) = current.iter().find(|c| {
                c.tag == id
                    && c.kind == kind
                    && !done.contains(&c.prism_id)
                    && saved.get(&(message.clone(), id.clone())) == Some(&c.prism_id)
            }) else {
                continue;
            };
            // This is the most recent copy of that Prism: it gets the current source or, when
            // that cannot be shown here, stays as written. Older copies are never touched.
            done.insert(source.prism_id);
            let cost = source.body.chars().count();
            if cost > *remaining
                || source
                    .body
                    .to_ascii_lowercase()
                    .contains("</rantai-artifact")
            {
                continue;
            }
            *remaining = remaining.saturating_sub(cost);
            replace.push((position, source.body.clone()));
        }
        if replace.is_empty() {
            continue;
        }
        let mut out = String::with_capacity(text.len());
        let mut at = 0_usize;
        for (position, tag) in tags.iter().enumerate() {
            out.push_str(text.get(at..tag.start).unwrap_or_default());
            match replace.iter().find(|(p, _)| *p == position) {
                Some((_, body)) => {
                    let _ = write!(
                        out,
                        "<rantai-artifact{}>\n{}\n</rantai-artifact>",
                        tag.attrs,
                        body.trim_matches('\n')
                    );
                }
                None => out.push_str(text.get(tag.start..tag.end).unwrap_or_default()),
            }
            at = tag.end;
        }
        out.push_str(text.get(at..).unwrap_or_default());
        *text = out;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CALC: Uuid = Uuid::from_u128(1);
    const OTHER: Uuid = Uuid::from_u128(2);

    fn tag(id: &str, kind: &str, body: &str) -> String {
        format!(
            "<rantai-artifact id=\"{id}\" kind=\"{kind}\" title=\"a > b\">{body}</rantai-artifact>"
        )
    }

    fn source(prism_id: Uuid, kind: &str, body: &str) -> CurrentSource {
        CurrentSource {
            tag: "calc".to_owned(),
            prism_id,
            kind: kind.to_owned(),
            body: body.to_owned(),
        }
    }

    fn history(answers: &[&str]) -> ReplayHistory {
        let mut turns = Vec::new();
        let mut ids = Vec::new();
        for (n, answer) in answers.iter().enumerate() {
            turns.push(("user".to_owned(), (*answer).to_owned()));
            ids.push(format!("u{n}"));
            turns.push(("assistant".to_owned(), (*answer).to_owned()));
            ids.push(format!("a{n}"));
        }
        ReplayHistory { turns, ids }
    }

    fn saved(pairs: &[(&str, Uuid)]) -> HashMap<(String, String), Uuid> {
        pairs
            .iter()
            .map(|(message, prism)| (((*message).to_owned(), "calc".to_owned()), *prism))
            .collect()
    }

    fn answer(history: &ReplayHistory, n: usize) -> &str {
        history
            .turns
            .get(n * 2 + 1)
            .map(|t| t.1.as_str())
            .unwrap_or_default()
    }

    #[test]
    fn only_the_most_recent_answer_shows_the_current_source_and_older_ones_keep_theirs() {
        let first = format!("Made it.\n{}", tag("calc", "react", "price = 100"));
        let second = format!("Changed.\n{} done", tag("calc", "react", "price = 200"));
        let mut h = history(&[&first, &second]);
        let mut remaining = 1_000;
        refresh_turns(
            &mut h,
            &saved(&[("a0", CALC), ("a1", CALC)]),
            &[source(CALC, "react", "price = 300")],
            &mut remaining,
        );
        assert_eq!(answer(&h, 0), first, "the older answer keeps what it wrote");
        let expected = second.replace(">price = 200<", ">\nprice = 300\n<");
        assert_eq!(answer(&h, 1), expected);
        assert_eq!(
            h.turns.get(2).map(|t| t.1.as_str()),
            Some(second.as_str()),
            "user text kept"
        );
        assert_eq!(remaining, 1_000 - "price = 300".len(), "the copy is spent");
    }

    #[test]
    fn a_reused_slug_of_another_prism_or_kind_keeps_its_own_body() {
        let react = tag("calc", "react", "price = 100");
        let mut h = history(&[&react]);
        let mut remaining = 1_000;
        // Same slug, but that answer saved another Prism.
        refresh_turns(
            &mut h,
            &saved(&[("a0", OTHER)]),
            &[source(CALC, "react", "price = 300")],
            &mut remaining,
        );
        assert_eq!(answer(&h, 0), react);
        // Same Prism and slug, but the tag is another kind than the Prism is now.
        refresh_turns(
            &mut h,
            &saved(&[("a0", CALC)]),
            &[source(CALC, "html", "<p>now html</p>")],
            &mut remaining,
        );
        assert_eq!(answer(&h, 0), react);
        // Never saved at all (an Incognito or refused answer).
        refresh_turns(
            &mut h,
            &saved(&[]),
            &[source(CALC, "react", "x")],
            &mut remaining,
        );
        assert_eq!(answer(&h, 0), react);
        assert_eq!(remaining, 1_000);
    }

    #[test]
    fn a_source_over_the_budget_or_holding_a_closing_tag_leaves_every_answer_as_written() {
        let one = tag("calc", "react", "price = 100");
        let two = tag("calc", "react", "price = 200");
        let ids = saved(&[("a0", CALC), ("a1", CALC)]);

        let mut h = history(&[&one, &two]);
        let mut tight = 4;
        refresh_turns(
            &mut h,
            &ids,
            &[source(CALC, "react", "price = 300")],
            &mut tight,
        );
        assert_eq!((answer(&h, 0), answer(&h, 1)), (one.as_str(), two.as_str()));
        assert_eq!(tight, 4);

        let mut h = history(&[&one, &two]);
        let mut remaining = 1_000;
        let closing = source(CALC, "react", "a </RANTAI-artifact> b");
        refresh_turns(&mut h, &ids, &[closing], &mut remaining);
        assert_eq!((answer(&h, 0), answer(&h, 1)), (one.as_str(), two.as_str()));
    }

    #[test]
    fn each_prism_is_refreshed_in_its_own_most_recent_answer() {
        let older = format!(
            "{}\n{}",
            tag("calc", "react", "c1"),
            tag("chart", "svg", "s1")
        );
        let newer = tag("calc", "react", "c2");
        let mut h = history(&[&older, &newer]);
        let mut ids = saved(&[("a0", CALC), ("a1", CALC)]);
        ids.insert(("a0".to_owned(), "chart".to_owned()), OTHER);
        let chart = CurrentSource {
            tag: "chart".to_owned(),
            prism_id: OTHER,
            kind: "svg".to_owned(),
            body: "s3".to_owned(),
        };
        let mut remaining = 1_000;
        refresh_turns(
            &mut h,
            &ids,
            &[source(CALC, "react", "c3"), chart],
            &mut remaining,
        );
        assert_eq!(answer(&h, 1), newer.replace(">c2<", ">\nc3\n<"));
        // The older answer is the chart's most recent one, but not the calculator's.
        assert_eq!(answer(&h, 0), older.replace(">s1<", ">\ns3\n<"));
    }

    #[test]
    fn twelve_copies_of_a_large_source_cost_one_copy() {
        let big = "x".repeat(50_000);
        let copies: Vec<String> = (0..12).map(|_| tag("calc", "react", "old")).collect();
        let refs: Vec<&str> = copies.iter().map(String::as_str).collect();
        let mut h = history(&refs);
        let ids: Vec<(String, Uuid)> = (0..12).map(|n| (format!("a{n}"), CALC)).collect();
        let pairs: Vec<(&str, Uuid)> = ids.iter().map(|(m, p)| (m.as_str(), *p)).collect();
        let mut remaining = 128_000;
        refresh_turns(
            &mut h,
            &saved(&pairs),
            &[source(CALC, "react", &big)],
            &mut remaining,
        );
        assert_eq!(remaining, 128_000 - 50_000);
        let total: usize = h.turns.iter().map(|t| t.1.len()).sum();
        assert!(
            total < 51_000 + 24 * 200,
            "one refreshed copy, not twelve: {total}"
        );
    }
}

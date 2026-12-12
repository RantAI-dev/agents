//! The memory cards one turn wants to save or delete, held back until the turn has completed.
//!
//! Nothing of a stopped, refused or withdrawn turn may be remembered, and none of that is known while
//! a tool runs. So a memory tool works in a transaction that is rolled back, and only the transaction
//! that stores a completed turn writes its changes for good.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::ApiError;
use agents_memory::{MemorySection, ValidatedMemoryCard};
use uuid::Uuid;

use super::common::internal;
use super::memory::MemoryRow;
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx;

#[derive(Debug)]
pub(super) struct StagedCard {
    /// The card's id as the model was told, which is an older card's when the save replaces one.
    pub shown_id: Uuid,
    /// The id it gets when no such card exists.
    pub insert_id: Uuid,
    pub project_id: Option<Uuid>,
    pub session_id: Uuid,
    pub card: ValidatedMemoryCard,
}

impl StagedCard {
    pub(super) async fn write(
        &self,
        tx: &mut TenantTx<'_>,
        principal: &Principal,
    ) -> Result<MemoryRow, sqlx::Error> {
        sqlx::query_as::<_, MemoryRow>(
            "INSERT INTO memory_entries \
               (id, tenant_id, user_id, project_id, section, slug, title, summary, source, \
                content, pinned, is_sensitive, source_chat_id, valid_from, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'manual', $9, $10, $11, $12, now(), now()) \
             ON CONFLICT (tenant_id, user_id, \
               COALESCE(project_id, '00000000-0000-0000-0000-000000000000'::uuid), section, slug) \
             WHERE superseded_at IS NULL AND slug <> '' \
             DO UPDATE SET \
               title = EXCLUDED.title, \
               summary = EXCLUDED.summary, \
               content = EXCLUDED.content, \
               source = 'manual', \
               is_sensitive = EXCLUDED.is_sensitive, \
               source_chat_id = EXCLUDED.source_chat_id, \
               updated_at = now() \
             RETURNING id, project_id, NULL::text AS project_name, section, slug, title, summary, \
                       source, content, pinned, is_sensitive, source_chat_id, created_at, updated_at",
        )
        .bind(self.insert_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(self.project_id)
        .bind(self.card.section.as_str())
        .bind(&self.card.slug)
        .bind(&self.card.title)
        .bind(&self.card.summary)
        .bind(&self.card.content)
        .bind(self.card.section == MemorySection::You)
        .bind(self.card.is_sensitive)
        .bind(self.session_id)
        .fetch_one(tx.conn())
        .await
    }
}

#[derive(Debug)]
enum Change {
    Save(StagedCard),
    Forget(Uuid),
}

/// The changes of one turn, in the order the model made them.
#[derive(Debug, Default)]
pub(crate) struct StagedMemory(Vec<Change>);

impl StagedMemory {
    pub(super) fn save(&mut self, card: StagedCard) {
        self.0.push(Change::Save(card));
    }

    /// A card this turn saved is taken back, not saved and then deleted: the card in the database may
    /// be a different one by the time the turn ends. For the same reason it is recognised by its name
    /// too: another turn may have stored a card of that name since, which then has another id.
    pub(super) fn forget(&mut self, id: Uuid, project_id: Option<Uuid>, section: &str, slug: &str) {
        self.0.retain(|change| match change {
            Change::Save(saved) => {
                let same_name = !slug.is_empty()
                    && saved.card.slug == slug
                    && saved.card.section.as_str() == section
                    && saved.project_id == project_id;
                saved.shown_id != id && !same_name
            }
            Change::Forget(_) => true,
        });
        self.0.push(Change::Forget(id));
    }

    /// A transaction that sees the memory as it will be after this turn. The caller rolls it back.
    pub(super) async fn preview<'a>(
        &self,
        state: &'a AppState,
        principal: &Principal,
    ) -> Result<TenantTx<'a>, ApiError> {
        let mut tx = tenant_tx(state, principal).await?;
        self.apply(&mut tx, principal)
            .await
            .map_err(|_| internal())?;
        Ok(tx)
    }

    /// Writes the changes. Only the transaction that ends a completed turn may commit them.
    pub(super) async fn apply(
        &self,
        tx: &mut TenantTx<'_>,
        principal: &Principal,
    ) -> Result<(), sqlx::Error> {
        if self.0.is_empty() {
            return Ok(());
        }
        // Two turns of one person may touch the same cards in a different order.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)")
            .bind(format!("memory-turn:{}", principal.user_id.as_uuid()))
            .execute(tx.conn())
            .await?;
        for change in &self.0 {
            match change {
                Change::Save(card) => {
                    card.write(tx, principal).await?;
                }
                Change::Forget(id) => {
                    sqlx::query("DELETE FROM memory_entries WHERE id = $1 AND user_id = $2")
                        .bind(id)
                        .bind(principal.user_id.as_uuid())
                        .execute(tx.conn())
                        .await?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(shown_id: Uuid, project_id: Option<Uuid>, slug: &str) -> StagedCard {
        StagedCard {
            shown_id,
            insert_id: shown_id,
            project_id,
            session_id: Uuid::now_v7(),
            card: ValidatedMemoryCard {
                section: MemorySection::Topics,
                slug: slug.to_owned(),
                title: slug.to_owned(),
                summary: String::new(),
                content: String::new(),
                is_sensitive: false,
            },
        }
    }

    fn saves(staged: &StagedMemory) -> Vec<Uuid> {
        staged
            .0
            .iter()
            .filter_map(|change| match change {
                Change::Save(card) => Some(card.shown_id),
                Change::Forget(_) => None,
            })
            .collect()
    }

    #[test]
    fn forgetting_a_card_takes_back_the_turns_own_save_of_that_name() {
        let section = MemorySection::Topics.as_str();
        let project = Uuid::now_v7();
        let [tea, other_scope, coffee] = [(); 3].map(|()| Uuid::now_v7());
        let mut staged = StagedMemory::default();
        staged.save(saved(tea, None, "tea"));
        staged.save(saved(other_scope, Some(project), "tea"));
        staged.save(saved(coffee, None, "coffee"));
        // Another turn has stored Tea meanwhile, so the forget names that card's id.
        staged.forget(Uuid::now_v7(), None, section, "tea");
        assert_eq!(saves(&staged), [other_scope, coffee]);
        staged.forget(coffee, None, section, "renamed");
        assert_eq!(saves(&staged), [other_scope]);
    }
}

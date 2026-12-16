//! Integration tests for Worker R7b fixes (Astra Round 6 Code Review findings):
//! - Finding #1: `store_repaired` lock-order (`session/message -> prism`) is deadlock-free under
//!   concurrent follow-up turns on the same chat & Prism.
//! - Finding #2: `claim_pending_prism_invites` locks `prisms FOR UPDATE` and preserves stronger
//!   existing grants (e.g. direct `edit` is never downgraded by a pending `view` invite).
//! - Finding #3: Deleting a Prism kept from a truncated answer causes a subsequent replay without
//!   `keepIncomplete` to be rejected (not silently create a new Prism).
//! - Finding #4: Legacy CRLF fence occurrences replay cleanly against LF-normalized requests.
//! - Finding #5A: Real isolated throwaway-DB upgrades from `0061 -> latest` and `0062 -> latest`.
use super::super::*;

use agents_auth::sessions::{ActorRef, Principal};
use agents_server::routes_prisms_billing::{prism_grants, prism_repair};

fn derive_throwaway_urls(
    migrator_url: &str,
    db_name: &str,
) -> TestResult<(String, String, String)> {
    let after_scheme = migrator_url
        .split_once("://")
        .map(|(_, rest)| rest)
        .ok_or("invalid MIGRATOR_DATABASE_URL")?;
    let (creds, host_and_db) = after_scheme
        .split_once('@')
        .ok_or("missing @ in MIGRATOR_DATABASE_URL")?;
    let (host_port, _) = host_and_db
        .split_once('/')
        .ok_or("missing /db in MIGRATOR_DATABASE_URL")?;
    let pg_password =
        std::env::var("POSTGRES_PASSWORD").unwrap_or_else(|_| "rantai_dev_password".to_owned());
    Ok((
        format!("postgres://postgres:{pg_password}@{host_port}/postgres"),
        format!("postgres://postgres:{pg_password}@{host_port}/{db_name}"),
        format!("postgres://{creds}@{host_port}/{db_name}"),
    ))
}

async fn create_throwaway_db(admin_base: &DbPool, admin_db_url: &str, db_name: &str) -> TestResult {
    sqlx::query(&format!(
        "CREATE DATABASE \"{db_name}\" OWNER rantai_migrator"
    ))
    .execute(admin_base.raw_pool())
    .await?;
    let db_admin = DbPool::connect(admin_db_url, 2).await?;
    for stmt in [
        "CREATE EXTENSION IF NOT EXISTS vector",
        "CREATE EXTENSION IF NOT EXISTS pg_trgm",
        "CREATE EXTENSION IF NOT EXISTS pgcrypto",
        "GRANT ALL ON SCHEMA public TO rantai_migrator",
        "GRANT USAGE ON SCHEMA public TO rantai_app, rantai_maintenance",
    ] {
        sqlx::query(stmt).execute(db_admin.raw_pool()).await?;
    }
    db_admin.raw_pool().close().await;
    Ok(())
}

async fn drop_throwaway_db(admin_base: &DbPool, db_name: &str) {
    let _ = sqlx::query(&format!(
        "DROP DATABASE IF EXISTS \"{db_name}\" WITH (FORCE)"
    ))
    .execute(admin_base.raw_pool())
    .await;
}

async fn verify_0061_to_latest_upgrade(admin_db_url: &str, migrator_db_url: &str) -> TestResult {
    let migrator = DbPool::connect(migrator_db_url, 4).await?;
    migrator.migrate_up_to(61).await?;

    // Confirm this is a genuine 0061 schema (no `actor_user_id` column yet).
    let has_actor_before: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = 'chat_prism_occurrences' \
           AND column_name = 'actor_user_id')",
    )
    .fetch_one(migrator.raw_pool())
    .await?;
    assert!(!has_actor_before, "0061 schema must not have actor_user_id");

    let tenant = TenantId::new();
    let owner = UserId::new();
    let chat = Uuid::now_v7();
    let (p12, p16, p_leg) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let legacy_slug = format!("Chart:R7b0061:{}:0", Uuid::now_v7().simple());
    let (cand12, cand16): (String, String) = sqlx::query_as(
        "SELECT 'chart-' || substr(md5($1::text || ':' || $2), 1, 12), \
                'chart-' || substr(md5($1::text || ':' || $2), 1, 16)",
    )
    .bind(chat)
    .bind(&legacy_slug)
    .fetch_one(migrator.raw_pool())
    .await?;

    // Seed real 0061-schema rows via the superuser admin connection so FORCE RLS does not block
    // fixture setup; the actual migrations (`migrate_up_to(61)` and `migrate()`) run as
    // `rantai_migrator`.
    let admin = DbPool::connect(admin_db_url, 2).await?;
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Upgrade Test')")
        .bind(tenant.as_uuid())
        .bind(format!("up-{}", tenant.as_uuid().simple()))
        .execute(admin.raw_pool())
        .await?;
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Owner')")
        .bind(owner.as_uuid())
        .bind(format!("up-{}@test.local", owner.as_uuid().simple()))
        .execute(admin.raw_pool())
        .await?;
    sqlx::query(
        "INSERT INTO chat_sessions (id, tenant_id, user_id, title) VALUES ($1, $2, $3, 'Up')",
    )
    .bind(chat)
    .bind(tenant.as_uuid())
    .bind(owner.as_uuid())
    .execute(admin.raw_pool())
    .await?;
    for (pid, title) in [(p12, "occ12"), (p16, "occ16"), (p_leg, "legacy")] {
        sqlx::query(
            "INSERT INTO prisms (id, tenant_id, owner_user_id, title, kind, latest_version) \
             VALUES ($1, $2, $3, $4, 'html', 1)",
        )
        .bind(pid)
        .bind(tenant.as_uuid())
        .bind(owner.as_uuid())
        .bind(title)
        .execute(admin.raw_pool())
        .await?;
    }
    sqlx::query(
        "INSERT INTO chat_prism_bindings \
           (tenant_id, chat_id, slug, prism_id, kind, latest_version, latest_sha256, updated_at) \
         VALUES ($1, $2, $3, $4, 'html', 1, $5, now()), \
                ($1, $2, $6, $7, 'html', 1, $8, now()), \
                ($1, $2, $9, $10, 'html', 1, $11, now())",
    )
    .bind(tenant.as_uuid())
    .bind(chat)
    .bind(&cand12)
    .bind(p12)
    .bind(sha256_hex("<h1>12</h1>"))
    .bind(&cand16)
    .bind(p16)
    .bind(sha256_hex("<h1>16</h1>"))
    .bind(&legacy_slug)
    .bind(p_leg)
    .bind(sha256_hex("<h1>L</h1>"))
    .execute(admin.raw_pool())
    .await?;
    // Real 0061 insert: NO `actor_user_id` column.
    sqlx::query(
        "INSERT INTO chat_prism_occurrences \
           (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, outcome) \
         VALUES ($1, $2, $3, 0, $4, $5, 1, $6, 'saved')",
    )
    .bind(tenant.as_uuid())
    .bind(chat)
    .bind(Uuid::now_v7().to_string())
    .bind(&legacy_slug)
    .bind(p_leg)
    .bind(sha256_hex("<h1>L</h1>"))
    .execute(admin.raw_pool())
    .await?;

    migrator.migrate().await?;

    let applied: Vec<i64> = sqlx::query_scalar(
        "SELECT version FROM _sqlx_migrations \
         WHERE version IN (62, 63) AND success = true ORDER BY version",
    )
    .fetch_all(migrator.raw_pool())
    .await?;
    assert_eq!(applied, vec![62, 63], "0061 -> latest must apply 62 & 63");

    let (b_slug, o_slug, s12, s16): (String, String, String, String) = sqlx::query_as(
        "SELECT \
           (SELECT slug FROM chat_prism_bindings WHERE tenant_id=$1 AND chat_id=$2 AND prism_id=$3), \
           (SELECT slug FROM chat_prism_occurrences WHERE tenant_id=$1 AND chat_id=$2 AND prism_id=$3), \
           (SELECT slug FROM chat_prism_bindings WHERE tenant_id=$1 AND chat_id=$2 AND prism_id=$4), \
           (SELECT slug FROM chat_prism_bindings WHERE tenant_id=$1 AND chat_id=$2 AND prism_id=$5)",
    )
    .bind(tenant.as_uuid())
    .bind(chat)
    .bind(p_leg)
    .bind(p12)
    .bind(p16)
    .fetch_one(admin.raw_pool())
    .await?;
    assert_eq!(b_slug, o_slug);
    assert!(!b_slug.contains(':'), "{b_slug}");
    assert_ne!(b_slug, cand12);
    assert_ne!(b_slug, cand16);
    assert_eq!(s12, cand12);
    assert_eq!(s16, cand16);
    admin.raw_pool().close().await;
    migrator.raw_pool().close().await;
    Ok(())
}

/// Independent SHA-384 hex checksum of the published `0062_prism_backfill_rls_and_provenance.sql`
/// migration (git blob `fe00d33b426730857d45ad9e506fc98c5ed4c2dc`) so accidental edits to `0062`
/// fail CI even when `migrate_up_to(62)` and `migrate()` both read the same working tree.
const PUBLISHED_0062_SHA384: &str = "e715b49d1375710561eeb79eeafa037867bb0de5c005b5cd1ab2069e95d9b64163aef12d8fa009704fbe3403140d664d";

async fn verify_0062_to_latest_upgrade(migrator_db_url: &str) -> TestResult {
    let migrator = DbPool::connect(migrator_db_url, 4).await?;
    migrator.migrate_up_to(62).await?;
    migrator.migrate().await?;
    let applied: Vec<i64> = sqlx::query_scalar(
        "SELECT version FROM _sqlx_migrations \
         WHERE version IN (62, 63) AND success = true ORDER BY version",
    )
    .fetch_all(migrator.raw_pool())
    .await?;
    assert_eq!(applied, vec![62, 63], "0062 -> latest must apply 63");
    let checksum_62: String = sqlx::query_scalar(
        "SELECT encode(checksum, 'hex') FROM _sqlx_migrations WHERE version = 62",
    )
    .fetch_one(migrator.raw_pool())
    .await?;
    assert_eq!(
        checksum_62, PUBLISHED_0062_SHA384,
        "published 0062 migration checksum must remain immutable"
    );
    migrator.raw_pool().close().await;
    Ok(())
}

#[tokio::test]
async fn db_migrate_upgrades_isolated_0061_and_0062_dbs_to_latest() -> TestResult {
    let Some((migrator_url, _)) = require_pg() else {
        return Ok(());
    };
    let raw_tag = Uuid::now_v7().simple().to_string();
    let tag = raw_tag.get(..12).unwrap_or("000000000000");
    let db_61 = format!("rantai_upg_61_{tag}");
    let db_62 = format!("rantai_upg_62_{tag}");
    let (admin_base_url, admin_61_url, mig_61_url) = derive_throwaway_urls(&migrator_url, &db_61)?;
    let (_, admin_62_url, mig_62_url) = derive_throwaway_urls(&migrator_url, &db_62)?;
    let admin_base = DbPool::connect(&admin_base_url, 2).await?;

    let outcome: TestResult = async {
        create_throwaway_db(&admin_base, &admin_61_url, &db_61).await?;
        create_throwaway_db(&admin_base, &admin_62_url, &db_62).await?;
        verify_0061_to_latest_upgrade(&admin_61_url, &mig_61_url).await?;
        verify_0062_to_latest_upgrade(&mig_62_url).await?;
        Ok(())
    }
    .await;

    drop_throwaway_db(&admin_base, &db_61).await;
    drop_throwaway_db(&admin_base, &db_62).await;
    admin_base.raw_pool().close().await;
    outcome
}

#[tokio::test]
async fn repair_publication_and_concurrent_followup_turn_never_deadlock() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let v1_svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\"/></svg>";
    let (status, created) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "svg",
                "title": "LockOrderSvg",
                "entryFile": "image.svg",
                "bodyContent": v1_svg,
                "files": [{
                    "path": "image.svg",
                    "contentType": "image/svg+xml",
                    "sizeBytes": v1_svg.len(),
                    "sha256Hex": sha256_hex(v1_svg),
                }]
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{created}");
    let prism_id: Uuid =
        serde_json::from_value(created.get("id").cloned().ok_or("prism id missing")?)?;

    let msg_id = Uuid::now_v7();
    let msg_artifact = format!(
        "<rantai-artifact id=\"lock-svg\" kind=\"svg\" title=\"LockOrderSvg\">{v1_svg}</rantai-artifact>"
    );
    let unsaved_msg_id = Uuid::now_v7();
    let manual_svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"20\"/></svg>";
    let unsaved_artifact = format!(
        "<rantai-artifact id=\"lock-svg\" kind=\"svg\" title=\"LockOrderSvg\">{manual_svg}</rantai-artifact>"
    );
    let claimed_at = chrono::Utc::now();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content, status) \
             VALUES ($1, $2, $3, 1, 'assistant', to_jsonb($4::text), 'active')",
        )
        .bind(msg_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(&msg_artifact)
        .execute(tx.conn())
        .await?;
        // Seed a second, unsaved truncated assistant message targeting the same named binding
        // (`lock-svg`) so the concurrent manual save genuinely traverses the binding-lock and
        // `prisms FOR UPDATE` path instead of short-circuiting through occurrence replay.
        sqlx::query(
            "INSERT INTO chat_messages \
               (id, tenant_id, session_id, seq, role, content, status, finish_outcome) \
             VALUES ($1, $2, $3, 2, 'assistant', to_jsonb($4::text), 'active', 'truncated')",
        )
        .bind(unsaved_msg_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(&unsaved_artifact)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_prism_bindings \
               (tenant_id, chat_id, slug, prism_id, kind, latest_version, latest_sha256, updated_at) \
             VALUES ($1, $2, 'lock-svg', $3, 'svg', 1, $4, now())",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(prism_id)
        .bind(sha256_hex(v1_svg))
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_prism_occurrences \
               (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
                outcome, actor_user_id, repair_status, repair_claimed_at) \
             VALUES ($1, $2, $3, 0, 'lock-svg', $4, 1, $5, 'saved', $6, 'repairing', $7)",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(msg_id.to_string())
        .bind(prism_id)
        .bind(sha256_hex(v1_svg))
        .bind(fx.owner.as_uuid())
        .bind(claimed_at)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let followup_svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"8\"/></svg>";
    let followup_reply = format!(
        "<rantai-artifact id=\"lock-svg\" kind=\"svg\" title=\"LockOrderSvg\">{followup_svg}</rantai-artifact>"
    );
    fx.stub.enqueue(&followup_reply)?;

    // Park `store_repaired` AFTER locking `chat_sessions` (`FOR UPDATE`) and `chat_messages`
    // (`FOR SHARE`), BEFORE locking `prisms` (`FOR UPDATE`). Start BOTH a concurrent follow-up
    // turn AND a concurrent manual save (`POST /v1/chats/{chat}/prisms/save`) while repair is
    // parked so real lock contention occurs before `prisms` is acquired.
    let locked_b = Arc::new(Barrier::new(2));
    let release_b = Arc::new(Barrier::new(2));
    let repaired_svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"4\"/></svg>";
    let repair_handle = tokio::spawn({
        let st = fx.state.clone();
        let pr = Principal::background(ActorRef::new(fx.tenant_a, fx.owner));
        let msg_str = msg_id.to_string();
        let lb = Arc::clone(&locked_b);
        let rb = Arc::clone(&release_b);
        async move {
            prism_repair::store_repaired_with_barriers_for_test(
                &st,
                &pr,
                chat,
                msg_str,
                0,
                prism_id,
                1,
                "svg",
                "image.svg",
                repaired_svg,
                claimed_at,
                Some((prism_repair::RepairBarrierStage::AfterSessionLock, lb, rb)),
            )
            .await
        }
    });
    locked_b.wait().await;

    // Capture the exact Postgres backend PID of `store_repaired` while it is the only
    // transaction parked at `AfterSessionLock` (holding `chat_sessions FOR UPDATE` and
    // `chat_messages FOR SHARE`, before spawning manual save or follow-up turn).
    let repair_pid: Option<i32> = sqlx::query_scalar(
        "SELECT l_sess.pid \
         FROM pg_locks l_sess \
         JOIN pg_locks l_msg \
           ON l_msg.pid = l_sess.pid \
          AND l_msg.relation = 'chat_messages'::regclass \
          AND l_msg.granted \
          AND l_msg.mode IN ('RowShareLock', 'RowExclusiveLock') \
         JOIN pg_stat_activity a \
           ON a.pid = l_sess.pid \
         WHERE a.datname = current_database() \
           AND l_sess.pid <> pg_backend_pid() \
           AND l_sess.relation = 'chat_sessions'::regclass \
           AND l_sess.granted \
           AND l_sess.mode IN ('RowShareLock', 'RowExclusiveLock') \
           AND a.state = 'idle in transaction' \
         LIMIT 1",
    )
    .fetch_optional(fx.pool.raw_pool())
    .await?;
    let repair_pid = repair_pid.ok_or(
        "repair backend holding chat_sessions FOR UPDATE at AfterSessionLock must be visible in pg_locks",
    )?;

    // Spawn manual save FIRST and wait until its exact backend PID is directly blocked by
    // `repair_pid` before spawning the follow-up turn, so the follow-up turn alone cannot
    // satisfy the contention check.
    let manual_save_handle = tokio::spawn({
        let app = fx.app.clone();
        let tok = fx.tok_owner.clone();
        async move {
            let req = request_json(
                Method::POST,
                &format!("/v1/chats/{chat}/prisms/save"),
                &tok,
                json!({
                    "messageId": unsaved_msg_id,
                    "ordinal": 0,
                    "keepIncomplete": true
                }),
            )
            .map_err(|e| e.to_string())?;
            send(&app, req).await.map_err(|e| e.to_string())
        }
    });

    let mut manual_save_pid: Option<i32> = None;
    for _ in 0..200 {
        let blocked_pids: Vec<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity \
             WHERE datname = current_database() \
               AND pid <> pg_backend_pid() \
               AND $1 = ANY(pg_blocking_pids(pid))",
        )
        .bind(repair_pid)
        .fetch_all(fx.pool.raw_pool())
        .await?;
        if let Some(&pid) = blocked_pids.first() {
            manual_save_pid = Some(pid);
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let manual_save_pid = manual_save_pid.ok_or(
        "manual save must visibly block directly on repair_pid's chat_sessions FOR UPDATE lock",
    )?;
    assert!(
        !manual_save_handle.is_finished(),
        "manual save must block on chat_sessions FOR UPDATE before touching bindings/prisms"
    );

    // Now spawn the follow-up turn and wait until `manual_save_pid` is still blocked directly on
    // `repair_pid` AND a distinct `followup_pid` is queued behind `repair_pid` (either directly on
    // `repair_pid`'s transactionid or on `manual_save_pid`'s tuple lock for the same session row).
    let turn_handle = tokio::spawn({
        let app = fx.app.clone();
        let tok = fx.tok_owner.clone();
        async move {
            let req = request_json(
                Method::POST,
                &format!("/v1/chats/{chat}/messages"),
                &tok,
                json!({ "content": "update the svg" }),
            )
            .map_err(|e| e.to_string())?;
            send(&app, req).await.map_err(|e| e.to_string())
        }
    });

    let mut followup_pid: Option<i32> = None;
    for _ in 0..200 {
        let manual_still_blocked: bool = sqlx::query_scalar(
            "SELECT EXISTS( \
                 SELECT 1 FROM pg_stat_activity \
                 WHERE datname = current_database() \
                   AND pid = $1 \
                   AND $2 = ANY(pg_blocking_pids(pid)) \
             )",
        )
        .bind(manual_save_pid)
        .bind(repair_pid)
        .fetch_one(fx.pool.raw_pool())
        .await?;
        let followup_waiters: Vec<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity \
             WHERE datname = current_database() \
               AND pid <> pg_backend_pid() \
               AND pid <> $1 \
               AND ($2 = ANY(pg_blocking_pids(pid)) OR $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(manual_save_pid)
        .bind(repair_pid)
        .fetch_all(fx.pool.raw_pool())
        .await?;
        if manual_still_blocked && let Some(&pid) = followup_waiters.first() {
            followup_pid = Some(pid);
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        followup_pid.is_some(),
        "both manual save (pid={manual_save_pid}) and follow-up turn must simultaneously be queued behind repair_pid={repair_pid}"
    );
    assert!(
        !manual_save_handle.is_finished() && !turn_handle.is_finished(),
        "both manual save and follow-up turn must still be blocked on repair_pid before releasing barrier"
    );
    release_b.wait().await;

    let published = repair_handle.await?;
    let (save_status, save_body) = manual_save_handle.await??;
    let (turn_status, turn_body) = turn_handle.await??;
    assert!(
        published,
        "repair holding session lock first should publish v2"
    );
    assert_eq!(
        save_status,
        StatusCode::OK,
        "concurrent manual save of unsaved message must succeed without deadlock: {save_body}"
    );
    let save_json: Value = serde_json::from_str(&save_body)?;
    let saved_prism_id: Uuid =
        serde_json::from_value(save_json.get("prismId").cloned().ok_or("prismId missing")?)?;
    assert_eq!(
        saved_prism_id, prism_id,
        "manual save must version the same named-binding Prism, not fork a new one: {save_json}"
    );
    assert_eq!(
        turn_status,
        StatusCode::OK,
        "follow-up turn must complete cleanly without deadlock: {turn_body}"
    );
    assert!(
        !turn_body.contains("deadlock") && !save_body.contains("deadlock"),
        "no Postgres deadlock may occur: turn={turn_body}, save={save_body}"
    );
    assert_eq!(
        fx.versions(prism_id).await?.len(),
        4,
        "initial v1 + repair + concurrent unsaved manual save + follow-up turn must all version the same Prism"
    );
    Ok(())
}

#[tokio::test]
async fn invite_auto_claim_preserves_stronger_direct_edit_grant() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.make_prism("InvitePreserve", "<h1>v1</h1>").await?;
    let migrator_url = std::env::var("MIGRATOR_DATABASE_URL")?;
    let migrator = DbPool::connect(&migrator_url, 4).await?;

    let (collab, collab_email) = seed_member_with_perms(
        &migrator,
        fx.tenant_a,
        fx.owner,
        &["prism.view", "prism.edit"],
    )
    .await?;
    let tok_collab = token(&fx.pool, fx.tenant_a, collab).await?;

    // 1. Grant collaborator a direct `edit` grant on the Prism.
    let (status, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/grants"),
            &fx.tok_owner,
            Some(json!({
                "principalKind": "user",
                "principalId": collab,
                "accessLevel": "edit"
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);

    // 2. Seed a coexisting pending `view` invite for the same email on the same Prism.
    let invite_id = Uuid::now_v7();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO prism_email_invites \
               (id, tenant_id, prism_id, email, access_level, token_hash, status, \
                invited_by_user_id, expires_at, version) \
             VALUES ($1, $2, $3, $4, 'view', $5, 'pending', $6, now() + interval '7 days', 1)",
        )
        .bind(invite_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(&collab_email)
        .bind(sha256_hex(&format!("inv-{invite_id}")).into_bytes())
        .bind(fx.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // 3. Auto-claim pending invites on login -> must accept invite WITHOUT downgrading `edit`.
    prism_grants::claim_pending_prism_invites(&fx.pool, fx.tenant_a, collab, &collab_email).await;

    let (level, inv_status): (String, String) = {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let row: (String, String) = sqlx::query_as(
            "SELECT \
               (SELECT access_level FROM resource_grants \
                WHERE tenant_id = $1 AND resource_kind = 'prism' AND resource_id = $2 \
                  AND principal_kind = 'user' AND principal_id = $3), \
               (SELECT status FROM prism_email_invites WHERE tenant_id = $1 AND id = $4)",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(collab.as_uuid())
        .bind(invite_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    assert_eq!(inv_status, "accepted");
    assert_eq!(
        level, "edit",
        "claiming a pending view invite must preserve an existing direct edit grant"
    );

    // Confirm collaborator can still create a new version.
    let v2 = "<h1>v2 by collab</h1>";
    let (edit_status, edit_body) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/versions"),
            &tok_collab,
            Some(json!({
                "entryFile": "index.html",
                "bodyContent": v2,
                "files": [{
                    "path": "index.html",
                    "contentType": "text/html",
                    "sizeBytes": v2.len(),
                    "sha256Hex": sha256_hex(v2),
                }]
            })),
        )
        .await?;
    assert_eq!(edit_status, StatusCode::OK, "{edit_body}");
    Ok(())
}

#[tokio::test]
async fn deleted_truncated_prism_rejects_replay_without_keep_incomplete() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let fence_body = "<div>Kept from truncated</div>\n<p>Second line</p>";
    let reply = format!("Draft:\n```html\n{fence_body}\n```\ncut off...");
    fx.stub
        .enqueue_raw(&sse_deltas(&[json!({ "content": reply })], Some("length")))?;
    let (status, text) = fx
        .post_message(&fx.tok_owner, chat, json!({ "content": "make html" }))
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: truncated"), "{text}");

    let msg_id: Uuid = {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM chat_messages \
             WHERE tenant_id = $1 AND session_id = $2 AND role = 'assistant' \
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        id
    };

    // 1. Save truncated fence explicitly with `keepIncomplete: true`.
    let (keep_status, kept) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": msg_id,
                "ordinal": 0,
                "keepIncomplete": true,
                "fence": { "kind": "html", "title": "Truncated", "body": fence_body }
            })),
        )
        .await?;
    assert_eq!(keep_status, StatusCode::OK, "{kept}");
    let prism_id: Uuid =
        serde_json::from_value(kept.get("prismId").cloned().ok_or("prismId missing")?)?;

    // 2. Acquire the exact occurrence advisory lock on a separate transaction so the replay
    // request acquires `chat_sessions FOR UPDATE`, passes all pre-occurrence-lock checks, and
    // blocks right at the occurrence advisory lock while the Prism is concurrently deleted.
    let occ_key = format!("{}:{chat}:{msg_id}:0", fx.tenant_a.as_uuid());
    let mut gate_tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let gate_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(gate_tx.conn())
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(&occ_key)
        .execute(gate_tx.conn())
        .await?;

    let replay_handle = tokio::spawn({
        let app = fx.app.clone();
        let tok = fx.tok_owner.clone();
        let body = fence_body.to_owned();
        async move {
            let req = request_json(
                Method::POST,
                &format!("/v1/chats/{chat}/prisms/save"),
                &tok,
                json!({
                    "messageId": msg_id,
                    "ordinal": 0,
                    "keepIncomplete": false,
                    "fence": { "kind": "html", "title": "Truncated", "body": body }
                }),
            )
            .map_err(|e| e.to_string())?;
            send(&app, req).await.map_err(|e| e.to_string())
        }
    });
    let mut waiting_on_advisory = false;
    for _ in 0..200 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS( \
                 SELECT 1 \
                 FROM pg_locks waiter \
                 JOIN pg_locks holder \
                   ON holder.database = waiter.database \
                  AND holder.locktype = waiter.locktype \
                  AND holder.classid = waiter.classid \
                  AND holder.objid = waiter.objid \
                  AND holder.objsubid = waiter.objsubid \
                 WHERE holder.pid = $1 \
                   AND holder.granted \
                   AND waiter.locktype = 'advisory' \
                   AND NOT waiter.granted \
             )",
        )
        .bind(gate_pid)
        .fetch_one(fx.pool.raw_pool())
        .await?;
        if waiting {
            waiting_on_advisory = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        waiting_on_advisory,
        "replay must be confirmed waiting on the occurrence advisory lock in pg_locks"
    );
    assert!(
        !replay_handle.is_finished(),
        "replay must be in-flight waiting on the occurrence advisory lock"
    );

    let (del_status, del_body) = fx
        .call(
            Method::DELETE,
            &format!("/v1/prisms/{prism_id}"),
            &fx.tok_owner,
            None,
        )
        .await?;
    assert_eq!(del_status, StatusCode::NO_CONTENT, "{del_body}");
    assert!(
        !replay_handle.is_finished(),
        "replay must remain parked until gate_tx releases the occurrence advisory lock"
    );
    gate_tx.commit().await?;

    // 3. Replay WITHOUT `keepIncomplete` resumes after concurrent deletion: must be rejected
    // (409 PrismAnswerTruncated), NOT create a new Prism!
    let (replay_status, replay_text) = replay_handle.await??;
    let replay_body: Value = serde_json::from_str(&replay_text)?;
    assert_eq!(replay_status, StatusCode::CONFLICT, "{replay_body}");
    assert_eq!(
        replay_body.pointer("/error/code").and_then(Value::as_str),
        Some("prism_answer_truncated"),
        "{replay_body}"
    );
    let live_count: i64 = {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM prisms WHERE tenant_id = $1 AND deleted_at IS NULL",
        )
        .bind(fx.tenant_a.as_uuid())
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        count
    };
    assert_eq!(
        live_count, 0,
        "rejected replay after deletion must not create a new Prism"
    );
    Ok(())
}

#[tokio::test]
async fn legacy_crlf_fence_occurrence_replays_with_lf_normalized_body() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let crlf_body = "<div>Legacy CRLF line 1</div>\r\n<p>Legacy CRLF line 2</p>";
    let lf_body = "<div>Legacy CRLF line 1</div>\n<p>Legacy CRLF line 2</p>";
    let msg_content = format!("Here is legacy HTML:\r\n```html\r\n{crlf_body}\r\n```");

    // Seed a Prism whose v1 `body_content` and occurrence `content_sha256` hold raw `\r\n` (as
    // saved before PR #62's LF normalization).
    let prism_id = fx.make_prism("LegacyCrlf", crlf_body).await?;
    let msg_id = Uuid::now_v7();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content, status) \
             VALUES ($1, $2, $3, 1, 'assistant', to_jsonb($4::text), 'active')",
        )
        .bind(msg_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(&msg_content)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_prism_occurrences \
               (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
                outcome, actor_user_id) \
             VALUES ($1, $2, $3, 0, 'legacy-crlf', $4, 1, $5, 'saved', $6)",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(msg_id.to_string())
        .bind(prism_id)
        .bind(sha256_hex(crlf_body))
        .bind(fx.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Replay with LF-normalized fence body (as modern web clients send) -> MUST succeed!
    let (status, replayed) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": msg_id,
                "ordinal": 0,
                "fence": { "kind": "html", "title": "LegacyCrlf", "body": lf_body }
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(
        replayed.get("prismId").and_then(Value::as_str),
        Some(prism_id.to_string().as_str()),
        "{replayed}"
    );
    assert_eq!(
        replayed
            .pointer("/occurrence/version")
            .and_then(Value::as_i64),
        Some(1),
        "{replayed}"
    );
    assert_eq!(fx.versions(prism_id).await?.len(), 1);
    Ok(())
}

async fn seed_member_with_perms(
    migrator: &DbPool,
    tenant: TenantId,
    owner: UserId,
    perms: &[&str],
) -> TestResult<(UserId, String)> {
    let user = UserId::new();
    let email = format!("r8b-{}@prism-turn.local", user.as_uuid().simple());
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Member')")
        .bind(user.as_uuid())
        .bind(&email)
        .execute(migrator.raw_pool())
        .await?;
    let mut tx = migrator.begin_tenant(tenant, Some(owner)).await?;
    sqlx::query(
        "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
         VALUES ($1, $2, $3, 'member', 'active')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .execute(tx.conn())
    .await?;
    let role_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
         VALUES ($1, $2, $3, 'Member', $4)",
    )
    .bind(role_id)
    .bind(tenant.as_uuid())
    .bind(format!("member-r8b-{}", user.as_uuid().simple()))
    .bind(perms)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .bind(role_id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok((user, email))
}

async fn lock_and_revoke_user_grant(
    fx: &Fx,
    prism_id: Uuid,
    target: UserId,
) -> TestResult<agents_db::TenantTx<'_>> {
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query("SELECT 1 FROM prisms WHERE tenant_id = $1 AND id = $2 FOR UPDATE")
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .fetch_one(tx.conn())
        .await?;
    sqlx::query(
        "DELETE FROM resource_grants WHERE tenant_id = $1 AND resource_kind = 'prism' \
         AND resource_id = $2 AND principal_id = $3",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(prism_id)
    .bind(target.as_uuid())
    .execute(tx.conn())
    .await?;
    Ok(tx)
}

#[tokio::test]
async fn revoked_admin_waiting_on_prism_lock_cannot_mutate_or_delete_grants() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.make_prism("GrantAuthzRace", "<h1>v1</h1>").await?;
    let migrator_url = std::env::var("MIGRATOR_DATABASE_URL")?;
    let migrator = DbPool::connect(&migrator_url, 4).await?;

    let (admin_collab, _) = seed_member_with_perms(
        &migrator,
        fx.tenant_a,
        fx.owner,
        &["prism.view", "prism.edit", "prism.share"],
    )
    .await?;
    let (target_user, _) =
        seed_member_with_perms(&migrator, fx.tenant_a, fx.owner, &["prism.view"]).await?;
    let tok_admin = token(&fx.pool, fx.tenant_a, admin_collab).await?;

    for (uid, level) in [(admin_collab, "admin"), (target_user, "view")] {
        let (st, body) = fx
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/grants"),
                &fx.tok_owner,
                Some(json!({ "principalKind": "user", "principalId": uid, "accessLevel": level })),
            )
            .await?;
        assert_eq!(st, StatusCode::OK, "{body}");
    }

    // Phase A: owner locks Prism and revokes `admin_collab` (uncommitted) while `admin_collab`
    // tries to upgrade `target_user` to `edit`. After commit, waiting POST MUST return 404.
    let rev_tx = lock_and_revoke_user_grant(&fx, prism_id, admin_collab).await?;
    let waiting_upsert = tokio::spawn({
        let app = fx.app.clone();
        let tok = tok_admin.clone();
        async move {
            let req = request_json(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/grants"),
                &tok,
                json!({ "principalKind": "user", "principalId": target_user, "accessLevel": "edit" }),
            )
            .map_err(|e| e.to_string())?;
            send(&app, req).await.map_err(|e| e.to_string())
        }
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !waiting_upsert.is_finished(),
        "upsert_prism_grant must block on prisms FOR UPDATE"
    );
    rev_tx.commit().await?;
    let (upsert_st, upsert_body) = waiting_upsert.await??;
    assert_eq!(
        upsert_st,
        StatusCode::NOT_FOUND,
        "revoked admin must not mutate grants after lock wait: {upsert_body}"
    );

    // Phase B: re-grant `admin_collab`, then race owner revocation against `admin_collab`'s
    // DELETE of `target_user`'s grant -> waiting DELETE MUST return 404.
    let (st, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/grants"),
            &fx.tok_owner,
            Some(json!({ "principalKind": "user", "principalId": admin_collab, "accessLevel": "admin" })),
        )
        .await?;
    assert_eq!(st, StatusCode::OK);

    let rev_tx2 = lock_and_revoke_user_grant(&fx, prism_id, admin_collab).await?;
    let waiting_del = tokio::spawn({
        let app = fx.app.clone();
        let tok = tok_admin.clone();
        async move {
            call(
                &app,
                Method::DELETE,
                &format!("/v1/prisms/{prism_id}/grants/{target_user}"),
                &tok,
                None,
            )
            .await
            .map(|r| r.status())
            .map_err(|e| e.to_string())
        }
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !waiting_del.is_finished(),
        "delete_prism_grant must block on prisms FOR UPDATE"
    );
    rev_tx2.commit().await?;
    assert_eq!(
        waiting_del.await??,
        StatusCode::NOT_FOUND,
        "revoked admin must not delete grants after lock wait"
    );

    // Verify `target_user` still has `view` (neither upgraded nor deleted).
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let target_level: String = sqlx::query_scalar(
        "SELECT access_level FROM resource_grants \
         WHERE tenant_id = $1 AND resource_kind = 'prism' AND resource_id = $2 \
           AND principal_id = $3",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(prism_id)
    .bind(target_user.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(target_level, "view");
    migrator.raw_pool().close().await;
    Ok(())
}

#[tokio::test]
async fn invite_expiring_during_prism_lock_wait_is_rejected_by_clock_timestamp() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = fx.make_prism("InviteExpiryRace", "<h1>v1</h1>").await?;
    let migrator_url = std::env::var("MIGRATOR_DATABASE_URL")?;
    let migrator = DbPool::connect(&migrator_url, 4).await?;
    let (invitee, invitee_email) =
        seed_member_with_perms(&migrator, fx.tenant_a, fx.owner, &["prism.view"]).await?;

    let invite_id = Uuid::now_v7();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO prism_email_invites \
               (id, tenant_id, prism_id, email, access_level, token_hash, status, \
                invited_by_user_id, expires_at, version) \
             VALUES ($1, $2, $3, $4, 'view', $5, 'pending', $6, \
                     clock_timestamp() + interval '150 milliseconds', 1)",
        )
        .bind(invite_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(&invitee_email)
        .bind(sha256_hex(&format!("exp-{invite_id}")).into_bytes())
        .bind(fx.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Hold `prisms FOR UPDATE` while `claim_pending_prism_invites` opens its transaction and
    // blocks on the Prism lock; wait past `expires_at` before releasing so transaction-start
    // `now()` would falsely accept while `clock_timestamp()` rejects.
    let mut lock_tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query("SELECT 1 FROM prisms WHERE tenant_id = $1 AND id = $2 FOR UPDATE")
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .fetch_one(lock_tx.conn())
        .await?;

    let claim_handle = tokio::spawn({
        let pool = fx.pool.clone();
        let tenant = fx.tenant_a;
        let email = invitee_email.clone();
        async move {
            prism_grants::claim_pending_prism_invites(&pool, tenant, invitee, &email).await;
        }
    });
    tokio::time::sleep(Duration::from_millis(260)).await;
    assert!(
        !claim_handle.is_finished(),
        "claim_pending_prism_invites must block on prisms FOR UPDATE"
    );
    lock_tx.commit().await?;
    claim_handle.await?;

    let (grant_count, inv_status): (i64, String) = {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let row: (i64, String) = sqlx::query_as(
            "SELECT \
               (SELECT COUNT(*) FROM resource_grants \
                WHERE tenant_id = $1 AND resource_kind = 'prism' AND resource_id = $2 \
                  AND principal_id = $3), \
               (SELECT status FROM prism_email_invites WHERE tenant_id = $1 AND id = $4)",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(invitee.as_uuid())
        .bind(invite_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        row
    };
    assert_eq!(
        grant_count, 0,
        "invite expired during Prism lock wait must not grant access"
    );
    assert_eq!(inv_status, "pending");
    migrator.raw_pool().close().await;
    Ok(())
}

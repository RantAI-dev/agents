//! Routing previews end to end (`docs/design/routing-examples.md`): a proposed example judged
//! pairwise with a repeat rule, kept apart from runs, cancellable, and limited to what still exists
//! when it finishes. The fixture and the scripted stub are shared with `it_routing_examples`.

use crate::common::pg_urls;
use crate::it_routing_examples::*;

use std::sync::atomic::Ordering;
use std::time::Duration;

use agents_server::routes_workspace::routing_test_runner::run_next_routing_job_in_tenant;
use axum::Router;
use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

async fn start_preview(
    app: &Router,
    token: &str,
    agent_id: Uuid,
    text: &str,
    source_case_id: Option<Uuid>,
) -> TestResult<(StatusCode, Value)> {
    let body = match source_case_id {
        Some(source_case_id) => {
            json!({"agentId": agent_id, "text": text, "sourceCaseId": source_case_id})
        }
        None => json!({"agentId": agent_id, "text": text}),
    };
    call_status(
        app,
        Method::POST,
        "/v1/admin/routing/previews",
        token,
        Some(body),
    )
    .await
}

fn case_id_of(case: &Value) -> TestResult<Uuid> {
    Ok(Uuid::parse_str(
        case.pointer("/id")
            .and_then(Value::as_str)
            .ok_or("case id")?,
    )?)
}

#[tokio::test]
async fn a_preview_judges_pairs_writes_no_example_and_stays_out_of_runs() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let plain = fixture.member("plain", false).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    let source_text = "Bon taksi dari bandara diganti kantor nggak?";
    let source = create_case(
        app,
        &owner.token,
        source_text,
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let source_id = case_id_of(&source)?;
    let fixable = create_case(
        app,
        &owner.token,
        "Soal cuti tahunan?",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let fixable_id = case_id_of(&fixable)?;
    create_case(app, &owner.token, "Halo umum", json!({"kind": "default"})).await?;
    create_case(
        app,
        &owner.token,
        "Soal lembur?",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;

    // Validation, as for an add.
    let (status, body) = start_preview(app, &owner.token, hr.id, "   ", None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(field_code(&body, "/text").as_deref(), Some("required"));
    let (status, body) =
        start_preview(app, &owner.token, hr.id, source_text, Some(Uuid::now_v7())).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        field_code(&body, "/sourceCaseId").as_deref(),
        Some("invalid_value")
    );
    let default_agent = fixture.default_agent_id().await?;
    let (status, body) =
        start_preview(app, &owner.token, default_agent, "halo umum baru", None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        field_code(&body, "/agentId").as_deref(),
        Some("invalid_value")
    );

    // Permission on every preview route.
    let (status, _) = start_preview(app, &plain.token, hr.id, source_text, Some(source_id)).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, started) =
        start_preview(app, &owner.token, hr.id, source_text, Some(source_id)).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    assert_eq!(
        started.pointer("/status").and_then(Value::as_str),
        Some("queued")
    );
    assert_eq!(started.pointer("/summary"), Some(&Value::Null));
    let preview_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    assert!(!preview_id.is_empty());

    // One active at a time, shared with runs in both directions.
    let (status, body) = start_preview(app, &owner.token, hr.id, "teks lain", None).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body.pointer("/error/code").and_then(Value::as_str),
        Some("routing_run_active")
    );
    let (status, _) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/runs",
        &owner.token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/previews/{preview_id}"),
        &plain.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/previews/{preview_id}/cancel"),
        &plain.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let wrong = default_allow().to_string();
    let right = allow_naming(hr.id, 0.9).to_string();
    let flip = [wrong.clone(), right.clone()];
    stub.script(source_text, &flip, 50);
    stub.script("Soal cuti tahunan?", &[flip.clone(), flip].concat(), 50);
    stub.script("Halo umum", &[wrong.clone(), wrong.clone()], 50);
    stub.script("Soal lembur?", &[wrong.clone(), wrong], 50);
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);

    let peak = stub.peak.load(Ordering::SeqCst);
    assert!(
        (2..=4).contains(&peak),
        "cases ran {peak} at a time; a long suite needs them side by side, at most four"
    );
    let (status, preview) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/previews/{preview_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        preview.pointer("/status").and_then(Value::as_str),
        Some("passed"),
        "{preview}"
    );
    assert_eq!(
        preview.pointer("/agentId").and_then(Value::as_str),
        Some(hr.id.to_string().as_str())
    );
    assert_eq!(
        preview.pointer("/agentName").and_then(Value::as_str),
        Some("HR assistant")
    );
    assert_eq!(
        preview.pointer("/answeredEngine").and_then(Value::as_str),
        Some("llm")
    );
    let summary = preview.pointer("/summary").ok_or("summary missing")?;
    assert_eq!(
        summary.pointer("/checked").and_then(Value::as_i64),
        Some(3),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/fixed").and_then(Value::as_i64),
        Some(1),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/broken").and_then(Value::as_i64),
        Some(0),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/stillWrong").and_then(Value::as_i64),
        Some(1),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/silent").and_then(Value::as_i64),
        Some(0),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/unavailable").and_then(Value::as_i64),
        Some(0),
        "{preview}"
    );
    assert_eq!(
        preview
            .pointer("/source/before/outcome")
            .and_then(Value::as_str),
        Some("wrong_agent"),
        "{preview}"
    );
    assert_eq!(
        preview
            .pointer("/source/after/outcome")
            .and_then(Value::as_str),
        Some("passed"),
        "{preview}"
    );
    let changes = preview
        .pointer("/changes")
        .and_then(Value::as_array)
        .ok_or("changes missing")?;
    assert_eq!(changes.len(), 1, "{preview}");
    let change = changes.first().ok_or("change missing")?;
    assert_eq!(
        change.pointer("/caseId").and_then(Value::as_str),
        Some(fixable_id.to_string().as_str())
    );
    assert_eq!(
        change.pointer("/kind").and_then(Value::as_str),
        Some("fixed")
    );

    // A preview writes no example and changes no live card.
    let (status, page) = call_status(
        app,
        Method::GET,
        "/v1/admin/routing/examples",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page.pointer("/data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "{page}"
    );
    stub.enqueue_decision(&allow_naming(hr.id, 0.9), 0);
    let (status, _) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/try",
        &owner.token,
        Some(json!({"message": "pesan lain sama sekali"})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !stub.last_decision_request().contains(source_text),
        "a previewed example reached the live card"
    );

    // It is invisible as a run: list, detail, latest case results and run-cancel all miss it.
    let (status, runs) = call_status(
        app,
        Method::GET,
        "/v1/admin/routing/runs",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{runs}");
    assert_eq!(
        runs.pointer("/data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "{runs}"
    );
    let (status, _) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/runs/{preview_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/runs/{preview_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, page) = call_status(
        app,
        Method::GET,
        "/v1/admin/routing/tests",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    let latest = page
        .pointer("/data")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .all(|row| row.pointer("/latestResult") == Some(&Value::Null))
        })
        .unwrap_or(false);
    assert!(latest, "a preview became a case's latest result: {page}");

    // Tenant isolation on the preview itself.
    let other_stub = Stub::spawn().await?;
    let other = Fixture::new(&migrator_url, &app_url, &other_stub).await?;
    let other_owner = other.member("other", true).await?;
    let (status, _) = call_status(
        &other.app,
        Method::GET,
        &format!("/v1/admin/routing/previews/{preview_id}"),
        &other_owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn a_change_must_repeat_and_silence_is_never_broken() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    let flaky = create_case(
        app,
        &owner.token,
        "Soal yang berfluktuasi?",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let flaky_id = case_id_of(&flaky)?;
    let silent = create_case(
        app,
        &owner.token,
        "Soal yang sunyi?",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let silent_id = case_id_of(&silent)?;
    let breakable = create_case(
        app,
        &owner.token,
        "Soal yang rusak?",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let breakable_id = case_id_of(&breakable)?;

    let (status, started) =
        start_preview(app, &owner.token, hr.id, "Bon taksi diganti?", None).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let preview_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    let wrong = default_allow().to_string();
    let right = allow_naming(hr.id, 0.9).to_string();
    let silence = "not json at all".to_owned();
    // Wrong -> right, but asked again the old cards are right too, so no fix is reported.
    stub.script(
        "Soal yang berfluktuasi?",
        &[wrong.clone(), right.clone(), right.clone(), right.clone()],
        0,
    );
    stub.script("Soal yang sunyi?", &[right.clone(), silence], 0);
    // Right -> wrong, and asked again it is still so.
    let flip = [right, wrong];
    stub.script("Soal yang rusak?", &[flip.clone(), flip].concat(), 0);
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);

    let (status, preview) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/previews/{preview_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        preview.pointer("/status").and_then(Value::as_str),
        Some("failed"),
        "{preview}"
    );
    let summary = preview.pointer("/summary").ok_or("summary missing")?;
    assert_eq!(
        summary.pointer("/checked").and_then(Value::as_i64),
        Some(2),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/fixed").and_then(Value::as_i64),
        Some(0),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/broken").and_then(Value::as_i64),
        Some(1),
        "{preview}"
    );
    assert_eq!(
        summary.pointer("/silent").and_then(Value::as_i64),
        Some(1),
        "{preview}"
    );
    let changes = preview
        .pointer("/changes")
        .and_then(Value::as_array)
        .ok_or("changes missing")?;
    assert_eq!(changes.len(), 1, "{preview}");
    let change = changes.first().ok_or("change missing")?;
    let changed_case = change.pointer("/caseId").and_then(Value::as_str);
    assert_eq!(
        changed_case,
        Some(breakable_id.to_string().as_str()),
        "{preview}"
    );
    assert_ne!(
        changed_case,
        Some(flaky_id.to_string().as_str()),
        "{preview}"
    );
    assert_ne!(
        changed_case,
        Some(silent_id.to_string().as_str()),
        "{preview}"
    );
    Ok(())
}

#[tokio::test]
async fn a_source_only_preview_passes_with_zero_checked() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    let source = create_case(
        app,
        &owner.token,
        "Bon taksi diganti?",
        json!({"kind": "agent", "agentId": hr.id}),
    )
    .await?;
    let source_id = case_id_of(&source)?;
    let (status, started) = start_preview(
        app,
        &owner.token,
        hr.id,
        "Bon taksi diganti?",
        Some(source_id),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let preview_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    stub.enqueue_decision(&default_allow(), 0);
    stub.enqueue_decision(&allow_naming(hr.id, 0.9), 0);
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);
    let (status, preview) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/previews/{preview_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        preview.pointer("/status").and_then(Value::as_str),
        Some("passed"),
        "{preview}"
    );
    assert_eq!(
        preview.pointer("/summary/checked").and_then(Value::as_i64),
        Some(0),
        "{preview}"
    );
    assert_eq!(
        preview
            .pointer("/source/after/outcome")
            .and_then(Value::as_str),
        Some("passed"),
        "{preview}"
    );
    Ok(())
}

#[tokio::test]
async fn an_unavailable_only_preview_errors_with_a_null_code() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    let hidden = create_agent(
        app,
        &owner.token,
        json!({"name": "Hidden desk", "systemPrompt": "secret", "routable": false}),
    )
    .await?;
    create_case(
        app,
        &owner.token,
        "Soal tersembunyi?",
        json!({"kind": "agent", "agentId": hidden.id}),
    )
    .await?;
    let (status, started) =
        start_preview(app, &owner.token, hr.id, "Bon taksi diganti?", None).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let preview_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let before = stub.decision_requests().len();
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);
    assert_eq!(
        stub.decision_requests().len(),
        before,
        "an unavailable case called the model"
    );
    let (status, preview) = call_status(
        app,
        Method::GET,
        &format!("/v1/admin/routing/previews/{preview_id}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        preview.pointer("/status").and_then(Value::as_str),
        Some("error"),
        "{preview}"
    );
    assert_eq!(
        preview.pointer("/errorCode"),
        Some(&Value::Null),
        "{preview}"
    );
    assert_eq!(
        preview
            .pointer("/summary/unavailable")
            .and_then(Value::as_i64),
        Some(1),
        "{preview}"
    );
    assert_eq!(
        preview.pointer("/summary/checked").and_then(Value::as_i64),
        Some(0),
        "{preview}"
    );
    Ok(())
}

#[tokio::test]
async fn cancelling_a_preview_and_preview_retention_stay_apart_from_runs() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    create_case(app, &owner.token, "Halo umum", json!({"kind": "default"})).await?;

    // Cancel a queued preview; a second cancel conflicts; the run routes miss it entirely.
    let (status, started) =
        start_preview(app, &owner.token, hr.id, "Bon taksi diganti?", None).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let preview_id = started
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let (status, cancelled) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/previews/{preview_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(
        cancelled.pointer("/status").and_then(Value::as_str),
        Some("cancelled")
    );
    let (status, _) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/previews/{preview_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/previews/{preview_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, started_run) = call_status(
        app,
        Method::POST,
        "/v1/admin/routing/runs",
        &owner.token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started_run}");
    let run_id = started_run
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let (status, _) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/previews/{run_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call_status(
        app,
        Method::POST,
        &format!("/v1/admin/routing/runs/{run_id}/cancel"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);

    // Retention: seed 21 finished runs and 6 finished previews; a read prunes runs to 20
    // and previews to their own 5, never eating each other's rows.
    {
        let mut tx = fixture
            .pool
            .begin_tenant(fixture.tenant, Some(owner.user_id))
            .await?;
        for index in 0..21 {
            sqlx::query(
                "INSERT INTO routing_test_runs (id, tenant_id, status, policy_version, finished_at, created_by) \
                 VALUES ($1, $2, 'passed', 1, now() - ($3 || ' seconds')::interval, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(fixture.tenant.as_uuid())
            .bind((30 - index).to_string())
            .bind(owner.user_id.as_uuid())
            .execute(tx.conn())
            .await?;
        }
        for index in 0..6 {
            sqlx::query(
                "INSERT INTO routing_test_runs \
                   (id, tenant_id, status, policy_version, proposal_agent_id, proposal_text, finished_at, created_by) \
                 VALUES ($1, $2, 'passed', 1, $3, $4, now() - ($5 || ' seconds')::interval, $6)",
            )
            .bind(Uuid::now_v7())
            .bind(fixture.tenant.as_uuid())
            .bind(hr.id)
            .bind(format!("seeded proposal {index}"))
            .bind((30 - index).to_string())
            .bind(owner.user_id.as_uuid())
            .execute(tx.conn())
            .await?;
        }
        tx.commit().await?;
    }
    let (status, runs) = call_status(
        app,
        Method::GET,
        "/v1/admin/routing/runs",
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{runs}");
    assert_eq!(
        runs.pointer("/data")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(20),
        "{runs}"
    );
    {
        let mut tx = fixture.pool.begin_tenant(fixture.tenant, None).await?;
        let previews: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM routing_test_runs \
             WHERE proposal_agent_id IS NOT NULL \
               AND status IN ('passed', 'failed', 'error', 'cancelled')",
        )
        .fetch_one(tx.conn())
        .await?;
        let runs_count: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM routing_test_runs \
             WHERE proposal_agent_id IS NULL \
               AND status IN ('passed', 'failed', 'error', 'cancelled')",
        )
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(previews, 5, "finished previews were not pruned to five");
        assert_eq!(runs_count, 20, "finished runs were not pruned to twenty");
    }
    Ok(())
}

/// Four saved tests whose sides disagree, so each would ask four times, and a started preview.
async fn slow_preview(
    fixture: &Fixture,
    stub: &Stub,
    owner: &Member,
    hr: Uuid,
    delay_ms: u64,
) -> TestResult<(String, Vec<Uuid>)> {
    let right = allow_naming(hr, 0.9).to_string();
    let wrong = default_allow().to_string();
    let mut ids = Vec::new();
    for message in ["Soal satu?", "Soal dua?", "Soal tiga?", "Soal empat?"] {
        let case = create_case(
            &fixture.app,
            &owner.token,
            message,
            json!({"kind": "agent", "agentId": hr}),
        )
        .await?;
        ids.push(case_id_of(&case)?);
        let sides = if message == "Soal satu?" {
            [right.clone(), wrong.clone()]
        } else {
            [wrong.clone(), right.clone()]
        };
        stub.script(message, &[sides.clone(), sides].concat(), delay_ms);
    }
    let (status, started) =
        start_preview(&fixture.app, &owner.token, hr, "Bon taksi diganti?", None).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let id = started
        .get("id")
        .and_then(Value::as_str)
        .ok_or("preview id")?;
    Ok((id.to_owned(), ids))
}

async fn run_in_background(
    fixture: &Fixture,
    stub: &Stub,
) -> TestResult<tokio::task::JoinHandle<bool>> {
    let asked = stub.decision_requests().len();
    let (state, tenant) = (fixture.state.clone(), fixture.tenant);
    let running = tokio::spawn(async move {
        run_next_routing_job_in_tenant(&state, Some(tenant))
            .await
            .unwrap_or(false)
    });
    for _ in 0..100 {
        if stub.decision_requests().len() >= asked + 4 {
            return Ok(running);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err("the preview never asked the model".into())
}

#[tokio::test]
async fn a_verdict_covers_only_the_tests_and_agent_that_still_exist() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;

    // The one test the example breaks is deleted, and another is added, while it is checked.
    let (id, cases) = slow_preview(&fixture, &stub, &owner, hr.id, 200).await?;
    let running = run_in_background(&fixture, &stub).await?;
    let broken = cases.first().ok_or("no case")?;
    let (status, _) = call_status(
        app,
        Method::DELETE,
        &format!("/v1/admin/routing/tests/{broken}"),
        &owner.token,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // Another changes what it expects, so the answer it got judges nothing.
    let edited = cases.get(1).ok_or("no second case")?;
    let (status, body) = call_status(
        app,
        Method::PATCH,
        &format!("/v1/admin/routing/tests/{edited}"),
        &owner.token,
        Some(json!({"message": "Soal dua?", "expected": {"kind": "default"}})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    create_case(app, &owner.token, "Soal baru?", json!({"kind": "default"})).await?;
    assert!(running.await?);
    let path = format!("/v1/admin/routing/previews/{id}");
    let (_, preview) = call_status(app, Method::GET, &path, &owner.token, None).await?;
    for (pointer, expected) in [
        ("/status", json!("passed")),
        ("/summary/checked", json!(2)),
        ("/summary/fixed", json!(2)),
        ("/summary/broken", json!(0)),
        ("/totalCases", json!(2)),
        ("/completedCases", json!(2)),
    ] {
        assert_eq!(
            preview.pointer(pointer),
            Some(&expected),
            "{pointer}: {preview}"
        );
    }

    // The agent the example is for is deleted while it is checked: there is nothing to judge.
    let case_path = "/v1/admin/routing/tests";
    for case in cases.iter().skip(1) {
        let one = format!("{case_path}/{case}");
        call_status(app, Method::DELETE, &one, &owner.token, None).await?;
    }
    let (id, _) = slow_preview(&fixture, &stub, &owner, hr.id, 400).await?;
    let running = run_in_background(&fixture, &stub).await?;
    let agent_path = format!("/v1/agents/{}", hr.id);
    let (status, _) = call_status(app, Method::DELETE, &agent_path, &owner.token, None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(running.await?);
    let path = format!("/v1/admin/routing/previews/{id}");
    let (_, preview) = call_status(app, Method::GET, &path, &owner.token, None).await?;
    assert_eq!(preview.pointer("/status"), Some(&json!("error")));
    assert_eq!(
        preview.pointer("/errorCode"),
        Some(&json!("unavailable")),
        "{preview}"
    );
    assert_eq!(preview.pointer("/summary"), Some(&Value::Null));
    Ok(())
}

#[tokio::test]
async fn a_cancelled_preview_stops_asking_and_only_its_tenant_can_cancel_it() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    let other_stub = Stub::spawn().await?;
    let other = Fixture::new(&migrator_url, &app_url, &other_stub).await?;
    let stranger = other.member("stranger", true).await?;
    let (id, _) = slow_preview(&fixture, &stub, &owner, hr.id, 400).await?;
    let running = run_in_background(&fixture, &stub).await?;
    let cancel = format!("/v1/admin/routing/previews/{id}/cancel");

    let (status, _) = call_status(&other.app, Method::POST, &cancel, &stranger.token, None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call_status(app, Method::POST, &cancel, &owner.token, None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(running.await?);
    // Long enough for anything left behind to ask its repeats.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        stub.decision_requests().len(),
        4,
        "a cancelled check kept asking the model"
    );
    Ok(())
}

#[tokio::test]
async fn a_queued_preview_refuses_an_agent_that_became_the_default() -> TestResult {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(std::env::var("CI").is_err(), "database URLs required in CI");
        return Ok(());
    };
    let stub = Stub::spawn().await?;
    let fixture = Fixture::new(&migrator_url, &app_url, &stub).await?;
    let owner = fixture.member("owner", true).await?;
    let app = &fixture.app;
    let hr = create_agent(
        app,
        &owner.token,
        json!({"name": "HR assistant", "systemPrompt": "You are HR."}),
    )
    .await?;
    create_case(app, &owner.token, "Halo umum", json!({"kind": "default"})).await?;
    let (status, started) =
        start_preview(app, &owner.token, hr.id, "Bon taksi diganti?", None).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    fixture.make_default(&owner, hr.id).await?;
    assert!(run_next_routing_job_in_tenant(&fixture.state, Some(fixture.tenant)).await?);

    let id = started.get("id").and_then(Value::as_str).ok_or("id")?;
    let path = format!("/v1/admin/routing/previews/{id}");
    let (_, preview) = call_status(app, Method::GET, &path, &owner.token, None).await?;
    assert_eq!(
        preview.pointer("/errorCode"),
        Some(&json!("unavailable")),
        "{preview}"
    );
    assert_eq!(stub.decision_requests().len(), 0);
    Ok(())
}

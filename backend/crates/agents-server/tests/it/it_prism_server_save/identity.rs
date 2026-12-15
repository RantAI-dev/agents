//! Snapshot, language and identity rules for answer saves and Prism creation.
use super::*;

#[tokio::test]
async fn identical_svg_bytes_under_two_palettes_make_two_versions_with_different_snapshots()
-> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let ds1 = Uuid::now_v7();
    let ds2 = Uuid::now_v7();
    for (id, name, accent) in [(ds1, "Warm", "#b45309"), (ds2, "Green", "#16a34a")] {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO design_systems (id, tenant_id, name, tokens_json, design_rules_md) \
             VALUES ($1, $2, $3, $4, '- calm')",
        )
        .bind(id)
        .bind(fx.tenant_a.as_uuid())
        .bind(name)
        .bind(json!({ "color": { "primary": accent, "background": "#ffffff" } }))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let chat = fx.chat(false).await?;
    let body = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\">\
                <rect width=\"10\" height=\"10\" fill=\"var(--ds-accent)\"/></svg>";
    let content = tag("chart", "svg", "Palette", body);
    let first = fx
        .message(chat, &content, "active", None, Some("completed"))
        .await?;
    let (status, value) = fx
        .save(
            &fx.tok_owner,
            chat,
            first,
            0,
            json!({ "designSystemId": ds1 }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved_first: SaveChatPrismResponse = serde_json::from_value(value)?;
    let second = fx
        .message(chat, &content, "active", None, Some("completed"))
        .await?;
    let (status, value) = fx
        .save(
            &fx.tok_owner,
            chat,
            second,
            0,
            json!({ "designSystemId": ds2 }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved_second: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_eq!(saved_second.prism_id, saved_first.prism_id);
    assert_eq!(saved_second.latest_version, 2);

    let detail = fx.prism(saved_first.prism_id).await?;
    assert_eq!(detail.prism.design_system_id, Some(ds2));
    let v1 = detail
        .versions
        .iter()
        .find(|v| v.version == 1)
        .ok_or("v1")?;
    let v2 = detail
        .versions
        .iter()
        .find(|v| v.version == 2)
        .ok_or("v2")?;
    assert_eq!(v1.body_content, body);
    assert_eq!(v2.body_content, body);
    assert_eq!(
        v1.resolved_theme.get("--ds-accent").map(String::as_str),
        Some("#b45309")
    );
    assert_eq!(
        v2.resolved_theme.get("--ds-accent").map(String::as_str),
        Some("#16a34a")
    );
    Ok(())
}

#[tokio::test]
async fn identical_script_bytes_with_a_different_language_make_a_new_version() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let body = "print(1)";
    let python = "<rantai-artifact id=\"scr\" kind=\"code\" language=\"python\" title=\"Script\">\
                  print(1)</rantai-artifact>";
    let javascript = "<rantai-artifact id=\"scr\" kind=\"code\" language=\"javascript\" title=\"Script\">\
                      print(1)</rantai-artifact>";
    let first = fx
        .message(chat, python, "active", None, Some("completed"))
        .await?;
    let (status, value) = fx.save(&fx.tok_owner, chat, first, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved_first: SaveChatPrismResponse = serde_json::from_value(value)?;
    let second = fx
        .message(chat, javascript, "active", None, Some("completed"))
        .await?;
    let (status, value) = fx.save(&fx.tok_owner, chat, second, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved_second: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_eq!(saved_second.prism_id, saved_first.prism_id);
    assert_eq!(saved_second.latest_version, 2);

    let detail = fx.prism(saved_first.prism_id).await?;
    let v1 = detail
        .versions
        .iter()
        .find(|v| v.version == 1)
        .ok_or("v1")?;
    let v2 = detail
        .versions
        .iter()
        .find(|v| v.version == 2)
        .ok_or("v2")?;
    assert_eq!(v1.body_content, body);
    assert_eq!(v2.body_content, body);
    assert_eq!(v1.language.as_deref(), Some("python"));
    assert_eq!(v1.entry_file.as_deref(), Some("main.py"));
    assert_eq!(v2.language.as_deref(), Some("javascript"));
    assert_eq!(v2.entry_file.as_deref(), Some("main.js"));
    Ok(())
}

#[tokio::test]
async fn repeating_the_same_design_system_keeps_the_snapshot_until_refreshed() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let ds_id = Uuid::now_v7();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO design_systems (id, tenant_id, name, tokens_json, design_rules_md) \
             VALUES ($1, $2, 'DS', $3, '- calm')",
        )
        .bind(ds_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(json!({ "color": { "primary": "#b45309", "background": "#ffffff" } }))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let body = "<h1>One</h1>";
    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "html", "title": "Doc", "entryFile": "index.html",
                "designSystemId": ds_id, "bodyContent": body,
                "files": [{ "path": "index.html", "contentType": "text/html",
                             "sizeBytes": body.len(), "sha256Hex": sha256_hex(body) }]
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let created: PrismDto = serde_json::from_value(value)?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query("UPDATE design_systems SET tokens_json = $2 WHERE id = $1")
            .bind(ds_id)
            .bind(json!({ "color": { "primary": "#16a34a", "background": "#ecfdf5" } }))
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    // Repeating the Prism's own design system keeps the old pinned snapshot.
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/versions", created.id),
            &fx.tok_owner,
            Some(json!({
                "bodyContent": "<h1>Two</h1>", "designSystemId": ds_id,
                "expectedBaseVersion": 1
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value.get("version").and_then(Value::as_i64), Some(2));
    let detail = fx.prism(created.id).await?;
    let v2 = detail
        .versions
        .iter()
        .find(|v| v.version == 2)
        .ok_or("v2")?;
    assert_eq!(
        v2.resolved_theme.get("--ds-accent").map(String::as_str),
        Some("#b45309")
    );
    // Explicit refresh applies the design system's new tokens.
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/versions", created.id),
            &fx.tok_owner,
            Some(json!({
                "bodyContent": "<h1>Three</h1>", "designSystemId": ds_id,
                "refreshDesign": true, "expectedBaseVersion": 2
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value.get("version").and_then(Value::as_i64), Some(3));
    let detail = fx.prism(created.id).await?;
    let v3 = detail
        .versions
        .iter()
        .find(|v| v.version == 3)
        .ok_or("v3")?;
    assert_eq!(
        v3.resolved_theme.get("--ds-accent").map(String::as_str),
        Some("#16a34a")
    );
    Ok(())
}

#[tokio::test]
async fn a_wrong_client_digest_and_size_on_create_is_ignored() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let body = "<h1>Server source</h1>";
    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "html", "title": "Trusted", "entryFile": "index.html",
                "bodyContent": body,
                "files": [{ "path": "index.html", "contentType": "text/html",
                             "sizeBytes": 1, "sha256Hex": "0".repeat(64) }]
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let derived: PrismDto = serde_json::from_value(value)?;
    // Paired control: the ordinary matching create produces the same manifest digest.
    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "html", "title": "Matching", "entryFile": "index.html",
                "bodyContent": body,
                "files": [{ "path": "index.html", "contentType": "text/html",
                             "sizeBytes": body.len(), "sha256Hex": sha256_hex(body) }]
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let matching: PrismDto = serde_json::from_value(value)?;
    let derived_detail = fx.prism(derived.id).await?;
    let matching_detail = fx.prism(matching.id).await?;
    assert_eq!(
        derived_detail
            .versions
            .first()
            .map(|v| v.content_sha256.as_str()),
        matching_detail
            .versions
            .first()
            .map(|v| v.content_sha256.as_str())
    );
    Ok(())
}

#[tokio::test]
async fn a_language_conflicting_with_the_entry_file_is_refused_on_create_and_versions() -> TestResult
{
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "code", "title": "Wrong", "entryFile": "main.ts",
                "language": "python", "bodyContent": "print(1)", "files": []
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("invalid_request")
    );
    assert_eq!(
        value
            .pointer("/error/errors/0/field")
            .and_then(Value::as_str),
        Some("/language")
    );

    let (status, value) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "code", "title": "Right", "entryFile": "main.py",
                "language": "python", "bodyContent": "print(1)", "files": []
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let created: PrismDto = serde_json::from_value(value)?;

    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/versions", created.id),
            &fx.tok_owner,
            Some(json!({
                "entryFile": "main.ts", "language": "python",
                "bodyContent": "print(2)", "expectedBaseVersion": 1
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(
        value
            .pointer("/error/errors/0/field")
            .and_then(Value::as_str),
        Some("/language")
    );
    assert_eq!(fx.prism(created.id).await?.versions.len(), 1);

    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/versions", created.id),
            &fx.tok_owner,
            Some(json!({
                "entryFile": "main.py", "language": "python",
                "bodyContent": "print(2)", "expectedBaseVersion": 1
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value.get("version").and_then(Value::as_i64), Some(2));
    Ok(())
}

#[tokio::test]
async fn two_long_ids_that_share_a_prefix_bind_to_two_prisms() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let prefix = "a".repeat(64);
    let id_a = format!("{prefix}111111");
    let id_b = format!("{prefix}222222");
    let mut saved_ids = Vec::new();
    let mut binding_keys = Vec::new();
    for (id, body) in [(&id_a, "<p>A</p>"), (&id_b, "<p>B</p>")] {
        let message = fx
            .message(
                chat,
                &tag(id, "html", "Doc", body),
                "active",
                None,
                Some("completed"),
            )
            .await?;
        let (status, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
        saved_ids.push(saved.prism_id);
        binding_keys.push(saved.binding_key);
    }
    assert_ne!(saved_ids.first(), saved_ids.get(1));
    assert_ne!(binding_keys.first(), binding_keys.get(1));
    assert!(
        binding_keys.iter().all(|key| key.chars().count() <= 64),
        "{binding_keys:?}"
    );
    Ok(())
}

#[tokio::test]
async fn chat_save_keeps_the_snapshot_on_a_repeated_design_until_refreshed() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let ds_id = Uuid::now_v7();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO design_systems (id, tenant_id, name, tokens_json, design_rules_md) \
             VALUES ($1, $2, 'DS', $3, '- calm')",
        )
        .bind(ds_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(json!({ "color": { "primary": "#b45309", "background": "#ffffff" } }))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let chat = fx.chat(false).await?;
    let first = fx
        .message(
            chat,
            &tag("doc", "html", "Doc", "<h1>One</h1>"),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, value) = fx
        .save(
            &fx.tok_owner,
            chat,
            first,
            0,
            json!({ "designSystemId": ds_id }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query("UPDATE design_systems SET tokens_json = $2 WHERE id = $1")
            .bind(ds_id)
            .bind(json!({ "color": { "primary": "#16a34a", "background": "#ecfdf5" } }))
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let second = fx
        .message(
            chat,
            &tag("doc", "html", "Doc", "<h1>Two</h1>"),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, value) = fx
        .save(
            &fx.tok_owner,
            chat,
            second,
            0,
            json!({ "designSystemId": ds_id }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let v2: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_eq!(v2.latest_version, 2);
    let detail = fx.prism(saved.prism_id).await?;
    let version2 = detail
        .versions
        .iter()
        .find(|v| v.version == 2)
        .ok_or("v2")?;
    assert_eq!(
        version2
            .resolved_theme
            .get("--ds-accent")
            .map(String::as_str),
        Some("#b45309"),
        "old snapshot stays on a repeated design system"
    );
    let third = fx
        .message(
            chat,
            &tag("doc", "html", "Doc", "<h1>Three</h1>"),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, value) = fx
        .save(
            &fx.tok_owner,
            chat,
            third,
            0,
            json!({ "designSystemId": ds_id, "refreshDesign": true }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let v3: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_eq!(v3.latest_version, 3);
    let detail = fx.prism(saved.prism_id).await?;
    let version3 = detail
        .versions
        .iter()
        .find(|v| v.version == 3)
        .ok_or("v3")?;
    assert_eq!(
        version3
            .resolved_theme
            .get("--ds-accent")
            .map(String::as_str),
        Some("#16a34a"),
        "refreshDesign applies the new tokens"
    );
    Ok(())
}

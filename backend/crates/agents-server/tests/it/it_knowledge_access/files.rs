//! A turn takes its time: what it was allowed when it accepted its files may be gone when it
//! searches, and the files it accepted have to be there when its messages are stored.
use super::*;

use agents_server::storage::{ObjectStore, S3Config};
use agents_worker::files::purge_tenant_rows;

/// The smallest picture there is.
const PIXEL: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVQI12P4z8AAAAMBAQAY3Y2wAAAAAElFTkSuQmCC";

/// An object store whose answers to reads can be held back.
#[derive(Clone)]
struct Pictures {
    asked: Arc<Semaphore>,
    go: Arc<Semaphore>,
}

impl Pictures {
    async fn spawn() -> TestResult<(Self, ObjectStore)> {
        let pictures = Self {
            asked: Arc::new(Semaphore::new(0)),
            go: Arc::new(Semaphore::new(0)),
        };
        let told = pictures.clone();
        let router = Router::new().fallback(move |method: Method| {
            let told = told.clone();
            async move {
                if method != Method::GET {
                    return StatusCode::OK.into_response();
                }
                told.asked.add_permits(1);
                if let Ok(permit) = told.go.acquire().await {
                    permit.forget();
                }
                BASE64.decode(PIXEL).unwrap_or_default().into_response()
            }
        });
        let store = ObjectStore::s3(S3Config {
            endpoint: serve(router).await?,
            bucket: "bucket".to_owned(),
            region: "us-east-1".to_owned(),
            access_key: "key".to_owned(),
            secret_key: "secret".to_owned(),
        })?;
        Ok((pictures, store))
    }
}

impl Fx {
    fn stored_in(&self, storage: ObjectStore) -> Self {
        let state = AppState {
            storage,
            ..self.state.clone()
        };
        let person = |who: &Person| Person {
            id: who.id,
            email: who.email.clone(),
            token: who.token.clone(),
        };
        Self {
            app: build_router_and_openapi(state.clone()).0,
            state,
            pool: self.pool.clone(),
            tenant: self.tenant,
            owner: person(&self.owner),
            member: person(&self.member),
        }
    }

    async fn upload(&self, who: &Person, name: &str, base64: &str) -> TestResult<Uuid> {
        let body = json!({ "filename": name, "dataBase64": base64 });
        id(&self.ok(who, Method::POST, "/v1/files", Some(body)).await?)
    }
}

#[tokio::test]
async fn the_first_search_of_a_turn_asks_for_access_after_its_files_arrived() -> TestResult {
    let Some(f) = Fx::local().await? else {
        return Ok(());
    };
    let (pictures, store) = Pictures::spawn().await?;
    let f = f.stored_in(store);
    let (kept, lost, late) = (
        f.kb("Kept").await?,
        f.kb("Lost").await?,
        f.kb("Late").await?,
    );
    for (kb, text) in [
        (kept, "Merapi one."),
        (lost, "Merapi two."),
        (late, "Merapi three."),
    ] {
        f.doc(kb, "Note", text, &[]).await?;
    }
    f.share(kept, &f.member, "view").await?;
    f.share(lost, &f.member, "view").await?;
    let picture = f.upload(&f.member, "pixel.png", PIXEL).await?;
    let chat = f.chat(&f.member, json!({ "title": "Turn" })).await?;
    let question = json!({
        "content": "Merapi", "kbIds": [kept, lost, late], "attachmentIds": [picture]
    });
    let interrupt = async {
        tokio::time::timeout(LONG, pictures.asked.acquire())
            .await??
            .forget();
        f.unshare(lost, &f.member).await?;
        // Access given meanwhile starts with the next turn.
        f.share(late, &f.member, "view").await?;
        pictures.go.add_permits(1);
        TestResult::Ok(())
    };
    let (stream, interrupted) = tokio::join!(f.ask(&f.member, chat, question), interrupt);
    interrupted?;
    let stream = stream?;
    assert!(stream.contains("Merapi one."), "{stream}");
    assert!(!stream.contains("Merapi two."), "{stream}");
    assert!(!stream.contains("Merapi three."), "{stream}");
    let detail = f.get(&f.member, &format!("/v1/chats/{chat}")).await?;
    // Settled on the way out as well, so only the number of sources says what was found.
    assert_eq!(arr(at(&detail, "/messages/1")?, "citations")?.len(), 1);
    Ok(())
}

/// A file sent in one chat is sent again in another, and the first chat is deleted while the second
/// still waits for its answer.
#[tokio::test]
async fn a_file_is_not_swept_from_under_the_turn_that_accepted_it() -> TestResult {
    let model = Model::spawn().await?;
    let Some(f) = Fx::with(Backends {
        model: Some(&model),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(());
    };
    let Ok(maintenance) = std::env::var("MAINTENANCE_DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "MAINTENANCE_DATABASE_URL");
        return Ok(());
    };
    let worker = DbPool::connect(&maintenance, 1).await?;
    let dir = std::env::temp_dir().join(format!("rantai-it-swept-{}", Uuid::now_v7()));
    let f = f.stored_in(ObjectStore::local(&dir));
    let file = f
        .upload(&f.member, "note.txt", &BASE64.encode("A note."))
        .await?;
    let question = json!({ "content": "What is this?", "attachmentIds": [file] });
    let first = f.chat(&f.member, json!({ "title": "First" })).await?;
    model.play(vec![says("A note.")], &[])?;
    f.ask(&f.member, first, question.clone()).await?;

    let second = f.chat(&f.member, json!({ "title": "Second" })).await?;
    model.play(vec![says("Still a note.")], &[1])?;
    let sweep = async {
        model.held().await?;
        f.ok(
            &f.member,
            Method::DELETE,
            &format!("/v1/chats/{first}"),
            None,
        )
        .await?;
        assert_eq!(purge_tenant_rows(&worker, f.tenant).await?, 0);
        model.release()
    };
    let (stream, swept) = tokio::join!(f.ask(&f.member, second, question), sweep);
    swept?;
    assert!(stream?.contains("Still a note."));
    let detail = f.get(&f.member, &format!("/v1/chats/{second}")).await?;
    let attached = at(&detail, "/messages/0/attachments/0/id")?;
    assert_eq!(attached, &json!(file));
    let content = format!("/v1/files/{file}/content");
    f.get(&f.member, &content).await?;

    // Its message keeps it now. Once that chat is gone too, nothing does, not even the turn.
    f.ok(
        &f.member,
        Method::DELETE,
        &format!("/v1/chats/{second}"),
        None,
    )
    .await?;
    let later = "UPDATE chat_attachments SET reserved_until = now() WHERE reserved_until > now()";
    let mut tx = f.pool.begin_tenant(f.tenant, Some(f.member.id)).await?;
    sqlx::query(later).execute(tx.conn()).await?;
    tx.commit().await?;
    assert_eq!(purge_tenant_rows(&worker, f.tenant).await?, 1);
    let gone = call(&f.app, Method::GET, &content, &f.member.token, None).await?;
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);
    let _ = tokio::fs::remove_dir_all(&dir).await;
    Ok(())
}

/// What the first message of `chat` names.
async fn attached(f: &Fx, chat: Uuid) -> TestResult<Vec<Value>> {
    let detail = f.get(&f.member, &format!("/v1/chats/{chat}")).await?;
    let files = arr(at(&detail, "/messages/0")?, "attachments")?;
    files
        .iter()
        .map(|file| Ok(at(file, "/id")?.clone()))
        .collect()
}

async fn with_model(model: &Model) -> TestResult<Option<Fx>> {
    let Some(f) = Fx::with(Backends {
        model: Some(model),
        ..Backends::default()
    })
    .await?
    else {
        return Ok(None);
    };
    let dir = std::env::temp_dir().join(format!("rantai-it-files-{}", Uuid::now_v7()));
    Ok(Some(f.stored_in(ObjectStore::local(&dir))))
}

#[tokio::test]
async fn a_file_of_an_incognito_chat_is_not_taken_into_a_normal_one() -> TestResult {
    let model = Model::spawn().await?;
    let Some(f) = with_model(&model).await? else {
        return Ok(());
    };
    let new_chat = async |incognito: bool| {
        f.chat(
            &f.member,
            json!({ "title": "Turn", "isIncognito": incognito }),
        )
        .await
    };
    let expires = async |file: Uuid| -> TestResult<Option<String>> {
        let mut tx = f.pool.begin_tenant(f.tenant, Some(f.member.id)).await?;
        let sql = "SELECT expires_at::text FROM chat_attachments WHERE id = $1";
        let at = sqlx::query_scalar(sql).bind(file).fetch_one(tx.conn());
        let at = at.await?;
        tx.commit().await?;
        Ok(at)
    };
    for (sent_first, sent_again, is_taken) in [
        (true, false, false),
        (true, true, true),
        (false, false, true),
        (false, true, true),
    ] {
        let case = format!("{sent_first} {sent_again}");
        let note = BASE64.encode("A note.");
        let file = f.upload(&f.member, "note.txt", &note).await?;
        let question = json!({ "content": "What is this?", "attachmentIds": [file] });
        let first = new_chat(sent_first).await?;
        model.play(vec![says("A note."), says("Again.")], &[])?;
        f.ask(&f.member, first, question.clone()).await?;
        let before = expires(file).await?;
        assert_eq!(before.is_some(), sent_first, "{case}");

        let second = new_chat(sent_again).await?;
        let path = format!("/v1/chats/{second}/messages");
        let res = call(&f.app, Method::POST, &path, &f.member.token, Some(question)).await?;
        let status = res.status();
        let answer = body_text(res).await?;
        if is_taken {
            assert_eq!(status, StatusCode::OK, "{case}: {answer}");
            assert_eq!(attached(&f, second).await?, [json!(file)], "{case}");
        } else {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{case}: {answer}");
            let answer: Value = serde_json::from_str(&answer)?;
            assert_eq!(
                text_at(&answer, "/error/errors/0/field")?,
                "/attachmentIds/0"
            );
            assert_eq!(text_at(&answer, "/error/errors/0/code")?, "incognito_file");
            assert_eq!(model.requests()?.len(), 1, "nothing was asked");
        }
        assert_eq!(expires(file).await?, before, "{case}");
    }
    Ok(())
}

#[tokio::test]
async fn a_stored_message_names_only_files_that_are_still_there() -> TestResult {
    let model = Model::spawn().await?;
    let Some(f) = with_model(&model).await? else {
        return Ok(());
    };
    let note = BASE64.encode("A note.");
    for change in [
        "deleted",
        "expired",
        "taken by an incognito chat",
        "nothing",
    ] {
        let file = f.upload(&f.member, "note.txt", &note).await?;
        let kept = f.upload(&f.member, "kept.txt", &note).await?;
        let chat = f.chat(&f.member, json!({ "title": "Turn" })).await?;
        let other = json!({ "title": "Other", "isIncognito": true });
        let other = f.chat(&f.member, other).await?;
        let question = json!({ "content": "What is this?", "attachmentIds": [file, kept] });
        let script = vec![says("A note."), says("A note.")];
        model.play(script, &[1])?;
        let interrupt = async {
            model.held().await?;
            match change {
                "deleted" => {
                    let path = format!("/v1/files/{file}");
                    f.ok(&f.member, Method::DELETE, &path, None).await?;
                }
                "expired" => {
                    f.sql(
                        "UPDATE chat_attachments SET is_incognito = true, expires_at = now() \
                         WHERE id = $1",
                        file,
                    )
                    .await?;
                }
                "nothing" => {}
                _ => {
                    let body = json!({ "content": "And here?", "attachmentIds": [file] });
                    f.ask(&f.member, other, body).await?;
                }
            }
            model.release()
        };
        let (stream, interrupted) = tokio::join!(f.ask(&f.member, chat, question), interrupt);
        interrupted?;
        assert!(stream?.contains("A note."), "{change}");
        let expected = if change == "nothing" {
            vec![json!(file), json!(kept)]
        } else {
            vec![json!(kept)]
        };
        assert_eq!(attached(&f, chat).await?, expected, "{change}");
    }
    Ok(())
}

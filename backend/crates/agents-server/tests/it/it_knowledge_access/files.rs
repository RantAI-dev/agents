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

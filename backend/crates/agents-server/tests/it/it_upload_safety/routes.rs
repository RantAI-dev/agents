use super::*;
use crate::common::{
    add_membership, at, call, grant_admin, id, new_tenant, new_user, require_pg, token,
};

use std::sync::Arc;

use agents_db::DbPool;
use agents_kb::RantaiKbService;
use agents_kernel::TenantId;
use agents_server::storage::ObjectStore;
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::http::{Method, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio::net::TcpListener;

const NO_TEXT: &str = "No readable text was found in this file.";
const NOT_READ: &str = "The file could not be read.";
const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];
const MIB: usize = 1024 * 1024;

struct Fx {
    lab: Lab,
    pool: DbPool,
    tenant: TenantId,
    token: String,
}

impl Fx {
    async fn new(lab: Lab, connections: u32) -> TestResult<Option<Self>> {
        let Some((migrator_url, app_url)) = require_pg() else {
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(&app_url, connections).await?;
        let tenant = new_tenant(&migrator, "upload").await?;
        let user = new_user(&migrator, "uploader").await?;
        add_membership(&pool, tenant, user, "admin").await?;
        grant_admin(&pool, tenant, user).await?;
        let token = token(&pool, tenant, user).await?;
        Ok(Some(Self {
            lab,
            pool,
            tenant,
            token,
        }))
    }

    /// The server with the lab's tools as they are now.
    fn app(&self) -> Router {
        self.app_with(None)
    }

    fn app_with(&self, rantai_kb: Option<Arc<RantaiKbService>>) -> Router {
        build_router_and_openapi(AppState {
            db: Some(self.pool.clone()),
            storage: ObjectStore::local(self.lab.root.join("store")),
            file_extractor: Arc::new(self.lab.extractor()),
            rantai_kb,
            ..AppState::default()
        })
        .0
    }

    async fn send(
        &self,
        app: &Router,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> TestResult<(StatusCode, Value)> {
        let res = call(app, method, path, &self.token, body).await?;
        let status = res.status();
        let bytes = res.into_body().collect().await?.to_bytes();
        Ok((status, serde_json::from_slice(&bytes).unwrap_or_default()))
    }

    async fn create(&self, app: &Router, path: &str) -> TestResult<Uuid> {
        let body = json!({ "name": "Uploads", "description": "" });
        let (status, made) = self.send(app, Method::POST, path, Some(body)).await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        id(&made)
    }

    async fn upload(
        &self,
        app: &Router,
        path: &str,
        name: &str,
        bytes: &[u8],
    ) -> TestResult<(StatusCode, Value)> {
        let body = json!({ "filename": name, "dataBase64": STANDARD.encode(bytes) });
        self.send(app, Method::POST, path, Some(body)).await
    }

    /// The stored keys of this test, relative to the tenant.
    fn stored(&self) -> TestResult<Vec<String>> {
        let root = self.lab.root.join(format!("store/tenants/{}", self.tenant));
        let (mut dirs, mut keys) = (vec![root.clone()], Vec::new());
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                if entry.path().is_dir() {
                    dirs.push(entry.path());
                } else {
                    keys.push(entry.path().strip_prefix(&root)?.display().to_string());
                }
            }
        }
        keys.sort();
        Ok(keys)
    }
}

fn assert_refused(answer: &(StatusCode, Value), message: &str) -> TestResult {
    assert_eq!(answer.0, StatusCode::BAD_REQUEST, "{}", answer.1);
    assert_eq!(at(&answer.1, "/error/code")?, "invalid_request");
    assert_eq!(at(&answer.1, "/error/errors/0/field")?, "file");
    assert_eq!(at(&answer.1, "/error/errors/0/message")?, message);
    Ok(())
}

/// Replaces every tool by one that is not there.
fn without_tools() -> Tools {
    let gone = PathBuf::from("/nonexistent/tool");
    Tools {
        pdfinfo: gone.clone(),
        pdftotext: gone.clone(),
        pdftoppm: gone.clone(),
        unzip: gone,
    }
}

/// Its name, its bytes, and what is wrong with it.
type Sample = (&'static str, Vec<u8>, Option<&'static str>);

/// One file of each kind. Nothing is wrong with the last two.
fn files() -> TestResult<Vec<Sample>> {
    Ok(vec![
        ("scan.pdf", pdf(&[("", 612, 792)]), Some(NO_TEXT)),
        ("photo.png", PNG.to_vec(), Some(NO_TEXT)),
        ("damaged.docx", damaged_docx()?, Some(NOT_READ)),
        ("digital.pdf", pdf(&[(SENTENCE, 612, 792)]), None),
        ("letter.docx", docx(SENTENCE)?, None),
    ])
}

/// Makes the fake tools answer for `name` as the real ones do.
fn pretend(lab: &mut Lab, name: &str) -> TestResult {
    let (page, archive) = match name {
        "scan.pdf" => ("true", "exit 9"),
        "damaged.docx" => ("exit 1", "exit 9"),
        _ => ("echo", "echo"),
    };
    let say = |body: &str| match body {
        "echo" => format!("echo '{SENTENCE}'"),
        other => other.to_owned(),
    };
    lab.tools.pdftotext = lab.script("pdftotext", &say(page))?;
    lab.tools.unzip = lab.script("unzip", &say(archive))?;
    Ok(())
}

fn labs() -> TestResult<Vec<(Lab, bool)>> {
    let mut labs = vec![(Lab::fake()?, true)];
    labs.extend(Lab::real()?.map(|lab| (lab, false)));
    Ok(labs)
}

#[tokio::test]
async fn a_project_takes_files_up_to_ten_mebibytes() -> TestResult {
    let Some(f) = Fx::new(Lab::fake()?, 4).await? else {
        return Ok(());
    };
    let app = f.app();
    let project = f.create(&app, "/v1/projects").await?;
    // Over a real connection: an early refusal must still reach the client.
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!(
        "http://{}/v1/projects/{project}/files",
        listener.local_addr()?
    );
    let server = app.clone();
    tokio::spawn(async move { axum::serve(listener, server).await });
    let client = reqwest::Client::builder().no_proxy().build()?;
    for (size, status) in [(10 * MIB - 1, 201), (10 * MIB, 201), (10 * MIB + 1, 400)] {
        let body = json!({
            "filename": "log.txt", "dataBase64": STANDARD.encode(vec![b'a'; size])
        });
        let res = client
            .post(&url)
            .bearer_auth(&f.token)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await?;
        assert_eq!(res.status().as_u16(), status, "{size}");
        let answer: Value = serde_json::from_slice(&res.bytes().await?)?;
        if status == 201 {
            assert_eq!(at(&answer, "/sizeBytes")?, &json!(size));
        } else {
            assert_eq!(at(&answer, "/error/errors/0/field")?, "file");
            assert_eq!(at(&answer, "/error/errors/0/code")?, "too_large");
        }
    }
    assert_eq!(f.stored()?.len(), 2);
    let path = format!("/v1/projects/{project}/files");
    let (status, _) = f
        .upload(&app, &path, "log.txt", &vec![b'a'; 11 * MIB])
        .await?;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    Ok(())
}

#[tokio::test]
async fn a_project_refuses_a_file_without_text_and_stores_nothing() -> TestResult {
    for (lab, fake) in labs()? {
        let Some(mut f) = Fx::new(lab, 4).await? else {
            return Ok(());
        };
        let project = f.create(&f.app(), "/v1/projects").await?;
        let path = format!("/v1/projects/{project}/files");
        let mut accepted = 0;
        for (name, bytes, problem) in files()? {
            if fake {
                pretend(&mut f.lab, name)?;
            }
            let answer = f.upload(&f.app(), &path, name, &bytes).await?;
            if name == "photo.png" {
                // Project images are accepted as assets; text-less documents are still refused.
                assert_eq!(answer.0, StatusCode::CREATED, "{name}: {}", answer.1);
                assert_eq!(at(&answer.1, "/status")?, "ready");
                accepted += 1;
            } else {
                match problem {
                    Some(message) => assert_refused(&answer, message)?,
                    None => {
                        assert_eq!(answer.0, StatusCode::CREATED, "{name}: {}", answer.1);
                        assert_eq!(at(&answer.1, "/status")?, "ready");
                        accepted += 1;
                    }
                }
            }
            assert_eq!(f.stored()?.len(), accepted, "{name}");
        }
        f.lab.tools = without_tools();
        for (name, bytes, _) in files()?.iter().skip(3) {
            assert_refused(&f.upload(&f.app(), &path, name, bytes).await?, NOT_READ)?;
        }
        let (_, list) = f.send(&f.app(), Method::GET, &path, None).await?;
        let rows = at(&list, "/data")?.as_array().map(Vec::len);
        assert_eq!(rows, Some(accepted));
        assert_eq!(f.stored()?.len(), accepted);
    }
    Ok(())
}

#[tokio::test]
async fn local_knowledge_marks_a_file_without_text_as_failed() -> TestResult {
    for (lab, fake) in labs()? {
        let Some(mut f) = Fx::new(lab, 4).await? else {
            return Ok(());
        };
        let kb = f.create(&f.app(), "/v1/kb").await?;
        let path = format!("/v1/kb/{kb}/upload");
        let mut cases = files()?;
        cases.extend(
            files()?
                .into_iter()
                .skip(3)
                .map(|(name, bytes, _)| (name, bytes, Some(NOT_READ))),
        );
        for (i, (name, bytes, problem)) in cases.iter().enumerate() {
            if i >= 5 {
                f.lab.tools = without_tools();
            } else if fake {
                pretend(&mut f.lab, name)?;
            }
            let (status, doc) = f.upload(&f.app(), &path, name, bytes).await?;
            assert_eq!(status, StatusCode::CREATED, "{name}: {doc}");
            let (status, error) = match problem {
                Some(message) => ("failed", json!(message)),
                None => ("ready", Value::Null),
            };
            assert_eq!(at(&doc, "/status")?, status, "{name}");
            assert_eq!(at(&doc, "/errorMessage")?, &error, "{name}");
            let detail = format!("/v1/kb/{kb}/documents/{}", id(&doc)?);
            let (_, detail) = f.send(&f.app(), Method::GET, &detail, None).await?;
            let text = at(&detail, "/contentText")?.as_str().unwrap_or_default();
            assert_eq!(text.is_empty(), problem.is_some(), "{name}: {text}");
            assert!(
                problem.is_some() || text.contains(SENTENCE),
                "{name}: {text}"
            );
            if problem.is_some() {
                assert_eq!(at(&doc, "/duplicateOfDocId")?, &Value::Null, "{name}");
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn remote_knowledge_keeps_the_status_of_the_service() -> TestResult {
    let Some(f) = Fx::new(Lab::fake()?, 4).await? else {
        return Ok(());
    };
    let service = Router::new()
        .route(
            "/v1/knowledge-bases",
            axum::routing::post(|| async {
                axum::Json(json!({
                    "knowledgeBase": { "id": Uuid::now_v7(), "name": "Uploads", "description": "" }
                }))
            }),
        )
        .route(
            "/v1/documents",
            axum::routing::post(|| async {
                axum::Json(json!({
                    "id": "doc", "jobId": "job", "status": "queued",
                    "title": "Scan", "knowledgeBaseIds": ["remote"]
                }))
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, service).await });
    let remote = RantaiKbService::with_pinned_origin(&origin, "secret")?;
    let app = f.app_with(Some(Arc::new(remote)));
    let kb = f.create(&app, "/v1/kb").await?;
    let path = format!("/v1/kb/{kb}/upload");
    let (status, doc) = f.upload(&app, &path, "photo.png", PNG).await?;
    assert_eq!(status, StatusCode::CREATED, "{doc}");
    assert_eq!(at(&doc, "/status")?, "indexing");
    assert_eq!(at(&doc, "/errorMessage")?, &Value::Null);
    let mut tx = f.pool.begin_tenant(f.tenant, None).await?;
    let text: String = sqlx::query_scalar("SELECT content_text FROM kb_documents WHERE id = $1")
        .bind(id(&doc)?)
        .fetch_one(tx.conn())
        .await?;
    assert_eq!(text, "");
    Ok(())
}

#[tokio::test]
async fn a_chat_needs_text_or_pictures() -> TestResult {
    for (lab, fake) in labs()? {
        let Some(mut f) = Fx::new(lab, 4).await? else {
            return Ok(());
        };
        let mut accepted = 0;
        for (name, bytes, _) in files()? {
            if fake {
                pretend(&mut f.lab, name)?;
            }
            let before = f.stored()?.len();
            let answer = f.upload(&f.app(), "/v1/files", name, &bytes).await?;
            if name == "damaged.docx" {
                assert_refused(&answer, NOT_READ)?;
                assert_eq!(f.stored()?.len(), before);
                continue;
            }
            assert_eq!(answer.0, StatusCode::CREATED, "{name}: {}", answer.1);
            let pages = i32::from(name == "scan.pdf");
            assert_eq!(at(&answer.1, "/visualPageCount")?, &json!(pages), "{name}");
            accepted += 1 + usize::from(name == "scan.pdf");
            assert_eq!(f.stored()?.len(), accepted, "{name}");
        }
        // An empty document is not a damaged one.
        if fake {
            f.lab.tools.unzip = f.lab.script("unzip", "true")?;
        }
        let (status, _) = f
            .upload(&f.app(), "/v1/files", "empty.docx", &docx("")?)
            .await?;
        assert_eq!(status, StatusCode::CREATED);
        accepted += 1;

        // Read, but neither text nor a picture came out of it.
        let tools = f.lab.tools.clone();
        f.lab.tools.pdftoppm = without_tools().pdftoppm;
        if fake {
            pretend(&mut f.lab, "scan.pdf")?;
        }
        let scan = pdf(&[("", 612, 792)]);
        let answer = f.upload(&f.app(), "/v1/files", "scan.pdf", &scan).await?;
        assert_refused(&answer, NOT_READ)?;
        f.lab.tools = without_tools();
        for (name, bytes, _) in files()?.iter().skip(3) {
            let answer = f.upload(&f.app(), "/v1/files", name, bytes).await?;
            assert_refused(&answer, NOT_READ)?;
        }
        // A picture needs no tool.
        let (status, _) = f.upload(&f.app(), "/v1/files", "photo.png", PNG).await?;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(f.stored()?.len(), accepted + 1);
        f.lab.tools = tools;
    }
    Ok(())
}

#[tokio::test]
async fn a_pdf_named_like_a_page_image_keeps_its_bytes() -> TestResult {
    for (lab, fake) in labs()? {
        let Some(mut f) = Fx::new(lab, 4).await? else {
            return Ok(());
        };
        if fake {
            pretend(&mut f.lab, "scan.pdf")?;
        }
        let app = f.app();
        let scan = pdf(&[("", 612, 792)]);
        for name in ["page-1.jpg", "1.jpg", "pages"] {
            let (status, file) = f.upload(&app, "/v1/files", name, &scan).await?;
            assert_eq!(status, StatusCode::CREATED, "{name}: {file}");
            let file = id(&file)?;
            let path = format!("/v1/files/{file}/content");
            let res = call(&app, Method::GET, &path, &f.token, None).await?;
            assert_eq!(res.status(), StatusCode::OK);
            let bytes = res.into_body().collect().await?.to_bytes();
            assert!(bytes == scan, "{name} was replaced");

            let mut tx = f.pool.begin_tenant(f.tenant, None).await?;
            let (original, pages): (String, sqlx::types::Json<Vec<String>>) = sqlx::query_as(
                "SELECT object_key, visual_page_keys FROM chat_attachments WHERE id = $1",
            )
            .bind(file)
            .fetch_one(tx.conn())
            .await?;
            tx.commit().await?;
            let prefix = format!("tenants/{}/files/{file}", f.tenant);
            assert_eq!(pages.0, [format!("{prefix}/pages/1.jpg")]);
            assert!(!pages.0.contains(&original), "{original}");

            // Deleting the file deletes both.
            let path = format!("/v1/files/{file}");
            let (status, _) = f.send(&app, Method::DELETE, &path, None).await?;
            assert_eq!(status, StatusCode::NO_CONTENT);
            assert_eq!(f.stored()?, Vec::<String>::new(), "{name}");
        }
    }
    Ok(())
}

/// With one database connection, any request during an extraction that holds a transaction would
/// wait for it. The project is deleted meanwhile, so the upload also ends after its object is stored.
#[tokio::test]
async fn no_transaction_is_open_while_a_file_is_read() -> TestResult {
    let mut lab = Lab::fake()?;
    lab.tools.unzip = lab.script(
        "unzip",
        &format!("while [ ! -e \"$dir/go\" ]; do sleep 0.02; done; echo '{SENTENCE}'"),
    )?;
    let Some(f) = Fx::new(lab, 1).await? else {
        return Ok(());
    };
    let app = f.app();
    let project = f.create(&app, "/v1/projects").await?;
    let path = format!("/v1/projects/{project}/files");
    let bytes = docx(SENTENCE)?;
    let meanwhile = async {
        eventually("the tool runs", || f.lab.runs("unzip").len() == 1).await?;
        let path = format!("/v1/projects/{project}");
        let (status, _) = f.send(&app, Method::DELETE, &path, None).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        std::fs::write(f.lab.root.join("go"), "")?;
        TestResult::Ok(())
    };
    let (uploaded, done) = tokio::join!(f.upload(&app, &path, "a.docx", &bytes), meanwhile);
    done?;
    assert_eq!(uploaded?.0, StatusCode::NOT_FOUND);
    assert_eq!(f.stored()?, Vec::<String>::new());
    Ok(())
}

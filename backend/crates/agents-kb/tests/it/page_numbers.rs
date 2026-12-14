//! The service counts pages from 0 and everything on our side from 1. The stub answers as the real
//! service does: with the numbers it was asked for, and with page 0 as the first page.

use std::collections::HashMap;

use agents_kb::{
    ContentSelector, RantaiKbService, RemotePageRangeDto, RemoteSearchRequest, RemoteSearchResponse,
};
use axum::extract::Query;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::BoxError;

async fn content(Query(asked): Query<HashMap<String, i32>>) -> Json<Value> {
    Json(json!({
        "text": "Bab 3",
        "range": {
            "chunkStart": 0, "chunkEnd": 0,
            "pageStart": asked.get("pageStart").copied().unwrap_or(0),
            "pageEnd": asked.get("pageEnd").copied().unwrap_or(0)
        }
    }))
}

async fn structure() -> Json<Value> {
    Json(json!({
        "sections": [
            { "id": "s1", "title": "Bab 1", "pageStart": 0, "pageEnd": 1 },
            { "id": "s2", "title": "No page" }
        ],
        "figures": [{ "key": "f", "page": 2 }],
        "pages": [{ "number": 0, "hasTextLayer": true }, { "number": 1 }, "odd"]
    }))
}

async fn search(Json(asked): Json<Value>) -> Json<Value> {
    let first = asked.pointer("/pageRange/start").cloned();
    Json(json!({
        "chunks": [
            { "documentId": "d", "page": first.unwrap_or(json!(0)) },
            { "documentId": "d" }
        ]
    }))
}

async fn service() -> Result<RantaiKbService, BoxError> {
    let app = Router::new()
        .route("/v1/documents/{id}/structure", get(structure))
        .route("/v1/documents/{id}/content", get(content))
        .route("/v1/search", post(search));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(RantaiKbService::with_pinned_origin(origin, "key")?)
}

fn pages(found: &RemoteSearchResponse) -> Vec<Option<i32>> {
    found.chunks.iter().map(|chunk| chunk.page).collect()
}

#[tokio::test]
async fn the_outline_counts_pages_from_one() -> Result<(), BoxError> {
    let outline = service().await?.get_document_structure("d", &[]).await?;
    let sections: Vec<_> = outline
        .sections
        .iter()
        .map(|section| (section.page_start, section.page_end))
        .collect();
    assert_eq!(sections, [(Some(1), Some(2)), (None, None)]);
    assert_eq!(outline.figures.first().and_then(|f| f.page), Some(3));
    assert_eq!(
        outline.pages,
        [
            json!({ "number": 1, "hasTextLayer": true }),
            json!({ "number": 2 }),
            json!("odd")
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_page_asked_for_is_the_page_read() -> Result<(), BoxError> {
    let service = service().await?;
    let read = async |selector: ContentSelector| {
        let read = service
            .get_document_content("d", &selector, None, &[])
            .await?;
        let range = read.range.ok_or("no range")?;
        Ok::<_, BoxError>((range.page_start, range.page_end))
    };
    // What went out and what came back are the same page only if both were changed.
    let asked = ContentSelector::PageRange { start: 2, end: 3 };
    assert_eq!(read(asked).await?, (Some(2), Some(3)));
    // The first page without asking for one, so that the way back is checked by itself.
    assert_eq!(read(ContentSelector::Whole).await?, (Some(1), Some(1)));
    Ok(())
}

#[tokio::test]
async fn a_search_names_the_page_its_words_are_on() -> Result<(), BoxError> {
    let service = service().await?;
    let mut request = RemoteSearchRequest::default();
    let found = service.search(&request, &[]).await?;
    assert_eq!(pages(&found), [Some(1), None]);
    request.page_range = Some(RemotePageRangeDto { start: 3, end: 3 });
    let found = service.search(&request, &[]).await?;
    assert_eq!(pages(&found), [Some(3), None]);
    Ok(())
}

//! `rantai-kb` counts pages from 0. Everything on our side counts from 1, as a PDF viewer and the
//! local reader do, so numbers are changed here, where they cross, and nowhere else.

use serde_json::json;

use crate::types::{
    RemoteContentResponse, RemotePageRangeDto, RemoteSearchRequest, RemoteSearchResponse,
    RemoteStructureResponse,
};

/// Our page 0 becomes -1, which the service refuses as we would.
pub(crate) fn to_service(page: i32) -> i32 {
    page.saturating_sub(1)
}

fn from_service(page: &mut Option<i32>) {
    if let Some(page) = page {
        *page = page.saturating_add(1);
    }
}

pub(crate) fn search_to_service(request: &RemoteSearchRequest) -> RemoteSearchRequest {
    let mut request = request.clone();
    if let Some(RemotePageRangeDto { start, end }) = &mut request.page_range {
        *start = to_service(*start);
        *end = to_service(*end);
    }
    request
}

pub(crate) fn search(mut response: RemoteSearchResponse) -> RemoteSearchResponse {
    for chunk in &mut response.chunks {
        from_service(&mut chunk.page);
    }
    response
}

pub(crate) fn structure(mut response: RemoteStructureResponse) -> RemoteStructureResponse {
    for section in &mut response.sections {
        from_service(&mut section.page_start);
        from_service(&mut section.page_end);
    }
    for figure in &mut response.figures {
        from_service(&mut figure.page);
    }
    for page in &mut response.pages {
        if let Some(number) = page.get_mut("number")
            && let Some(zero_based) = number.as_i64()
        {
            *number = json!(zero_based.saturating_add(1));
        }
    }
    response
}

pub(crate) fn content(mut response: RemoteContentResponse) -> RemoteContentResponse {
    if let Some(range) = &mut response.range {
        from_service(&mut range.page_start);
        from_service(&mut range.page_end);
    }
    response
}

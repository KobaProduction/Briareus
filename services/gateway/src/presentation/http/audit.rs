//! Gateway-owned audit read endpoints; they never call Control Panel API.
use super::AppState;
use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::collections::BTreeMap;

pub(super) fn query<B>(
    request: &Request<B>,
    allowed: &[&str],
) -> Result<BTreeMap<String, String>, StatusCode> {
    let mut values = BTreeMap::new();
    let raw = request.uri().query().unwrap_or_default();
    for (name, value) in url::form_urlencoded::parse(raw.as_bytes()) {
        if !allowed.contains(&name.as_ref())
            || values.insert(name.to_string(), value.to_string()).is_some()
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    Ok(values)
}

fn bounded(
    value: Option<&String>,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, StatusCode> {
    value.map_or(Ok(default), |raw| {
        raw.parse::<usize>()
            .ok()
            .filter(|v| (min..=max).contains(v))
            .ok_or(StatusCode::BAD_REQUEST)
    })
}

fn nonnegative(value: Option<&String>, default: u64) -> Result<u64, StatusCode> {
    value.map_or(Ok(default), |raw| {
        raw.parse().map_err(|_| StatusCode::BAD_REQUEST)
    })
}

pub(super) fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

struct RecentPage {
    limit: usize,
    before: Option<u64>,
    after: Option<u64>,
}

impl RecentPage {
    fn parse<B>(request: &Request<B>) -> Result<Self, StatusCode> {
        let values = query(request, &["limit", "before", "after"])?;
        let limit = bounded(values.get("limit"), 100, 1, 100)?;
        let before = values
            .get("before")
            .map(|raw| nonnegative(Some(raw), 0))
            .transpose()?;
        let after = values
            .get("after")
            .map(|raw| nonnegative(Some(raw), 0))
            .transpose()?;
        if after.is_some() && before.is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(Self {
            limit,
            before,
            after,
        })
    }
}

struct AuditPage {
    cursor: u64,
    limit: usize,
}

impl AuditPage {
    fn parse<B>(request: &Request<B>) -> Result<Self, StatusCode> {
        let values = query(request, &["cursor", "max_bytes"])?;
        Ok(Self {
            cursor: nonnegative(values.get("cursor"), 0)?,
            limit: bounded(values.get("max_bytes"), 16384, 2048, 65536)?,
        })
    }
}

async fn recent(state: &AppState, request: &Request<()>) -> Response {
    let page = match RecentPage::parse(request) {
        Ok(page) => page,
        Err(status) => return status.into_response(),
    };
    if let Some(after) = page.after
        && state.mcp.wait_for_audit(after).await.is_err()
    {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    no_store(
        match state.mcp.audit_recent(page.before, page.limit).await {
            Ok(value) => axum::Json(value).into_response(),
            Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        },
    )
}

async fn events(state: &AppState, request: &Request<()>) -> Response {
    let page = match AuditPage::parse(request) {
        Ok(page) => page,
        Err(status) => return status.into_response(),
    };
    no_store(match state.mcp.audit_page(page.cursor, page.limit).await {
        Ok(value) => axum::Json(value).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    })
}

const SEARCH: &str = "/internal/audit/v1/search";
const METRICS: &str = "/internal/audit/v1/metrics";
const RECENT: &str = "/internal/audit/v1/recent";
const EVENTS: &str = "/internal/audit/v1/events";

pub(super) fn handles(path: &str) -> bool {
    matches!(path, SEARCH | METRICS | RECENT | EVENTS)
}

fn period(request: &Request<()>) -> Option<u32> {
    let params = query(request, &["days"]).ok()?;
    params
        .get("days")?
        .parse()
        .ok()
        .filter(|d| matches!(d, 1 | 7 | 30))
}

fn filters(request: &Request<()>) -> Option<crate::presentation::mcp::Search> {
    use crate::presentation::mcp::Search;
    Search::parse(query(request, Search::KEYS).ok()?).ok()
}

async fn history(state: &AppState, request: &Request<()>) -> Response {
    let result = if request.uri().path() == METRICS {
        let Some(days) = period(request) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        state.mcp.call_metrics(days).await
    } else {
        let Some(search) = filters(request) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        state.mcp.search_calls(search).await
    };
    no_store(match result {
        Ok(value) => axum::Json(value).into_response(),
        Err(()) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    })
}

pub(super) async fn route(state: &AppState, request: Request<Body>) -> Response {
    // Audit reads only headers, path and query; drop any request body before awaits.
    let request = request.map(|_| ());
    let Some(identity) = state.identity.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(rejected) = identity.admission_error(request.headers()) {
        return rejected;
    }
    if request.method() != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    match request.uri().path() {
        SEARCH | METRICS => history(state, &request).await,
        RECENT => recent(state, &request).await,
        EVENTS => events(state, &request).await,
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_whitelists_metadata_and_ranges() {
        for args in [
            "account=test",
            "sql=1",
            "tool=a&tool=b",
            "max=NaN",
            "from=8&to=7",
            "min=-1",
            "min=3&max=2",
            "status=wrong",
        ] {
            let req = Request::builder()
                .uri(format!("/internal/audit/v1/search?{args}"))
                .body(())
                .unwrap();
            assert!(filters(&req).is_none());
        }
    }

    #[test]
    fn audit_query_rejects_duplicate_and_unknown_keys() {
        for raw in [
            "/internal/audit/v1/recent?limit=1&limit=2",
            "/internal/audit/v1/recent?cursor=1",
        ] {
            let request = Request::builder().uri(raw).body(Body::empty()).unwrap();
            assert_eq!(
                query(&request, &["limit"]).unwrap_err(),
                StatusCode::BAD_REQUEST
            );
        }
    }

    #[test]
    fn audit_query_keeps_valid_cursor_and_limit() {
        let request = Request::builder()
            .uri("/internal/audit/v1/events?cursor=12&max_bytes=2048")
            .body(Body::empty())
            .unwrap();
        let values = query(&request, &["cursor", "max_bytes"]).unwrap();
        assert_eq!(nonnegative(values.get("cursor"), 0).unwrap(), 12);
        assert_eq!(
            bounded(values.get("max_bytes"), 16384, 2048, 65536).unwrap(),
            2048
        );
    }
}

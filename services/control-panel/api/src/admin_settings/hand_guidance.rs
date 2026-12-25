//! Explicit owner-admin guidance contract, not a generic MCP mutation proxy.
//! Targets are restricted to the canonical service catalog and current discovery.
use crate::{
    admin::{AdminState, ApiError, Input},
    identity::Principal,
};
use axum::{
    Json,
    extract::{Extension, Path, Query, State},
};
use briareus_guidance::{
    instructions::{OWNER_HEADER, Profile, Selection, Snapshot, UserUpdate, valid},
    owner_key,
};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;

async fn request(
    state: &AdminState,
    principal: &Principal,
    hand: &str,
    selection: &Selection,
    method: Method,
) -> Result<RequestBuilder, ApiError> {
    let origin = state
        .hands
        .guidance_origin(hand)
        .await
        .ok_or_else(ApiError::unavailable)?;
    let mut url = reqwest::Url::parse(&origin)
        .and_then(|origin| origin.join(&format!("/internal/{hand}/v1/guidance")))
        .map_err(|_| ApiError::unavailable())?;
    if let Some(tool) = &selection.tool {
        url.query_pairs_mut().append_pair("tool", tool);
    }
    if let Some(operation) = &selection.operation {
        url.query_pairs_mut().append_pair("operation", operation);
    }
    Ok(super::analysis_vocabulary::client(&state.core.token)?
        .request(method, url)
        .header(OWNER_HEADER, owner_key(&principal.subject)))
}

async fn send<T: DeserializeOwned>(request: RequestBuilder) -> Result<Json<T>, ApiError> {
    let response = request.send().await.map_err(|_| ApiError::unavailable())?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
            return Err(ApiError::validation(
                "Invalid guidance selection or entries",
            ));
        }
        _ => return Err(ApiError::unavailable()),
    }
    let body = bounded_body(response).await?;
    serde_json::from_slice(&body)
        .map(Json)
        .map_err(|_| ApiError::unavailable())
}

async fn bounded_body(mut response: reqwest::Response) -> Result<Vec<u8>, ApiError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ApiError::unavailable())?
    {
        if chunk.len() > 256 * 1024usize.saturating_sub(body.len()) {
            return Err(ApiError::unavailable());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(super) async fn read(
    State(state): State<AdminState>,
    Extension(principal): Extension<Principal>,
    Path(hand): Path<String>,
    Query(selection): Query<Selection>,
) -> Result<Json<Profile>, ApiError> {
    send(request(&state, &principal, &hand, &selection, Method::GET).await?).await
}

pub(super) async fn update(
    State(state): State<AdminState>,
    Extension(principal): Extension<Principal>,
    Path(hand): Path<String>,
    Query(selection): Query<Selection>,
    Input(payload): Input<UserUpdate>,
) -> Result<Json<Snapshot>, ApiError> {
    if !valid(&payload.entries) {
        return Err(ApiError::validation("Invalid guidance entries"));
    }
    send(
        request(&state, &principal, &hand, &selection, Method::PUT)
            .await?
            .json(&payload),
    )
    .await
}

//! Browser sessions only. Forward the verified subject's opaque key, never
//! an account, identity or developer text chosen by the browser.
use super::analysis_vocabulary::{ORIGIN, client};
use crate::{
    admin::{AdminState, ApiError, Input},
    identity::Principal,
};
use axum::{
    Json,
    extract::{Extension, Query, State},
};
use briareus_guidance::{
    instructions::{ADMIN_PATH, OWNER_HEADER, Profile, Selection, Snapshot, UserUpdate, valid},
    owner_key,
};
use reqwest::{RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;

fn request(
    state: &AdminState,
    principal: &Principal,
    selection: &Selection,
    method: reqwest::Method,
) -> Result<RequestBuilder, ApiError> {
    let mut url = reqwest::Url::parse(ORIGIN)
        .and_then(|u| u.join(ADMIN_PATH))
        .map_err(|_| ApiError::unavailable())?;
    if let Some(tool) = selection.tool.as_deref() {
        url.query_pairs_mut().append_pair("tool", tool);
    }
    if let Some(op) = selection.operation.as_deref() {
        url.query_pairs_mut().append_pair("operation", op);
    }
    Ok(client(&state.core.token)?
        .request(method, url)
        .header(OWNER_HEADER, owner_key(&principal.subject)))
}

async fn send<T: DeserializeOwned>(request: RequestBuilder) -> Result<Json<T>, ApiError> {
    let mut response = request.send().await.map_err(|_| ApiError::unavailable())?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::CONFLICT => {
            return Err(ApiError::conflict(
                "Personal guidance changed. Reload before saving.",
            ));
        }
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
            return Err(ApiError::validation(
                "Invalid guidance selection or entries",
            ));
        }
        _ => return Err(ApiError::unavailable()),
    }
    let mut body = Vec::new();
    while let Some(bytes) = response
        .chunk()
        .await
        .map_err(|_| ApiError::unavailable())?
    {
        if body.len() + bytes.len() > 256 * 1024 {
            return Err(ApiError::unavailable());
        }
        body.extend_from_slice(&bytes);
    }
    serde_json::from_slice(&body)
        .map(Json)
        .map_err(|_| ApiError::unavailable())
}

pub(super) async fn read(
    State(state): State<AdminState>,
    Extension(principal): Extension<Principal>,
    Query(selection): Query<Selection>,
) -> Result<Json<Profile>, ApiError> {
    send(request(
        &state,
        &principal,
        &selection,
        reqwest::Method::GET,
    )?)
    .await
}

pub(super) async fn update(
    State(state): State<AdminState>,
    Extension(principal): Extension<Principal>,
    Query(selection): Query<Selection>,
    Input(input): Input<UserUpdate>,
) -> Result<Json<Snapshot>, ApiError> {
    if input.expected_revision < 0 || !valid(&input.entries) {
        return Err(ApiError::validation("Invalid personal guidance"));
    }
    send(request(&state, &principal, &selection, reqwest::Method::PUT)?.json(&input)).await
}

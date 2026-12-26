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
    instructions::{LimitSettings, OWNER_HEADER, Profile, Selection, Snapshot, UserUpdate, valid},
    owner_key,
};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;

fn append_guidance_selection(url: &mut reqwest::Url, selection: &Selection) {
    if let Some(tool) = &selection.tool {
        url.query_pairs_mut().append_pair("tool", tool);
    }
    if let Some(operation) = &selection.operation {
        url.query_pairs_mut().append_pair("operation", operation);
    }
}

async fn guidance_url(
    state: &AdminState,
    hand: &str,
    selection: &Selection,
    base: bool,
) -> Result<reqwest::Url, ApiError> {
    let origin = state
        .hands
        .guidance_origin(hand)
        .await
        .ok_or_else(ApiError::unavailable)?;
    let mut url = reqwest::Url::parse(&origin)
        .and_then(|origin| {
            origin.join(&format!(
                "/internal/{hand}/v1/guidance{}",
                if base { "/base" } else { "" }
            ))
        })
        .map_err(|_| ApiError::unavailable())?;
    append_guidance_selection(&mut url, selection);
    Ok(url)
}

async fn request(
    state: &AdminState,
    principal: &Principal,
    hand: &str,
    selection: &Selection,
    mode: (Method, bool),
) -> Result<RequestBuilder, ApiError> {
    let url = guidance_url(state, hand, selection, mode.1).await?;
    Ok(super::analysis_vocabulary::client(&state.core.token)?
        .request(mode.0, url)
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
        if chunk.len() > (8 * 1024 * 1024usize).saturating_sub(body.len()) {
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
    send(request(&state, &principal, &hand, &selection, (Method::GET, false)).await?).await
}

pub(super) async fn read_tools(
    State(state): State<AdminState>,
    Extension(principal): Extension<Principal>,
    Path(hand): Path<String>,
) -> Result<Json<briareus_guidance::instructions::ToolGuidanceTable>, ApiError> {
    let selection = Selection {
        tool: None,
        operation: None,
    };
    let mut url = guidance_url(&state, &hand, &selection, false).await?;
    url.set_path(&format!("/internal/{hand}/v1/guidance/tools"));
    send(
        super::analysis_vocabulary::client(&state.core.token)?
            .get(url)
            .header(OWNER_HEADER, owner_key(&principal.subject)),
    )
    .await
}

pub(super) async fn delete_retired(
    State(state): State<AdminState>,
    Extension(principal): Extension<Principal>,
    Path(hand): Path<String>,
    Query(selection): Query<briareus_guidance::instructions::RetiredSelection>,
) -> Result<Json<Snapshot>, ApiError> {
    let root = Selection {
        tool: None,
        operation: None,
    };
    let mut url = guidance_url(&state, &hand, &root, false).await?;
    url.set_path(&format!("/internal/{hand}/v1/guidance/tools"));
    url.query_pairs_mut()
        .append_pair("target", &selection.target)
        .append_pair("base", if selection.base { "true" } else { "false" });
    send(
        super::analysis_vocabulary::client(&state.core.token)?
            .delete(url)
            .header(OWNER_HEADER, owner_key(&principal.subject)),
    )
    .await
}

async fn settings_request(
    state: &AdminState,
    principal: &Principal,
    hand: &str,
    method: Method,
    selection: &Selection,
) -> Result<RequestBuilder, ApiError> {
    let mut url = guidance_url(
        state,
        hand,
        &Selection {
            tool: None,
            operation: None,
        },
        false,
    )
    .await?;
    url.set_path(&format!("/internal/{hand}/v1/guidance/settings"));
    append_guidance_selection(&mut url, selection);
    Ok(super::analysis_vocabulary::client(&state.core.token)?
        .request(method, url)
        .header(OWNER_HEADER, owner_key(&principal.subject)))
}

pub(super) async fn read_settings(
    State(state): State<AdminState>,
    Extension(principal): Extension<Principal>,
    Path(hand): Path<String>,
    Query(selection): Query<Selection>,
) -> Result<Json<LimitSettings>, ApiError> {
    send(settings_request(&state, &principal, &hand, Method::GET, &selection).await?).await
}

pub(super) async fn update_settings(
    State(state): State<AdminState>,
    Extension(principal): Extension<Principal>,
    Path(hand): Path<String>,
    Query(selection): Query<Selection>,
    Input(payload): Input<LimitSettings>,
) -> Result<Json<LimitSettings>, ApiError> {
    if !(1..=1_000_000).contains(&payload.max_chars) {
        return Err(ApiError::validation("Invalid character limit"));
    }
    send(
        settings_request(&state, &principal, &hand, Method::PUT, &selection)
            .await?
            .json(&payload),
    )
    .await
}

async fn default_limit_request(
    state: &AdminState,
    principal: &Principal,
    hand: &str,
    method: Method,
) -> Result<RequestBuilder, ApiError> {
    let selection = Selection {
        tool: None,
        operation: None,
    };
    let mut url = guidance_url(state, hand, &selection, false).await?;
    url.set_path(&format!("/internal/{hand}/v1/guidance/settings/default"));
    Ok(super::analysis_vocabulary::client(&state.core.token)?
        .request(method, url)
        .header(OWNER_HEADER, owner_key(&principal.subject)))
}

pub(super) async fn read_default_limit(
    State(state): State<AdminState>,
    Extension(principal): Extension<Principal>,
    Path(hand): Path<String>,
) -> Result<Json<LimitSettings>, ApiError> {
    send(default_limit_request(&state, &principal, &hand, Method::GET).await?).await
}

pub(super) async fn update_default_limit(
    State(state): State<AdminState>,
    Extension(principal): Extension<Principal>,
    Path(hand): Path<String>,
    Input(payload): Input<LimitSettings>,
) -> Result<Json<LimitSettings>, ApiError> {
    if !(1..=1_000_000).contains(&payload.max_chars) {
        return Err(ApiError::validation("Invalid default guidance limit"));
    }
    send(
        default_limit_request(&state, &principal, &hand, Method::PUT)
            .await?
            .json(&payload),
    )
    .await
}

pub(super) async fn update_base(
    State(state): State<AdminState>,
    Extension(principal): Extension<Principal>,
    Path(hand): Path<String>,
    Query(selection): Query<Selection>,
    Input(payload): Input<UserUpdate>,
) -> Result<Json<Snapshot>, ApiError> {
    if !valid(&payload.entries) {
        return Err(ApiError::validation("Invalid base entries"));
    }
    send(
        request(&state, &principal, &hand, &selection, (Method::PUT, true))
            .await?
            .json(&payload),
    )
    .await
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
        request(&state, &principal, &hand, &selection, (Method::PUT, false))
            .await?
            .json(&payload),
    )
    .await
}

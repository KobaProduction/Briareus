//! Administration is a separate, authenticated HTTP surface. MCP only reads.
use super::{Actor, Guidance};
use crate::{
    backend::Backend,
    catalog::Catalog,
    mcp::{GUIDE, INSTRUCTIONS},
    settings,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, StatusCode},
    middleware,
    routing::get,
};
use briareus_guidance::instructions::{
    Developer, OWNER_HEADER, Profile, Selection, Snapshot, UserUpdate, valid,
};
use zeroize::Zeroizing;

#[derive(Clone)]
struct Admin {
    guidance: Guidance,
    backend: Backend,
}

impl Guidance {
    pub(crate) fn router(&self, backend: Backend, token: &str) -> Router {
        assert!(!token.is_empty());
        let expected = Zeroizing::new(format!("Bearer {token}"));
        Router::new()
            .route("/internal/analysis-g/v1/guidance", get(read).put(update))
            .layer(DefaultBodyLimit::max(32 * 1024))
            .layer(middleware::from_fn_with_state(
                expected,
                settings::authorize,
            ))
            .with_state(Admin {
                guidance: self.clone(),
                backend,
            })
    }
}

fn owner(headers: &HeaderMap) -> Result<Actor, StatusCode> {
    let mut values = headers.get_all(OWNER_HEADER).iter();
    let key = values
        .next()
        .and_then(|v| v.to_str().ok())
        .filter(|v| {
            v.len() == 64
                && v.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if values.next().is_some() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(Actor { key: key.into() })
}

async fn selected(app: &Admin, selection: &Selection) -> Result<(Catalog, String), StatusCode> {
    let catalog = app
        .backend
        .catalog()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let target = catalog
        .guidance_targets(selection.tool.as_deref(), selection.operation.as_deref())
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?
        .pop()
        .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    Ok((catalog, target))
}

fn guidance_description(
    catalog: &Catalog,
    selection: &Selection,
) -> Result<Option<String>, StatusCode> {
    let description = match selection.tool.as_deref() {
        None => None,
        Some(tool) => {
            let detail = catalog
                .help_for(tool, selection.operation.as_deref())
                .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
            detail["description"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| {
                    catalog
                        .get(tool)
                        .and_then(|entry| entry.tool.description.as_deref().map(str::to_owned))
                })
        }
    };
    Ok(description)
}

async fn read(
    State(app): State<Admin>,
    headers: HeaderMap,
    Query(selection): Query<Selection>,
) -> Result<Json<Profile>, StatusCode> {
    let actor = owner(&headers)?;
    let (catalog, target) = selected(&app, &selection).await?;
    let description = guidance_description(&catalog, &selection)?;
    let mut rows = app
        .guidance
        .repository
        .read(&actor, std::slice::from_ref(&target))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(Profile {
        developer: Developer {
            instructions: INSTRUCTIONS.into(),
            guide: GUIDE.markdown.into(),
            description,
        },
        user: rows.remove(&target).unwrap_or_default(),
        tools: catalog.guidance_tools(),
    }))
}

async fn update(
    State(app): State<Admin>,
    headers: HeaderMap,
    Query(selection): Query<Selection>,
    Json(input): Json<UserUpdate>,
) -> Result<Json<Snapshot>, StatusCode> {
    let actor = owner(&headers)?;
    if !valid(&input.entries) {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let (_, target) = selected(&app, &selection).await?;
    app.guidance
        .repository
        .replace(&actor, &target, input.entries.clone())
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(Snapshot {
        entries: input.entries,
    }))
}

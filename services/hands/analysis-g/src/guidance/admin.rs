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
use briareus_guidance::{
    budget,
    instructions::{
        Developer, Item, Kind, LimitSettings, OWNER_HEADER, Profile, Selection, Snapshot,
        UserUpdate, valid,
    },
};
use zeroize::Zeroizing;

#[derive(Clone)]
struct Admin {
    guidance: Guidance,
    backend: Backend,
}

fn guidance_routes() -> Router<Admin> {
    Router::new()
        .route("/internal/analysis-g/v1/guidance", get(read).put(update))
        .route(
            "/internal/analysis-g/v1/guidance/base",
            axum::routing::put(update_base),
        )
        .route(
            "/internal/analysis-g/v1/guidance/settings",
            get(read_settings).put(update_settings),
        )
}

fn live_catalog(backend: Backend) -> briareus_guidance::admin::CatalogProvider {
    std::sync::Arc::new(move || {
        let backend = backend.clone();
        Box::pin(async move {
            let catalog = backend
                .catalog()
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            Ok(catalog.guidance_tools())
        })
    })
}
impl Guidance {
    pub(crate) fn router(&self, backend: Backend, token: &str) -> Router {
        assert!(!token.is_empty());
        if let Some(repository) = self.repository.shared() {
            return briareus_guidance::admin::GuidanceAdmin {
                repository,
                service_token: token.into(),
                developer_instructions: INSTRUCTIONS.into(),
                developer_guide: GUIDE.markdown.into(),
                tools: Vec::new().into(),
                catalog: Some(live_catalog(backend)),
            }
            .router("/internal/analysis-g/v1/guidance");
        }
        self.fixture_router(backend, token)
    }

    fn fixture_router(&self, backend: Backend, token: &str) -> Router {
        let expected = Zeroizing::new(format!("Bearer {token}"));
        guidance_routes()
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

async fn usage_for(app: &Admin, owner: &str, base: bool) -> Result<usize, StatusCode> {
    Ok(*app
        .guidance
        .repository
        .usage(base)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .get(owner)
        .unwrap_or(&0))
}

async fn read_profiles(
    app: &Admin,
    actor: &Actor,
    target: &str,
) -> Result<(std::collections::BTreeMap<String, Snapshot>, Snapshot), StatusCode> {
    let rows = app
        .guidance
        .repository
        .read(actor, &[target.to_string()])
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let base = base(app, target).await?;
    Ok((rows, base))
}

async fn read_limit(app: &Admin) -> Result<usize, StatusCode> {
    app.guidance
        .repository
        .limit()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

async fn read(
    State(app): State<Admin>,
    headers: HeaderMap,
    Query(selection): Query<Selection>,
) -> Result<Json<Profile>, StatusCode> {
    let actor = owner(&headers)?;
    let (catalog, target) = selected(&app, &selection).await?;
    let description = guidance_description(&catalog, &selection)?;
    let (mut rows, base) = read_profiles(&app, &actor, &target).await?;
    Ok(Json(Profile {
        base,
        max_chars: read_limit(&app).await?,
        base_used: usage_for(&app, "__base__", true).await?,
        user_used: usage_for(&app, &actor.key, false).await?,
        developer: Developer {
            instructions: INSTRUCTIONS.into(),
            guide: GUIDE.markdown.into(),
            description,
        },
        user: rows.remove(&target).unwrap_or_default(),
        tools: catalog.guidance_tools(),
    }))
}

async fn previous_usage(app: &Admin, owner: &str, target: &str) -> Result<usize, StatusCode> {
    let previous = app
        .guidance
        .repository
        .read(&Actor { key: owner.into() }, &[target.to_string()])
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(previous
        .get(target)
        .map(|row| budget::used(&row.entries))
        .unwrap_or(0))
}

async fn highest_user_usage(app: &Admin, owner: &str) -> Result<usize, StatusCode> {
    let users = app
        .guidance
        .repository
        .usage(false)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(if owner == "__base__" {
        users.values().copied().max().unwrap_or(0)
    } else {
        users.get(owner).copied().unwrap_or(0)
    })
}

async fn usage_before(
    app: &Admin,
    owner: &str,
    target: &str,
) -> Result<(usize, usize, usize), StatusCode> {
    let base = app
        .guidance
        .repository
        .usage(true)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let user_used = highest_user_usage(app, owner).await?;
    let before = previous_usage(app, owner, target).await?;
    Ok((
        base.get("__base__").copied().unwrap_or(0),
        user_used,
        before,
    ))
}

async fn fits_update(
    app: &Admin,
    owner: &str,
    target: &str,
    entries: &[briareus_guidance::instructions::Item],
) -> Result<bool, StatusCode> {
    let (base_used, user_used, before) = usage_before(app, owner, target).await?;
    let delta = budget::used(entries) as i64 - before as i64;
    let total = base_used as i64 + user_used as i64 + delta;
    Ok(total >= 0
        && total as usize
            <= app
                .guidance
                .repository
                .limit()
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?)
}

async fn update(
    State(app): State<Admin>,
    headers: HeaderMap,
    Query(selection): Query<Selection>,
    Json(input): Json<UserUpdate>,
) -> Result<Json<Snapshot>, StatusCode> {
    let actor = owner(&headers)?;
    let (_, target) = selected(&app, &selection).await?;
    if !valid(&input.entries) || !fits_update(&app, &actor.key, &target, &input.entries).await? {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    app.guidance
        .repository
        .replace(&actor, &target, input.entries.clone())
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(Snapshot {
        entries: input.entries,
    }))
}

fn default_base() -> Snapshot {
    Snapshot {
        entries: vec![Item {
            name: "default".into(),
            kind: Kind::Prompt,
            text: INSTRUCTIONS.into(),
            enabled: true,
        }],
    }
}

async fn base(app: &Admin, target: &str) -> Result<Snapshot, StatusCode> {
    let key = format!("base:{target}");
    let actor = Actor {
        key: "__base__".into(),
    };
    let mut rows = app
        .guidance
        .repository
        .read(&actor, std::slice::from_ref(&key))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if target != "*" {
        return Ok(rows.remove(&key).unwrap_or_default());
    }
    Ok(rows.remove(&key).unwrap_or_else(default_base))
}

async fn save_base(app: &Admin, target: &str, entries: Vec<Item>) -> Result<(), StatusCode> {
    app.guidance
        .repository
        .replace(
            &Actor {
                key: "__base__".into(),
            },
            &format!("base:{target}"),
            entries,
        )
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(())
}

async fn update_base(
    State(app): State<Admin>,
    Query(selection): Query<Selection>,
    Json(input): Json<UserUpdate>,
) -> Result<Json<Snapshot>, StatusCode> {
    let (_, target) = selected(&app, &selection).await?;
    if !valid(&input.entries)
        || !fits_update(&app, "__base__", &format!("base:{target}"), &input.entries).await?
    {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    save_base(&app, &target, input.entries.clone()).await?;
    Ok(Json(Snapshot {
        entries: input.entries,
    }))
}

async fn read_settings(State(app): State<Admin>) -> Result<Json<LimitSettings>, StatusCode> {
    Ok(Json(LimitSettings {
        max_chars: app
            .guidance
            .repository
            .limit()
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
    }))
}

async fn update_settings(
    State(app): State<Admin>,
    Json(payload): Json<LimitSettings>,
) -> Result<Json<LimitSettings>, StatusCode> {
    if !budget::valid_limit(payload.max_chars) {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    app.guidance
        .repository
        .set_limit(payload.max_chars)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(payload))
}

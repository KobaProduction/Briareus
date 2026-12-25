//! Owner-hosted private guidance administration. The caller must mount this
//! behind its existing service-token boundary; the browser never chooses owner_key.
use crate::{
    budget,
    instructions::{
        Developer, Item, Kind, LimitSettings, OWNER_HEADER, Profile, Selection, Snapshot,
        ToolChoice, ToolGuidanceRow, ToolGuidanceTable, UserUpdate, valid,
    },
    storage::GuidanceRepository,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use std::{future::Future, pin::Pin, sync::Arc};
use subtle::ConstantTimeEq;

pub type CatalogFuture = Pin<Box<dyn Future<Output = Result<Vec<ToolChoice>, StatusCode>> + Send>>;
pub type CatalogProvider = Arc<dyn Fn() -> CatalogFuture + Send + Sync>;

#[derive(Clone)]
pub struct GuidanceAdmin {
    pub repository: GuidanceRepository,
    pub service_token: Arc<str>,
    pub developer_instructions: Arc<str>,
    pub developer_guide: Arc<str>,
    pub tools: Arc<[ToolChoice]>,
    pub catalog: Option<CatalogProvider>,
}

fn authorized(admin: &GuidanceAdmin, headers: &HeaderMap) -> Result<(), StatusCode> {
    let supplied = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if admin.service_token.is_empty()
        || supplied.len() != admin.service_token.len()
        || !bool::from(supplied.as_bytes().ct_eq(admin.service_token.as_bytes()))
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(())
}

impl GuidanceAdmin {
    async fn read_profiles(
        &self,
        owner: &str,
        target: &str,
    ) -> Result<(std::collections::BTreeMap<String, Snapshot>, Snapshot), StatusCode> {
        let rows = self
            .repository
            .read(owner, &[target.to_string()])
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let base = self.base(&target).await?;
        Ok((rows, base))
    }

    async fn save_base(&self, target: &str, entries: &[Item]) -> Result<(), StatusCode> {
        self.repository
            .replace("__base__", &format!("base:{target}"), entries)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        Ok(())
    }

    async fn current_tools(&self) -> Result<Vec<ToolChoice>, StatusCode> {
        let mut tools = if let Some(provider) = &self.catalog {
            provider().await?
        } else {
            self.tools
                .iter()
                .map(|item| ToolChoice {
                    name: item.name.clone(),
                    operations: item.operations.clone(),
                })
                .collect()
        };
        if !tools.iter().any(|tool| tool.name == crate::help::TOOL) {
            tools.push(crate::help::choice(&crate::help::tool()));
        }
        Ok(tools)
    }
}

fn default_base(instructions: &str) -> Snapshot {
    Snapshot {
        entries: vec![Item {
            name: "default".into(),
            kind: Kind::Prompt,
            text: instructions.to_owned(),
            enabled: true,
        }],
    }
}

impl GuidanceAdmin {
    async fn base(&self, target: &str) -> Result<Snapshot, StatusCode> {
        let key = format!("base:{target}");
        let mut rows = self
            .repository
            .read("__base__", &[key.clone()])
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if target != "" {
            return Ok(rows.remove(&key).unwrap_or_default());
        }
        Ok(rows
            .remove(&key)
            .unwrap_or_else(|| default_base(&self.developer_instructions)))
    }
}

impl GuidanceAdmin {
    async fn update_usage(
        &self,
        owner: &str,
        plain: &str,
        entries: &[Item],
    ) -> Result<usize, StatusCode> {
        let (base, highest_user) = self
            .repository
            .target_usage(plain)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if owner == "__base__" {
            return Ok(budget::used(entries) + highest_user);
        }
        let others = self
            .repository
            .target_other_user_usage(plain, owner)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        Ok(base + others.max(budget::used(entries)))
    }

    async fn fits_update(
        &self,
        owner: &str,
        target: &str,
        entries: &[Item],
    ) -> Result<bool, StatusCode> {
        let plain = target.strip_prefix("base:").unwrap_or(target);
        let total = self.update_usage(owner, plain, entries).await?;
        Ok(total
            <= self
                .repository
                .limit_for(plain)
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?)
    }
}

fn owner(headers: &HeaderMap) -> Result<&str, StatusCode> {
    let mut values = headers.get_all(OWNER_HEADER).iter();
    let key = values
        .next()
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if values.next().is_some()
        || key.len() != 64
        || !key
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(key)
}

fn target(selection: &Selection, tools: &[ToolChoice]) -> Result<String, StatusCode> {
    match (&selection.tool, &selection.operation) {
        (None, None) => Ok(String::new()),
        (Some(tool), operation)
            if tools.iter().any(|entry| {
                entry.name == *tool
                    && operation
                        .as_ref()
                        .is_none_or(|name| entry.operations.contains(name))
            }) =>
        {
            Ok(match operation {
                Some(op) => format!("operation:{tool}/{op}"),
                None => format!("tool:{tool}"),
            })
        }
        _ => Err(StatusCode::UNPROCESSABLE_ENTITY),
    }
}

fn developer_info(admin: &GuidanceAdmin) -> Developer {
    Developer {
        instructions: admin.developer_instructions.to_string(),
        guide: admin.developer_guide.to_string(),
        description: None,
    }
}

async fn build_profile(
    admin: &GuidanceAdmin,
    owner: &str,
    tools: Vec<ToolChoice>,
    target: String,
) -> Result<Profile, StatusCode> {
    let (mut rows, base) = admin.read_profiles(owner, &target).await?;
    Ok(Profile {
        base: base.clone(),
        max_chars: admin
            .repository
            .limit_for(&target)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
        base_used: budget::used(&base.entries),
        user_used: rows
            .get(&target)
            .map(|row| budget::used(&row.entries))
            .unwrap_or(0),
        developer: developer_info(admin),
        user: rows.remove(&target).unwrap_or_default(),
        tools,
    })
}

async fn read(
    State(admin): State<GuidanceAdmin>,
    headers: HeaderMap,
    Query(selection): Query<Selection>,
) -> Result<Json<Profile>, StatusCode> {
    authorized(&admin, &headers)?;
    let owner = owner(&headers)?;
    let tools = admin.current_tools().await?;
    let target = target(&selection, &tools)?;
    Ok(Json(build_profile(&admin, owner, tools, target).await?))
}

fn assemble_tool_table(
    tools: Vec<ToolChoice>,
    base: &std::collections::BTreeMap<String, Snapshot>,
    user: &std::collections::BTreeMap<String, Snapshot>,
) -> ToolGuidanceTable {
    ToolGuidanceTable {
        tools: tools
            .into_iter()
            .filter(|tool| tool.name != crate::help::TOOL)
            .map(|tool| {
                let key = format!("tool:{}", tool.name);
                ToolGuidanceRow {
                    name: tool.name,
                    base: base
                        .get(&format!("base:{key}"))
                        .cloned()
                        .unwrap_or_default(),
                    user: user.get(&key).cloned().unwrap_or_default(),
                }
            })
            .collect(),
    }
}

async fn load_tool_table(
    admin: &GuidanceAdmin,
    owner: &str,
) -> Result<ToolGuidanceTable, StatusCode> {
    let tools = admin.current_tools().await?;
    let names: Vec<_> = tools
        .iter()
        .map(|tool| format!("tool:{}", tool.name))
        .collect();
    let base_names: Vec<_> = names.iter().map(|name| format!("base:{name}")).collect();
    let base = admin
        .repository
        .read("__base__", &base_names)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let user = admin
        .repository
        .read(owner, &names)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(assemble_tool_table(tools, &base, &user))
}

async fn read_tools(
    State(admin): State<GuidanceAdmin>,
    headers: HeaderMap,
) -> Result<Json<ToolGuidanceTable>, StatusCode> {
    authorized(&admin, &headers)?;
    Ok(Json(load_tool_table(&admin, owner(&headers)?).await?))
}

async fn update(
    State(admin): State<GuidanceAdmin>,
    headers: HeaderMap,
    Query(selection): Query<Selection>,
    Json(payload): Json<UserUpdate>,
) -> Result<Json<Snapshot>, StatusCode> {
    authorized(&admin, &headers)?;
    let owner = owner(&headers)?;
    let tools = admin.current_tools().await?;
    let target = target(&selection, &tools)?;
    if !valid(&payload.entries) || !admin.fits_update(owner, &target, &payload.entries).await? {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    admin
        .repository
        .replace(owner, &target, &payload.entries)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(Snapshot {
        entries: payload.entries,
    }))
}

async fn update_base(
    State(admin): State<GuidanceAdmin>,
    headers: HeaderMap,
    Query(selection): Query<Selection>,
    Json(payload): Json<UserUpdate>,
) -> Result<Json<Snapshot>, StatusCode> {
    authorized(&admin, &headers)?;
    let target = target(&selection, &admin.current_tools().await?)?;
    if !valid(&payload.entries) {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if !admin
        .fits_update("__base__", &format!("base:{target}"), &payload.entries)
        .await?
    {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    admin.save_base(&target, &payload.entries).await?;
    Ok(Json(Snapshot {
        entries: payload.entries,
    }))
}

async fn read_settings(
    State(admin): State<GuidanceAdmin>,
    headers: HeaderMap,
    Query(selection): Query<Selection>,
) -> Result<Json<LimitSettings>, StatusCode> {
    authorized(&admin, &headers)?;
    Ok(Json(LimitSettings {
        max_chars: admin
            .repository
            .limit_for(&target(&selection, &admin.current_tools().await?)?)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
    }))
}

async fn update_settings(
    State(admin): State<GuidanceAdmin>,
    headers: HeaderMap,
    Query(selection): Query<Selection>,
    Json(payload): Json<LimitSettings>,
) -> Result<Json<LimitSettings>, StatusCode> {
    authorized(&admin, &headers)?;
    if !budget::valid_limit(payload.max_chars) {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    admin
        .repository
        .set_target_limit(
            &target(&selection, &admin.current_tools().await?)?,
            payload.max_chars,
        )
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(payload))
}

async fn read_default_limit(
    State(admin): State<GuidanceAdmin>,
    headers: HeaderMap,
) -> Result<Json<LimitSettings>, StatusCode> {
    authorized(&admin, &headers)?;
    Ok(Json(LimitSettings {
        max_chars: admin
            .repository
            .limit()
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
    }))
}

async fn update_default_limit(
    State(admin): State<GuidanceAdmin>,
    headers: HeaderMap,
    Json(payload): Json<LimitSettings>,
) -> Result<Json<LimitSettings>, StatusCode> {
    authorized(&admin, &headers)?;
    if !budget::valid_limit(payload.max_chars) {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    admin
        .repository
        .set_limit(payload.max_chars)
        .await
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    Ok(Json(payload))
}

impl GuidanceAdmin {
    /// A private route; mount under the Hand's authenticated internal router.
    pub fn router(self, path: &str) -> Router {
        Router::new()
            .route(path, get(read).put(update))
            .route(&format!("{path}/tools"), get(read_tools))
            .route(&format!("{path}/base"), axum::routing::put(update_base))
            .route(
                &format!("{path}/settings/default"),
                get(read_default_limit).put(update_default_limit),
            )
            .route(
                &format!("{path}/settings"),
                get(read_settings).put(update_settings),
            )
            .layer(DefaultBodyLimit::max(32 * 1024))
            .with_state(self)
    }
}

fn postgres_guidance_options(
    password: &str,
) -> Result<sqlx::postgres::PgConnectOptions, sqlx::Error> {
    let port: u16 = std::env::var("POSTGRES_PORT")
        .unwrap_or_else(|_| "5432".into())
        .parse()
        .map_err(|error| sqlx::Error::Configuration(Box::new(error)))?;
    let options = sqlx::postgres::PgConnectOptions::new_without_pgpass()
        .host(&std::env::var("POSTGRES_HOST").unwrap_or_else(|_| "postgres".into()))
        .port(port)
        .username(&std::env::var("POSTGRES_USERNAME").unwrap_or_else(|_| "postgres".into()))
        .password(&password)
        .database(&std::env::var("POSTGRES_DATABASE").unwrap_or_else(|_| "briareus".into()));
    Ok(options)
}

async fn open_guidance_repository(
    schema: &str,
    password: &str,
) -> Result<GuidanceRepository, sqlx::Error> {
    let options = postgres_guidance_options(password)?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await?;
    let repository = GuidanceRepository::new(pool.clone(), &schema)
        .map_err(|error| sqlx::Error::Configuration(error.into()))?;
    let mut tx = pool.begin().await?;
    // The schema name is restricted to ASCII identifiers by the repository.
    let schema_sql = format!("CREATE SCHEMA IF NOT EXISTS {schema}");
    sqlx::query(sqlx::AssertSqlSafe(schema_sql.as_str()))
        .execute(&mut *tx)
        .await?;
    repository.prepare(&mut tx).await?;
    tx.commit().await?;
    Ok(repository)
}

fn guidance_password(
    service_token: &str,
) -> Result<Option<zeroize::Zeroizing<String>>, sqlx::Error> {
    let password = zeroize::Zeroizing::new(std::env::var("POSTGRES_PASSWORD").unwrap_or_default());
    if password.is_empty() {
        if std::env::var("DEPLOYMENT_ENVIRONMENT").is_ok_and(|environment| !environment.is_empty())
        {
            return Err(sqlx::Error::Configuration(
                "missing PostgreSQL guidance credentials".into(),
            ));
        }
        return Ok(None);
    }
    if service_token.is_empty() {
        return Err(sqlx::Error::Configuration(
            "missing guidance service token".into(),
        ));
    }
    Ok(Some(password))
}

async fn seed_base(
    repository: &GuidanceRepository,
    developer_instructions: &str,
) -> Result<(), sqlx::Error> {
    let root = "base:".to_owned();
    let existing = repository.read("__base__", &[root.clone()]).await?;
    if !existing.contains_key(&root) {
        let defaults = vec![Item {
            name: "default".into(),
            kind: Kind::Prompt,
            text: developer_instructions.to_string(),
            enabled: true,
        }];
        if valid(&defaults) && budget::used(&defaults) <= repository.limit().await? {
            repository.replace("__base__", &root, &defaults).await?;
        }
    }
    Ok(())
}

impl GuidanceAdmin {
    /// Reuse the Hand's node PostgreSQL credentials; no Panel dependency.
    /// A missing password leaves personalized guidance unavailable rather than
    /// silently substituting in-memory storage.
    pub async fn from_environment(
        schema: &str,
        service_token: &str,
        developer_instructions: &str,
        developer_guide: &str,
        tools: Vec<ToolChoice>,
    ) -> Result<Option<Self>, sqlx::Error> {
        let Some(password) = guidance_password(service_token)? else {
            return Ok(None);
        };
        let repository = open_guidance_repository(schema, &password).await?;
        seed_base(&repository, developer_instructions).await?;
        Ok(Some(Self {
            repository,
            service_token: service_token.into(),
            developer_instructions: developer_instructions.into(),
            developer_guide: developer_guide.into(),
            tools: tools.into(),
            catalog: None,
        }))
    }
}

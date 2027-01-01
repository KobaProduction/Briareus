//! Panel reads share in-flight work, not the command queue. Only a cache
//! miss for the selected folder and current session may request native data.
mod flights;
mod reader;
#[cfg(test)]
mod tests;

use crate::{
    engine::EngineError,
    mcp::Ghidra,
    projects::ProjectPool,
    view_cache::{Scope, ViewCache},
};
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
pub(crate) use flights::Catalog;
use flights::{Flights, Read};
use reader::Selection;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

struct Index {
    projects: ProjectPool,
    jobs: Option<crate::jobs::Jobs>,
    cache: ViewCache,
    flights: Flights,
    catalog: Arc<Catalog>,
}

impl Ghidra {
    pub(crate) fn project_index_router(&self, cache: ViewCache) -> Router {
        let catalog = Arc::new(Catalog::default());
        self.projects.attach_project_catalog(&catalog);
        let index = Arc::new(Index {
            projects: self.projects.clone(),
            jobs: self.jobs.clone(),
            cache,
            flights: Flights::default(),
            catalog,
        });
        Router::new()
            .route("/internal/ghidra/v1/projects", get(list))
            .route("/internal/ghidra/v1/project", post(detail))
            .with_state(index)
    }
}

#[derive(Default)]
struct View {
    files: Option<Value>,
    observed: Option<i64>,
    programs: Option<Value>,
    refreshing: bool,
    programs_refreshing: bool,
    cached: bool,
}

impl View {
    fn response(self, session: Value, folder: &str) -> Json<Value> {
        let mut warnings = Vec::new();
        if self.files.is_none() {
            warnings.push("project_files_unavailable");
        }
        if self.programs.is_none() {
            warnings.push("programs_unavailable");
        }
        Json(json!({"session":session, "folder":folder,
            "files":self.files.unwrap_or_else(||json!({"folders":[],"files":[]})),
            "programs":self.programs.unwrap_or_else(||json!([])),
            "warnings":warnings, "refreshing":self.refreshing,
            "programs_refreshing":self.programs_refreshing,
            "observed_ms":self.observed,"cached":self.cached,"stale":false}))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Detail {
    project_id: String,
    folder: String,
}

#[derive(Deserialize, Default)]
struct Refresh {
    #[serde(default)]
    refresh: bool,
}

async fn list(
    State(index): State<Arc<Index>>,
    axum::extract::Query(query): axum::extract::Query<Refresh>,
) -> Result<Json<Value>, StatusCode> {
    index
        .catalog
        .read(&index.projects, query.refresh)
        .await
        .map(Json)
}

async fn session(index: &Index, id: &str) -> Result<Value, StatusCode> {
    let pool = &index.projects;
    if let Ok(value) = pool.session_info(id).await {
        return Ok(value);
    }
    // A cached panel overview can outlive a Hand process. Repopulate routes
    // using the verified storage root without entering an analysis session.
    index.catalog.read(pool, true).await?;
    pool.session_info(id)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)
}

impl Detail {
    fn validate(&self) -> Result<(), StatusCode> {
        let (id, folder) = (&self.project_id, &self.folder);
        if id.is_empty() || id.len() > 512 || (folder != "/" && !crate::bulk::path_ok(folder)) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(())
    }
}

async fn detail(
    State(index): State<Arc<Index>>,
    Json(req): Json<Detail>,
) -> Result<Json<Value>, StatusCode> {
    let (id, folder) = (&req.project_id, &req.folder);
    req.validate()?;
    let session = session(&index, id).await?;
    let generation = session["session_generation"].as_str();
    let view = match (session["session"].as_str(), generation) {
        (Some("active"), Some(generation)) => index.active(id, generation, folder).await?,
        (Some("available"), None) => View {
            programs: Some(json!([])),
            files: Some(json!({})),
            ..Default::default()
        },
        _ => View::default(),
    };
    if index.projects.activity.generation(id).as_deref() != generation {
        return Err(StatusCode::CONFLICT);
    }
    Ok(view.response(session, folder))
}

impl Index {
    async fn active(
        self: &Arc<Self>,
        id: &str,
        generation: &str,
        folder: &str,
    ) -> Result<View, StatusCode> {
        let dirs = self
            .cache
            .scope(id, generation, "folders")
            .ok_or(StatusCode::CONFLICT)?;
        let handles = self
            .cache
            .scope(id, generation, "programs")
            .ok_or(StatusCode::CONFLICT)?;
        let (programs, files) = tokio::join!(
            self.read(id, generation, &handles, Selection::Programs),
            self.read(id, generation, &dirs, Selection::Folder(folder.to_owned())),
        );
        if !dirs.current() || !handles.current() {
            return Err(StatusCode::CONFLICT);
        }
        Ok(View::from_reads(files, programs))
    }
}

impl View {
    fn from_reads(files: Read, programs: Read) -> Self {
        let cached = files.cached() && programs.cached();
        let refreshing = matches!(files, Read::Pending) || matches!(programs, Read::Pending);
        let programs_refreshing = matches!(programs, Read::Pending);
        let observed = files.observed();
        Self {
            files: files.value(),
            observed,
            programs: programs.value(),
            refreshing,
            programs_refreshing,
            cached,
        }
    }
}

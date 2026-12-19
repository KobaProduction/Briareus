use axum::{
    Json, Router,
    extract::{FromRef, Path, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    admin::{AdminState, ApiError, Input},
    events::Events,
    workspace_admission::{WorkspaceCounts, WorkspaceError, WorkspaceStore},
};

#[derive(Clone)]
struct WorkspaceAccess {
    node: String,
    store: Option<WorkspaceStore>,
    events: Events,
}

impl FromRef<AdminState> for WorkspaceAccess {
    fn from_ref(admin: &AdminState) -> Self {
        Self {
            node: admin.identity.node_id().to_owned(),
            store: admin.workspace_admission.clone(),
            events: admin.core.events.clone(),
        }
    }
}

impl WorkspaceAccess {
    fn store(&self) -> Result<&WorkspaceStore, ApiError> {
        self.store.as_ref().ok_or_else(ApiError::unavailable)
    }

    async fn notify(&self, event: &'static str) {
        self.events
            .publish("management.events", event, serde_json::json!({}))
            .await;
    }
}

impl From<WorkspaceError> for ApiError {
    fn from(error: WorkspaceError) -> Self {
        match error {
            WorkspaceError::Invalid | WorkspaceError::InvalidReservation => {
                Self::validation(&error.to_string())
            }
            WorkspaceError::Stale | WorkspaceError::Occupied | WorkspaceError::Full => {
                Self::conflict(&error.to_string())
            }
            WorkspaceError::Unknown => Self::not_found(&error.to_string()),
            WorkspaceError::Unavailable => Self::unavailable(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DesiredCapacity {
    desired_count: u8,
    expected_desired_count: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyReservation {}

#[derive(Serialize)]
struct Reservation {
    lease_id: String,
    capacity: WorkspaceCounts,
}

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/workspace-capacity", get(read).put(put))
        .route("/admin/api/workspace-capacity/leases", post(reserve))
        .route("/admin/api/workspace-capacity/leases/{id}", delete(release))
}

async fn read(State(s): State<WorkspaceAccess>) -> Result<Json<WorkspaceCounts>, ApiError> {
    Ok(Json(s.store()?.counts(&s.node).await?))
}

async fn put(
    State(s): State<WorkspaceAccess>,
    Input(p): Input<DesiredCapacity>,
) -> Result<Json<WorkspaceCounts>, ApiError> {
    let (counts, changed) = s
        .store()?
        .set_capacity(&s.node, p.desired_count, p.expected_desired_count)
        .await?;
    if changed {
        s.notify("workspace.capacity.changed").await;
    }
    Ok(Json(counts))
}

fn reservation_key(headers: &HeaderMap) -> Result<Uuid, WorkspaceError> {
    let mut keys = headers.get_all("idempotency-key").iter();
    let key = keys
        .next()
        .and_then(|value| value.to_str().ok())
        .ok_or(WorkspaceError::InvalidReservation)?;
    let id = Uuid::parse_str(key).map_err(|_| WorkspaceError::InvalidReservation)?;
    if keys.next().is_some() || id.get_version_num() != 4 || id.to_string() != key {
        return Err(WorkspaceError::InvalidReservation);
    }
    Ok(id)
}

async fn reserve(
    State(s): State<WorkspaceAccess>,
    headers: HeaderMap,
    Input(_): Input<EmptyReservation>,
) -> Result<(StatusCode, Json<Reservation>), ApiError> {
    let lease_id = reservation_key(&headers)?;
    let (capacity, created) = s.store()?.reserve(&s.node, lease_id).await?;
    let status = if created {
        s.notify("workspace.capacity.leases_changed").await;
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(Reservation {
            lease_id: lease_id.to_string(),
            capacity,
        }),
    ))
}

async fn release(
    State(s): State<WorkspaceAccess>,
    Path(id): Path<String>,
) -> Result<Json<WorkspaceCounts>, ApiError> {
    let id = Uuid::parse_str(&id).map_err(|_| WorkspaceError::Unknown)?;
    let counts = s.store()?.release(&s.node, id).await?;
    s.notify("workspace.capacity.leases_changed").await;
    Ok(Json(counts))
}

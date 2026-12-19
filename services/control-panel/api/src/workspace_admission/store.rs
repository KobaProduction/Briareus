use crate::database::{Database, WorkspaceDatabase};
use uuid::Uuid;

use super::{Pool, WorkspaceCounts, WorkspaceError};

struct Queries {
    read: &'static str,
    insert: &'static str,
    replace: &'static str,
}

macro_rules! statements {
    ($table:literal) => {
        Queries {
            read: concat!("SELECT revision, state FROM ", $table, " WHERE node_id=$1"),
            insert: concat!(
                "INSERT INTO ",
                $table,
                " (node_id,revision,state) VALUES ($1,$2,$3) ON CONFLICT (node_id) DO NOTHING"
            ),
            replace: concat!(
                "UPDATE ",
                $table,
                " SET revision=$2,state=$3 WHERE node_id=$1 AND revision=$4"
            ),
        }
    };
}

const POSTGRES: Queries = statements!("control_panel_workspace.workspace_admission");
const SQLITE: Queries = statements!("workspace_admission");
const ATTEMPTS: usize = 16;

#[derive(Clone)]
pub(crate) struct WorkspaceStore {
    owner: WorkspaceDatabase,
}

struct Snapshot {
    revision: Option<Uuid>,
    pool: Pool,
}

fn unavailable<T>(_: T) -> WorkspaceError {
    WorkspaceError::Unavailable
}

fn decode(row: Option<(String, String)>) -> Result<Snapshot, WorkspaceError> {
    let Some((revision, state)) = row else {
        return Ok(Snapshot {
            revision: None,
            pool: Pool::default(),
        });
    };
    Ok(Snapshot {
        revision: Some(Uuid::parse_str(&revision).map_err(unavailable)?),
        pool: Pool::read(&state)?,
    })
}

macro_rules! read_row {
    ($executor:expr, $query:expr, $node:expr) => {
        sqlx::query_as($query)
            .bind($node)
            .fetch_optional($executor)
            .await
    };
}

macro_rules! compare_exchange {
    ($executor:expr, $sql:expr, $node:expr, $revision:expr, $data:expr, $previous:expr) => {
        if let Some(previous) = $previous {
            sqlx::query($sql.replace)
                .bind($node)
                .bind($revision)
                .bind($data)
                .bind(previous)
                .execute($executor)
                .await
                .map(|r| r.rows_affected())
        } else {
            sqlx::query($sql.insert)
                .bind($node)
                .bind($revision)
                .bind($data)
                .execute($executor)
                .await
                .map(|r| r.rows_affected())
        }
    };
}

impl WorkspaceStore {
    pub(crate) fn new(owner: WorkspaceDatabase) -> Self {
        Self { owner }
    }

    async fn read(&self, node: &str) -> Result<Snapshot, WorkspaceError> {
        let row: Option<(String, String)> = match &self.owner.0 {
            Database::Postgres(pool) => read_row!(pool, POSTGRES.read, node),
            Database::Sqlite(pool) => read_row!(pool, SQLITE.read, node),
        }
        .map_err(unavailable)?;
        decode(row)
    }

    async fn commit(
        &self,
        node: &str,
        old: Option<Uuid>,
        next: &Pool,
    ) -> Result<bool, WorkspaceError> {
        let revision = Uuid::new_v4().to_string();
        let data = serde_json::to_string(next).map_err(unavailable)?;
        let previous = old.map(|id| id.to_string());
        let affected = match &self.owner.0 {
            Database::Postgres(pool) => {
                compare_exchange!(pool, POSTGRES, node, revision, data, previous)
            }
            Database::Sqlite(pool) => {
                compare_exchange!(pool, SQLITE, node, revision, data, previous)
            }
        }
        .map_err(unavailable)?;
        Ok(affected == 1)
    }

    async fn update(
        &self,
        node: &str,
        change: impl Fn(&mut Pool) -> Result<(), WorkspaceError>,
    ) -> Result<(WorkspaceCounts, bool), WorkspaceError> {
        for _ in 0..ATTEMPTS {
            let old = self.read(node).await?;
            let mut next = old.pool.clone();
            change(&mut next)?;
            if next == old.pool {
                return Ok((next.counts(), false));
            }
            if self.commit(node, old.revision, &next).await? {
                return Ok((next.counts(), true));
            }
        }
        Err(WorkspaceError::Unavailable)
    }

    pub(crate) async fn counts(&self, node: &str) -> Result<WorkspaceCounts, WorkspaceError> {
        Ok(self.read(node).await?.pool.counts())
    }

    pub(crate) async fn set_capacity(
        &self,
        node: &str,
        desired: u8,
        expected: u8,
    ) -> Result<(WorkspaceCounts, bool), WorkspaceError> {
        self.update(node, |pool| pool.set_capacity(desired, expected))
            .await
    }

    pub(crate) async fn reserve(
        &self,
        node: &str,
        id: Uuid,
    ) -> Result<(WorkspaceCounts, bool), WorkspaceError> {
        self.update(node, |pool| pool.reserve(id)).await
    }

    pub(crate) async fn release(
        &self,
        node: &str,
        id: Uuid,
    ) -> Result<WorkspaceCounts, WorkspaceError> {
        let (counts, _) = self.update(node, |pool| pool.release(id)).await?;
        Ok(counts)
    }
}

use super::{
    model::{Limits, Update},
    targets::Target,
};
use crate::{
    admin::ApiError,
    database::{Database, DatabaseSettings},
};
use chrono::Utc;
use serde::Serialize;

mod sql;
use sql::{DatabaseSide, SQL_GET_LITE, SQL_GET_PG, SQL_SAVE_LITE, SQL_SAVE_PG};

pub(in crate::admin) struct Store(DatabaseSide);
#[derive(Debug, Serialize)]
pub(super) struct Saved {
    pub(super) revision: i32,
    pub(super) limits: Limits,
}
pub(super) struct Scope<'a> {
    pub(super) node: &'a str,
    pub(super) target: Target,
}
type Row = (i32, String);

macro_rules! fetch_limits {
    ($pool:expr, $sql:expr, $scope:expr) => {
        sqlx::query_as::<_, Row>($sql)
            .bind($scope.node)
            .bind($scope.target.key())
            .fetch_optional($pool)
            .await
            .map_err(|_| ApiError::unavailable())?
    };
}

macro_rules! insert_limits {
    ($pool:expr, $sql:expr, $scope:expr, $revision:expr, $body:expr, $actor:expr, $at:expr) => {
        sqlx::query($sql)
            .bind($scope.node)
            .bind($scope.target.key())
            .bind($revision)
            .bind($body)
            .bind($actor)
            .bind($at)
            .execute($pool)
            .await
            .map_err(|_| ApiError::unavailable())?
            .rows_affected()
    };
}

impl Store {
    pub(super) async fn open(db: &Database) -> Result<Self, ApiError> {
        let side = match db {
            Database::Postgres(pool) => DatabaseSide::postgres(pool).await?,
            Database::Sqlite(pool) => {
                let base = pool.connect_options().get_filename().to_owned();
                let mut file = base.clone().into_os_string();
                file.push(".resource-drafts.sqlite");
                let path = if base == std::path::Path::new(":memory:") {
                    base
                } else {
                    file.into()
                };
                let db = Database::connect(DatabaseSettings::Sqlite(path))
                    .await
                    .map_err(|_| ApiError::unavailable())?;
                DatabaseSide::sqlite(db).await?
            }
        };
        Ok(Self(side))
    }

    pub(super) async fn get(&self, scope: &Scope<'_>) -> Result<Option<Saved>, ApiError> {
        let row = match &self.0 {
            DatabaseSide::Pg(pool) => fetch_limits!(pool, SQL_GET_PG, scope),
            DatabaseSide::Lite(pool) => fetch_limits!(pool, SQL_GET_LITE, scope),
        };
        row.map(decode).transpose()
    }

    pub(super) async fn save(
        &self,
        scope: &Scope<'_>,
        actor: &str,
        change: &Update,
    ) -> Result<i32, ApiError> {
        let revision = change.next_revision()?;
        let body = serde_json::to_string(&change.limits).map_err(|_| ApiError::unavailable())?;
        let at = Utc::now().timestamp();
        let changed = match &self.0 {
            DatabaseSide::Pg(pool) => {
                insert_limits!(pool, SQL_SAVE_PG, scope, revision, &body, actor, at)
            }
            DatabaseSide::Lite(pool) => {
                insert_limits!(pool, SQL_SAVE_LITE, scope, revision, &body, actor, at)
            }
        };
        if changed != 1 {
            return Err(ApiError::conflict("resource draft changed; reload"));
        }
        Ok(revision)
    }
}

fn decode((revision, body): Row) -> Result<Saved, ApiError> {
    let limits: Limits = serde_json::from_str(&body).map_err(|_| ApiError::unavailable())?;
    limits.validate().map_err(|_| ApiError::unavailable())?;
    Ok(Saved { revision, limits })
}

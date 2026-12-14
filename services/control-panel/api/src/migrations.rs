//! Immutable native baseline and explicit forward schema transition.
//! PostgreSQL and explicitly selected SQLite share schema planning but retain
//! database-specific locking, validation and transactional migration paths.

mod plan;
mod postgres;
mod schema;
mod sqlite;

use anyhow::Result;

use crate::database::Database;

pub use schema::HEAD;

pub async fn run(db: &Database) -> Result<()> {
    let states = schema::schema_states()?;
    match db {
        Database::Postgres(pool) => postgres::run(pool, &states).await,
        Database::Sqlite(pool) => sqlite::run(pool, &states).await,
    }
}

use super::*;
use briareus_guidance::storage::GuidanceRepository;
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::BTreeMap;
use tokio::sync::Mutex;

pub(crate) async fn prepare(
    tx: &mut Transaction<'_, Postgres>,
    pool: &PgPool,
) -> anyhow::Result<()> {
    GuidanceRepository::new(pool.clone(), "analysis_g")
        .map_err(|error| anyhow::anyhow!(error))?
        .prepare(tx)
        .await?;
    Ok(())
}

#[derive(Clone, Default)]
pub(super) struct Repository {
    pool: Option<PgPool>,
    fixture: Arc<Mutex<BTreeMap<(String, String), Snapshot>>>,
}

fn unavailable() -> ErrorData {
    ErrorData::internal_error("Guidance unavailable", None)
}
impl Repository {
    pub fn from_store(store: &Store) -> Self {
        let pool = match store {
            Store::Postgres(pool) => Some(pool.clone()),
            Store::Fixture(_) => None,
        };
        Self {
            pool,
            ..Default::default()
        }
    }

    pub(super) fn shared(&self) -> Option<GuidanceRepository> {
        self.pool.clone().map(|pool| {
            GuidanceRepository::new(pool, "analysis_g").expect("static Analyzer-G schema")
        })
    }

    pub async fn target_limit(&self, target: &str) -> Result<usize, ErrorData> {
        match self.shared() {
            Some(repo) => repo.limit_for(target).await.map_err(|_| unavailable()),
            None => self.limit().await,
        }
    }

    pub async fn limit(&self) -> Result<usize, ErrorData> {
        let Some(pool) = &self.pool else {
            return Ok(briareus_guidance::budget::DEFAULT_LIMIT);
        };
        GuidanceRepository::new(pool.clone(), "analysis_g")
            .map_err(|_| unavailable())?
            .limit()
            .await
            .map_err(|_| unavailable())
    }

    pub async fn set_limit(&self, value: usize) -> Result<(), ErrorData> {
        let Some(pool) = &self.pool else {
            return Err(unavailable());
        };
        GuidanceRepository::new(pool.clone(), "analysis_g")
            .map_err(|_| unavailable())?
            .set_limit(value)
            .await
            .map_err(|_| unavailable())
    }

    pub async fn usage(&self, base: bool) -> Result<BTreeMap<String, usize>, ErrorData> {
        let Some(pool) = &self.pool else {
            let map = self.fixture.lock().await;
            let mut usage = BTreeMap::new();
            for ((owner, _), snapshot) in map.iter() {
                if (owner == "__base__") == base {
                    *usage.entry(owner.clone()).or_insert(0) +=
                        briareus_guidance::budget::used(&snapshot.entries);
                }
            }
            return Ok(usage);
        };
        GuidanceRepository::new(pool.clone(), "analysis_g")
            .map_err(|_| unavailable())?
            .usage_by_owner(base)
            .await
            .map_err(|_| unavailable())
    }

    pub async fn read(
        &self,
        actor: &Actor,
        targets: &[String],
    ) -> Result<BTreeMap<String, Snapshot>, ErrorData> {
        let Some(pool) = &self.pool else {
            let map = self.fixture.lock().await;
            return Ok(targets
                .iter()
                .filter_map(|target| {
                    let row = map.get(&(actor.key.clone(), target.clone()))?;
                    Some((target.clone(), row.clone()))
                })
                .collect());
        };
        GuidanceRepository::new(pool.clone(), "analysis_g")
            .map_err(|_| unavailable())?
            .read(&actor.key, targets)
            .await
            .map_err(|_| unavailable())
    }

    pub async fn replace(
        &self,
        actor: &Actor,
        target: &str,
        entries: Vec<Item>,
    ) -> Result<(), ErrorData> {
        if !valid(&entries) {
            return Err(invalid());
        }
        let Some(pool) = &self.pool else {
            let mut rows = self.fixture.lock().await;
            let key = (actor.key.clone(), target.into());
            rows.insert(key, Snapshot { entries });
            return Ok(());
        };
        GuidanceRepository::new(pool.clone(), "analysis_g")
            .map_err(|_| unavailable())?
            .replace(&actor.key, target, &entries)
            .await
            .map_err(|_| unavailable())?;
        Ok(())
    }
}

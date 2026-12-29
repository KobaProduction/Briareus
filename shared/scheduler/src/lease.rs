use crate::{Job, Outcome, Queue, db, store::LEASE};
use anyhow::Result;
use uuid::Uuid;
pub(crate) struct Claim {
    pub job: Job,
    token: String,
}
type CandidateRow = (String, Option<String>, String);
struct Candidate {
    job: Job,
    old: Option<String>,
    scope: String,
}

impl Candidate {
    fn suspend(job: &mut Job) {
        job.status = "suspended".into();
        job.execution.last_error = Some("owner_gone".into());
        job.execution.locked_until = None;
    }
    fn resume_local(&mut self, ts: i64) {
        let job = &mut self.job;
        // Only the original process can resume its local work after a pause.
        if job.execution.attempts >= job.max_attempts {
            job.complete(&Outcome::Retry("lost_lease"), ts);
        } else {
            job.status = "pending".into();
            job.execution.last_error = None;
        }
    }
    // Never replay an unconfirmed external mutation after a crash. The login may have changed.
    async fn recover(&mut self, tx: &mut db::Tx<'_>, ts: i64, instance: &str) -> Result<bool> {
        let job = &mut self.job;
        if job.status == "suspended" {
            self.resume_local(ts);
            return Ok(true);
        }
        let old = self.old.as_deref();
        if job.execution.effect_pending {
            Self::end_previous(tx, old, ts, "error", "effect_unconfirmed").await?;
            job.complete(&Outcome::Blocked("effect_unconfirmed"), ts);
            return Ok(true);
        }
        if !self.scope.is_empty() && self.scope != instance {
            Self::end_previous(tx, old, ts, "expired", "owner_gone").await?;
            Self::suspend(job);
            return Ok(true);
        }
        self.expire(tx, ts).await
    }

    async fn end_previous(
        tx: &mut db::Tx<'_>,
        old: Option<&str>,
        ts: i64,
        status: &str,
        reason: &str,
    ) -> Result<()> {
        if let Some(token) = old {
            db::end_run(tx, token, ts, status, Some(reason)).await?;
        }
        Ok(())
    }

    async fn expire(&mut self, tx: &mut db::Tx<'_>, ts: i64) -> Result<bool> {
        let Some(token) = self.old.as_deref() else {
            return Ok(false);
        };
        db::end_run(tx, token, ts, "expired", Some("lost_lease")).await?;
        let job = &mut self.job;
        if job.execution.attempts >= job.max_attempts {
            job.complete(&Outcome::Retry("lost_lease"), ts);
            return Ok(true);
        }
        Ok(false)
    }
}
impl Queue {
    pub(crate) async fn next(&self, limit: usize) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT CASE WHEN count(*) FILTER(WHERE status='running' AND due > floor(extract(epoch FROM now())*1000)) >= $1
                THEN min(due) FILTER(WHERE status='running')
                ELSE min(CASE WHEN status='suspended' THEN 0 WHEN scope='' OR scope=$2 THEN due
                    WHEN status='running' THEN greatest(scope_until,due) ELSE scope_until END) END
             FROM scheduled_jobs WHERE due IS NOT NULL OR (scope=$2 AND status='suspended')")
            .bind(limit as i64).bind(self.instance()).fetch_one(self.pool()).await?)
    }

    // Only processes with live local timers renew their scope. No empty-queue polling.
    pub(crate) async fn renew_scope(&self) -> Result<()> {
        sqlx::query("UPDATE scheduled_jobs SET scope_until=floor(extract(epoch FROM clock_timestamp())*1000)::bigint+90000
            WHERE scope=$1 AND due IS NOT NULL")
            .bind(self.instance()).execute(self.pool()).await?;
        Ok(())
    }

    pub(crate) async fn claim(&self, limit: usize) -> Result<Option<Claim>> {
        let (mut tx, ts) = self.begin().await?;
        if !Self::has_slot(&mut tx, ts, limit).await? {
            return Ok(None);
        }
        let Some(mut candidate) = self.candidate(&mut tx, ts).await? else {
            return Ok(None);
        };
        candidate.job.revision += 1;
        if candidate.recover(&mut tx, ts, self.instance()).await? {
            db::save(&mut tx, candidate.job, ts, None).await?;
            self.commit(tx).await?;
            return Ok(None);
        }
        self.start_run(tx, ts, candidate.job).await.map(Some)
    }

    async fn has_slot(tx: &mut db::Tx<'_>, ts: i64, limit: usize) -> Result<bool> {
        let running: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM scheduled_jobs WHERE status='running' AND due>$1",
        )
        .bind(ts)
        .fetch_one(&mut **tx)
        .await?;
        Ok(running < limit as i64)
    }

    async fn candidate(&self, tx: &mut db::Tx<'_>, ts: i64) -> Result<Option<Candidate>> {
        let item: Option<CandidateRow> = sqlx::query_as(
            "SELECT body,lease_token,scope FROM scheduled_jobs WHERE (scope=$2 AND status='suspended') OR
                (due IS NOT NULL AND (((scope='' OR scope=$2) AND due<=$1) OR
                 (scope<>$2 AND scope_until <= $1 AND (lease_token IS NULL OR due<=$1))))
                ORDER BY due NULLS FIRST,id LIMIT 1 FOR UPDATE SKIP LOCKED",
        )
        .bind(ts)
        .bind(self.instance())
        .fetch_optional(&mut **tx)
        .await?;
        let Some((body, old, scope)) = item else {
            return Ok(None);
        };
        Ok(Some(Candidate {
            job: serde_json::from_str(&body)?,
            old,
            scope,
        }))
    }

    async fn start_run(&self, mut tx: db::Tx<'static>, ts: i64, mut job: Job) -> Result<Claim> {
        let token = Uuid::new_v4().to_string();
        job.execution.attempts += 1;
        job.status = "running".into();
        job.execution.locked_until = Some(ts + LEASE);
        db::save(&mut tx, job.clone(), ts, Some(&token)).await?;
        sqlx::query("INSERT INTO scheduled_job_runs(token,job_id,started_at,scheduled_at,attempt) VALUES ($1,$2,$3,$4,$5)")
            .bind(&token).bind(&job.id).bind(ts).bind(job.run_at).bind(job.execution.attempts as i32).execute(&mut *tx).await?;
        self.commit(tx).await?;
        job.execution.claim_token = Some(token.clone());
        Ok(Claim { job, token })
    }
    async fn verify(&self, c: &Claim) -> Result<(db::Tx<'static>, i64, Job)> {
        let (mut tx, at) = self.begin().await?;
        let valid:Option<String>=sqlx::query_scalar("SELECT body FROM scheduled_jobs WHERE id=$1 AND lease_token=$2 AND revision=$3 AND due>$4 FOR UPDATE")
            .bind(&c.job.id).bind(&c.token).bind(c.job.revision).bind(at).fetch_optional(&mut *tx).await?;
        let body = valid.ok_or_else(|| anyhow::anyhow!("lease expired"))?;
        Ok((tx, at, serde_json::from_str(&body)?))
    }
    /// Persist the boundary of a non-repeatable external effect. No external
    /// I/O happens with the row locked. Only the current lease may advance it.
    pub async fn begin_effect(&self, job: &Job) -> Result<()> {
        self.checkpoint(job, None).await
    }

    pub async fn confirm_effect(&self, job: &Job, next: &'static str) -> Result<()> {
        self.checkpoint(job, Some(next)).await
    }

    async fn checkpoint(&self, job: &Job, next: Option<&str>) -> Result<()> {
        let c = Claim {
            job: job.clone(),
            token: job
                .execution
                .claim_token
                .clone()
                .ok_or_else(|| anyhow::anyhow!("missing lease"))?,
        };
        let (mut tx, ts, mut row) = self.verify(&c).await?;
        anyhow::ensure!(
            row.execution.effect_pending == next.is_some() && row.resume.is_none(),
            "invalid effect phase"
        );
        row.execution.effect_pending = next.is_none();
        row.resume = next.map(str::to_owned);
        db::save(&mut tx, row, ts, Some(&c.token)).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn renew(&self, c: &Claim) -> Result<()> {
        let (mut tx, at, mut job) = self.verify(c).await?;
        job.execution.locked_until = Some(at + LEASE);
        db::save(&mut tx, job, at, Some(&c.token)).await?;
        tx.commit().await?;
        Ok(())
    }
    pub(crate) async fn finish(&self, c: &Claim, outcome: Outcome) -> Result<()> {
        let (mut tx, ts, mut job) = self.verify(c).await?;
        job.revision += 1;
        let outcome = if job.execution.effect_pending {
            Outcome::Blocked("effect_unconfirmed")
        } else {
            outcome
        };
        job.complete(&outcome, ts);
        Self::close_run(&mut tx, &c.token, ts, &outcome, &job).await?;
        db::save(&mut tx, job, ts, None).await?;
        self.commit(tx).await
    }
    async fn close_run(
        tx: &mut db::Tx<'_>,
        token: &str,
        ts: i64,
        outcome: &Outcome,
        job: &Job,
    ) -> Result<()> {
        db::end_run(
            tx,
            token,
            ts,
            outcome.label(),
            job.execution.last_error.as_deref(),
        )
        .await?;
        sqlx::query(
            "DELETE FROM scheduled_job_runs WHERE token IN (SELECT token FROM scheduled_job_runs
            WHERE job_id=$1 ORDER BY started_at DESC,token DESC OFFSET 100)",
        )
        .bind(&job.id)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }
}

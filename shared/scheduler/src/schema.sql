CREATE TABLE IF NOT EXISTS scheduled_jobs (
 id text PRIMARY KEY, kind text NOT NULL, resource_id text NOT NULL,
 revision bigint NOT NULL, status text NOT NULL, due bigint,
 lease_token text, body text NOT NULL, updated_ms bigint NOT NULL,
 scope text NOT NULL DEFAULT '', scope_until bigint,
 CHECK ((status = 'running') = (lease_token IS NOT NULL)),
 CHECK ((status IN ('pending','retry','running')) = (due IS NOT NULL))
);
-- Upgrade the initial unscoped queue without discarding history.
ALTER TABLE scheduled_jobs ADD COLUMN IF NOT EXISTS scope text NOT NULL DEFAULT '';
ALTER TABLE scheduled_jobs ADD COLUMN IF NOT EXISTS scope_until bigint;
ALTER TABLE scheduled_jobs DROP CONSTRAINT IF EXISTS scheduled_jobs_kind_resource_id_key;
CREATE UNIQUE INDEX IF NOT EXISTS scheduled_resource ON scheduled_jobs(kind,resource_id,scope);
CREATE INDEX IF NOT EXISTS scheduled_due ON scheduled_jobs(due,id) WHERE due IS NOT NULL;
CREATE TABLE IF NOT EXISTS scheduled_job_runs (
 token text PRIMARY KEY, job_id text NOT NULL REFERENCES scheduled_jobs(id) ON DELETE CASCADE,
 started_at bigint NOT NULL, scheduled_at bigint NOT NULL, attempt integer NOT NULL,
 finished_at bigint, outcome text, error text
);
CREATE INDEX IF NOT EXISTS job_runs_latest ON scheduled_job_runs(job_id, started_at DESC);

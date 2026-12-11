-- One persistent polling configuration per library, not a version or event log.
-- No credentials are needed: imports accept only public GitHub repositories.
CREATE TABLE IF NOT EXISTS skill_poll_configs (
    source_id VARCHAR(64) PRIMARY KEY NOT NULL REFERENCES skill_sources(id) ON DELETE CASCADE,
    revision BIGINT NOT NULL DEFAULT 0,
    interval_minutes BIGINT NOT NULL DEFAULT 60 CHECK (interval_minutes = 0 OR interval_minutes BETWEEN 5 AND 10080),
    next_check_at BIGINT NOT NULL DEFAULT 0,
    lease_until BIGINT NOT NULL DEFAULT 0,
    last_checked_at BIGINT NOT NULL DEFAULT 0,
    last_success_at BIGINT NOT NULL DEFAULT 0,
    last_status VARCHAR(24) NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS ix_skill_poll_configs_due ON skill_poll_configs (next_check_at);

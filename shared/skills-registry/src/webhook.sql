-- Durable, bounded GitHub webhook inbox. This does not change the registry schema marker.
-- Only verified deliveries are persisted; never store the raw signed payload or secret.
CREATE TABLE IF NOT EXISTS skill_webhook_configs (
    source_id VARCHAR(64) NOT NULL PRIMARY KEY REFERENCES skill_sources(id) ON DELETE CASCADE,
    revision BIGINT NOT NULL,
    enabled BOOLEAN NOT NULL,
    workflow_path VARCHAR(256) NOT NULL,
    branch VARCHAR(128) NOT NULL,
    encrypted_secret TEXT NOT NULL,
    updated_at BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS skill_webhook_deliveries (
    delivery_id VARCHAR(64) NOT NULL PRIMARY KEY,
    source_id VARCHAR(64) NOT NULL REFERENCES skill_sources(id) ON DELETE CASCADE,
    run_id BIGINT NOT NULL,
    head_sha VARCHAR(40) NOT NULL,
    config_revision BIGINT NOT NULL,
    status VARCHAR(16) NOT NULL CHECK (status IN ('pending','processing','succeeded','failed')),
    received_at BIGINT NOT NULL,
    next_attempt_at BIGINT NOT NULL,
    lease_until BIGINT NOT NULL DEFAULT 0,
    attempts BIGINT NOT NULL DEFAULT 0,
    last_error VARCHAR(40) NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS ix_skill_webhook_deliveries_due
    ON skill_webhook_deliveries (status, next_attempt_at, received_at);
CREATE INDEX IF NOT EXISTS ix_skill_webhook_deliveries_source
    ON skill_webhook_deliveries (source_id, received_at);

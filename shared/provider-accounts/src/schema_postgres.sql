-- Owner-local additive schema. Executed ONLY by an explicit migration preparer.
-- The Hand's runtime never self-creates or imports the Panel database.
CREATE TABLE IF NOT EXISTS account_schema_version (
    version INTEGER PRIMARY KEY CHECK (version = 1)
);
INSERT INTO account_schema_version (version) VALUES (1) ON CONFLICT DO NOTHING;

CREATE TABLE IF NOT EXISTS account_ownership_state (
    id SMALLINT PRIMARY KEY CHECK (id = 1),
    active BOOLEAN NOT NULL DEFAULT FALSE,
    generation BIGINT NOT NULL CHECK (generation >= 0)
);
INSERT INTO account_ownership_state(id,active,generation) VALUES (1,FALSE,0)
    ON CONFLICT DO NOTHING;

CREATE TABLE IF NOT EXISTS owner_accounts (
    id VARCHAR(36) NOT NULL PRIMARY KEY,
    alias VARCHAR(128) NOT NULL UNIQUE,
    revision BIGINT NOT NULL CHECK (revision > 0),
    enabled BOOLEAN NOT NULL,
    public_json TEXT NOT NULL,
    encrypted_credential TEXT NOT NULL CHECK (length(encrypted_credential) > 0)
);
CREATE INDEX IF NOT EXISTS ix_owner_accounts_enabled ON owner_accounts(enabled);

-- Only GitHub/GitLab use this table; explicit migration must populate the
-- initial row from the legacy policy before enabling owner-local enforcement.
CREATE TABLE IF NOT EXISTS git_runtime_policy (
    id SMALLINT PRIMARY KEY CHECK (id = 1),
    revision BIGINT NOT NULL CHECK (revision > 0),
    local_first_guidance BOOLEAN NOT NULL,
    local_git_transport_enabled BOOLEAN NOT NULL,
    remote_source_mutations_enabled BOOLEAN NOT NULL
);

CREATE TABLE IF NOT EXISTS signoz_alert_policy (
    id SMALLINT PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL CHECK (revision > 0),
    grants_json TEXT NOT NULL
);

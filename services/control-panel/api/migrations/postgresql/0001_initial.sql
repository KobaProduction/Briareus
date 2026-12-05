-- Control Panel native baseline. One logical migration, dialect-specific DDL.
CREATE TABLE browser_runtime_settings (
	id SERIAL NOT NULL,
	external_enabled BOOLEAN NOT NULL,
	external_mcp_url VARCHAR(2048) NOT NULL,
	call_timeout_seconds INTEGER NOT NULL,
	auto_disconnect_enabled BOOLEAN NOT NULL,
	idle_timeout_seconds INTEGER NOT NULL,
	profile_dir_name VARCHAR(128) NOT NULL,
	encrypted_extension_token TEXT NOT NULL,
	PRIMARY KEY (id)
);

CREATE TABLE cached_snapshots (
	key VARCHAR(256) NOT NULL,
	category VARCHAR(64) NOT NULL,
	parameters_json TEXT NOT NULL,
	payload_json TEXT NOT NULL,
	refresh_after_seconds INTEGER NOT NULL,
	status VARCHAR(32) NOT NULL,
	updated_at TIMESTAMP WITHOUT TIME ZONE,
	attempted_at TIMESTAMP WITHOUT TIME ZONE,
	error_type VARCHAR(256) NOT NULL,
	error_message TEXT NOT NULL,
	created_at TIMESTAMP WITHOUT TIME ZONE NOT NULL,
	PRIMARY KEY (key)
);

CREATE INDEX ix_cached_snapshots_attempted_at ON cached_snapshots (attempted_at);

CREATE INDEX ix_cached_snapshots_category ON cached_snapshots (category);

CREATE INDEX ix_cached_snapshots_status ON cached_snapshots (status);

CREATE INDEX ix_cached_snapshots_updated_at ON cached_snapshots (updated_at);

CREATE TABLE coolify_accounts (
	id VARCHAR(36) NOT NULL,
	alias VARCHAR(128) NOT NULL,
	auth_type VARCHAR(32) NOT NULL,
	base_url VARCHAR(2048) NOT NULL,
	verify_tls BOOLEAN NOT NULL,
	ca_cert_pem TEXT NOT NULL,
	enabled BOOLEAN NOT NULL,
	encrypted_credential TEXT NOT NULL,
	created_at TIMESTAMP WITHOUT TIME ZONE NOT NULL,
	updated_at TIMESTAMP WITHOUT TIME ZONE NOT NULL,
	PRIMARY KEY (id)
);

CREATE UNIQUE INDEX ix_coolify_accounts_alias ON coolify_accounts (alias);

CREATE INDEX ix_coolify_accounts_enabled ON coolify_accounts (enabled);

CREATE TABLE github_accounts (
	id VARCHAR(36) NOT NULL,
	alias VARCHAR(128) NOT NULL,
	auth_type VARCHAR(32) NOT NULL,
	app_id VARCHAR(512) NOT NULL,
	enabled BOOLEAN NOT NULL,
	encrypted_credential TEXT NOT NULL,
	created_at TIMESTAMP WITHOUT TIME ZONE NOT NULL,
	updated_at TIMESTAMP WITHOUT TIME ZONE NOT NULL,
	PRIMARY KEY (id)
);

CREATE UNIQUE INDEX ix_github_accounts_alias ON github_accounts (alias);

CREATE INDEX ix_github_accounts_enabled ON github_accounts (enabled);

CREATE TABLE github_runtime_settings (
	id SERIAL NOT NULL,
	local_first_guidance BOOLEAN NOT NULL,
	local_git_transport_enabled BOOLEAN NOT NULL,
	remote_source_mutations_enabled BOOLEAN NOT NULL,
	PRIMARY KEY (id)
);

CREATE TABLE gitlab_accounts (
	id VARCHAR(36) NOT NULL,
	alias VARCHAR(128) NOT NULL,
	auth_type VARCHAR(32) NOT NULL,
	base_url VARCHAR(2048) NOT NULL,
	verify_tls BOOLEAN NOT NULL,
	ca_cert_pem TEXT NOT NULL,
	enabled BOOLEAN NOT NULL,
	encrypted_credential TEXT NOT NULL,
	created_at TIMESTAMP WITHOUT TIME ZONE NOT NULL,
	updated_at TIMESTAMP WITHOUT TIME ZONE NOT NULL,
	PRIMARY KEY (id)
);

CREATE UNIQUE INDEX ix_gitlab_accounts_alias ON gitlab_accounts (alias);

CREATE INDEX ix_gitlab_accounts_enabled ON gitlab_accounts (enabled);

CREATE TABLE gitlab_runtime_settings (
	id SERIAL NOT NULL,
	local_first_guidance BOOLEAN NOT NULL,
	local_git_transport_enabled BOOLEAN NOT NULL,
	remote_source_mutations_enabled BOOLEAN NOT NULL,
	PRIMARY KEY (id)
);

CREATE TABLE grafana_accounts (
	id VARCHAR(36) NOT NULL,
	alias VARCHAR(128) NOT NULL,
	auth_type VARCHAR(32) NOT NULL,
	base_url VARCHAR(2048) NOT NULL,
	verify_tls BOOLEAN NOT NULL,
	ca_cert_pem TEXT NOT NULL,
	enabled BOOLEAN NOT NULL,
	encrypted_credential TEXT NOT NULL,
	created_at TIMESTAMP WITHOUT TIME ZONE NOT NULL,
	updated_at TIMESTAMP WITHOUT TIME ZONE NOT NULL,
	PRIMARY KEY (id)
);

CREATE UNIQUE INDEX ix_grafana_accounts_alias ON grafana_accounts (alias);

CREATE INDEX ix_grafana_accounts_enabled ON grafana_accounts (enabled);

CREATE TABLE grafana_runtime_settings (
	id SERIAL NOT NULL,
	enabled_categories_json TEXT NOT NULL,
	writes_enabled BOOLEAN NOT NULL,
	revision INTEGER NOT NULL,
	PRIMARY KEY (id)
);

CREATE TABLE invocations (
	id VARCHAR(36) NOT NULL,
	request_id VARCHAR(128) NOT NULL,
	module VARCHAR(64) NOT NULL,
	tool VARCHAR(256) NOT NULL,
	account_id VARCHAR(128) NOT NULL,
	provider VARCHAR(32) NOT NULL,
	status VARCHAR(16) NOT NULL,
	duration_ms FLOAT NOT NULL,
	error_type VARCHAR(256) NOT NULL,
	arguments_json TEXT NOT NULL,
	result_json TEXT NOT NULL,
	error_message TEXT NOT NULL,
	occurred_at TIMESTAMP WITHOUT TIME ZONE NOT NULL,
	PRIMARY KEY (id)
);

CREATE INDEX ix_invocations_account_id ON invocations (account_id);

CREATE INDEX ix_invocations_module ON invocations (module);

CREATE INDEX ix_invocations_occurred_at ON invocations (occurred_at);

CREATE INDEX ix_invocations_provider ON invocations (provider);

CREATE INDEX ix_invocations_request_id ON invocations (request_id);

CREATE INDEX ix_invocations_status ON invocations (status);

CREATE INDEX ix_invocations_tool ON invocations (tool);

CREATE TABLE management_config (
	id SERIAL NOT NULL,
	logging_enabled BOOLEAN NOT NULL,
	logging_capture_payloads BOOLEAN NOT NULL,
	logging_retention_days INTEGER NOT NULL,
	logging_max_records INTEGER NOT NULL,
	maintenance_interval_minutes INTEGER NOT NULL,
	PRIMARY KEY (id)
);

CREATE TABLE mcp_runtime_settings (
	id SERIAL NOT NULL,
	call_timeout_seconds INTEGER NOT NULL,
	PRIMARY KEY (id)
);

CREATE TABLE runtime_settings (
	id SERIAL NOT NULL,
	terminal_max_concurrent_processes INTEGER NOT NULL,
	terminal_max_exec_timeout_seconds INTEGER NOT NULL,
	terminal_max_job_runtime_seconds INTEGER NOT NULL,
	PRIMARY KEY (id)
);

CREATE TABLE signoz_accounts (
	id VARCHAR(36) NOT NULL,
	alias VARCHAR(128) NOT NULL,
	auth_type VARCHAR(32) NOT NULL,
	base_url VARCHAR(2048) NOT NULL,
	verify_tls BOOLEAN NOT NULL,
	ca_cert_pem TEXT NOT NULL,
	enabled BOOLEAN NOT NULL,
	encrypted_credential TEXT NOT NULL,
	created_at TIMESTAMP WITHOUT TIME ZONE NOT NULL,
	updated_at TIMESTAMP WITHOUT TIME ZONE NOT NULL,
	PRIMARY KEY (id)
);

CREATE UNIQUE INDEX ix_signoz_accounts_alias ON signoz_accounts (alias);

CREATE INDEX ix_signoz_accounts_enabled ON signoz_accounts (enabled);

INSERT INTO grafana_runtime_settings (id, enabled_categories_json, writes_enabled, revision) VALUES (1, '["Alerting","Connection","Dashboard","Datasources","Navigation","Prometheus","RunPanelQuery","Search"]', FALSE, 1);

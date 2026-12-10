-- Historical owner state has moved to independent Hands and Skills Manager.
-- This revision runs only after exact 0008 schema validation, inside the
-- existing PostgreSQL advisory lock or SQLite IMMEDIATE transaction.
-- Cached snapshots and schema metadata are intentionally preserved.
DROP TABLE skill_revisions;
DROP TABLE skill_sources;
DROP TABLE browser_runtime_settings;
DROP TABLE coolify_accounts;
DROP TABLE github_accounts;
DROP TABLE github_runtime_settings;
DROP TABLE gitlab_accounts;
DROP TABLE gitlab_runtime_settings;
DROP TABLE grafana_accounts;
DROP TABLE grafana_runtime_settings;
DROP TABLE runtime_settings;
DROP TABLE signoz_accounts;
DROP TABLE signoz_runtime_settings;

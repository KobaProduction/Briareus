-- Verified forward cleanup: public MCP audit is Gateway-owned.
-- Both legacy tables have no runtime readers/writers in Panel API v1.
-- Execute only after exact 0007 schema validation, under the existing
-- PostgreSQL advisory lock / SQLite immediate transaction.
DROP TABLE invocations;
DROP TABLE management_config;

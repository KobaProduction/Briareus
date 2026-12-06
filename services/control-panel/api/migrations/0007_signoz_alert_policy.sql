CREATE TABLE signoz_runtime_settings (
    id INTEGER NOT NULL PRIMARY KEY,
    grants_json TEXT NOT NULL,
    revision INTEGER NOT NULL
);
INSERT INTO signoz_runtime_settings (id, grants_json, revision) VALUES (1, '[]', 1);

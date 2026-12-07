CREATE TABLE tool_policy (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, policy_json TEXT NOT NULL, legacy_snapshot_json TEXT);

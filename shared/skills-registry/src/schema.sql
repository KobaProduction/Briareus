-- One authoritative current library per GitHub source. No revision or draft tables.
CREATE TABLE skill_sources (
    id VARCHAR(64) NOT NULL PRIMARY KEY,
    generation BIGINT NOT NULL,
    active_revision VARCHAR(64) NOT NULL,
    metadata_json TEXT NOT NULL,
    snapshot_json TEXT NOT NULL DEFAULT ''
);
CREATE TABLE skills_manager_schema(version VARCHAR(32) NOT NULL PRIMARY KEY);
INSERT INTO skills_manager_schema(version) VALUES ('0002_current');

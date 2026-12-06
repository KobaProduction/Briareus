-- Separate mutable source metadata from immutable approved/candidate snapshots.
CREATE TABLE skill_sources (
    id VARCHAR(64) NOT NULL PRIMARY KEY,
    generation BIGINT NOT NULL,
    active_revision VARCHAR(64) NOT NULL,
    metadata_json TEXT NOT NULL
);
CREATE TABLE skill_revisions (
    id VARCHAR(129) NOT NULL PRIMARY KEY,
    source_id VARCHAR(64) NOT NULL,
    digest VARCHAR(64) NOT NULL,
    snapshot_json TEXT NOT NULL
);
CREATE INDEX ix_skill_revisions_source_id ON skill_revisions (source_id);

CREATE TABLE skills_manager_schema (
    version VARCHAR(32) NOT NULL PRIMARY KEY
);
INSERT INTO skills_manager_schema(version) VALUES ('0001_registry');

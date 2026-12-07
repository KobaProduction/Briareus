-- Additive owner-local policy extension. Registry schema 0001 remains unchanged.
CREATE TABLE skill_delegation (
    id INTEGER NOT NULL PRIMARY KEY CHECK (id = 1),
    version INTEGER NOT NULL CHECK (version = 1),
    state_json TEXT NOT NULL
);
INSERT INTO skill_delegation(id,version,state_json)
VALUES (1,1,'{"generation":0,"clients":[],"events":[]}');

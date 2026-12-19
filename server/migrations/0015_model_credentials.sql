-- The local file owns configuration. Credential ids are random, never derived from secrets.
CREATE TABLE model_credentials (
    id TEXT PRIMARY KEY NOT NULL,
    secret_json TEXT NOT NULL CHECK(json_valid(secret_json))
);

-- A pending digest identifies our own file if interrupted between rename and finalization.
CREATE TABLE model_file_state (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    pending_digest TEXT,
    completed INTEGER NOT NULL DEFAULT 0 CHECK(completed IN (0, 1)),
    CHECK(completed = 0 OR pending_digest IS NULL)
);
INSERT INTO model_file_state(singleton) VALUES (1);

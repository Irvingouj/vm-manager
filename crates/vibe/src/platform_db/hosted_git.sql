-- The namespace survives a restart and separates independent installations
-- sharing a data directory. Within it the Application id names the bare repo.
CREATE TABLE hosted_git_store (
    -- Zero is the installation. Positive keys are immutable Application ids.
    scope bigint PRIMARY KEY DEFAULT 0 CHECK (scope >= 0),
    bound boolean NOT NULL DEFAULT false,
    drained boolean NOT NULL DEFAULT false CHECK (NOT drained OR (scope > 0 AND bound)),
    namespace text NOT NULL CHECK (namespace ~ '^[0-9a-f]{32}$'),
    external_revision bigint CHECK (scope = 0 AND external_revision > 0 OR external_revision IS NULL),
    external_snapshot bytea,
    CHECK ((external_revision IS NULL) = (external_snapshot IS NULL))
);

-- An explicit removal leaves a disabled row. Only an Application
-- which has never been bound can accept hosted writes.
CREATE TABLE external_git_bindings (
    application_id bigint PRIMARY KEY REFERENCES applications(id) ON DELETE CASCADE,
    repository text,
    generation text NOT NULL
);

CREATE TABLE hosted_git_pushes (
    seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    application_id bigint NOT NULL REFERENCES applications(id) ON DELETE CASCADE,
    git_commit text NOT NULL CHECK (git_commit ~ '^[0-9a-f]{40}$'),
    pushed_by text NOT NULL,
    pushed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    receipt text NOT NULL UNIQUE,
    -- Native Git has no tool request id. A successful tool publication
    -- keeps its retry identity for the lifetime of its audit row.
    request_id text UNIQUE,
    request_digest text,
    CHECK ((request_id IS NULL) = (request_digest IS NULL)),
    -- Only the checksum of the incremental pack needed for recovery.
    -- A repeated tip or a reset to existing objects needs no new pack.
    new_pack text CHECK (new_pack ~ '^[0-9a-f]{40}$'),
    external_repository text,
    external_generation text,
    CHECK ((external_repository IS NULL) = (external_generation IS NULL)),
    CHECK (external_repository IS NULL OR new_pack IS NULL),
    UNIQUE (application_id, git_commit, pushed_by, receipt)
);
CREATE INDEX hosted_git_latest ON hosted_git_pushes(application_id, seq DESC);

ALTER TABLE versions ADD COLUMN hosted_receipt text,
    ADD FOREIGN KEY (application_id, git_commit, created_by, hosted_receipt)
        REFERENCES hosted_git_pushes(application_id, git_commit, pushed_by, receipt);

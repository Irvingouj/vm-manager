-- The namespace survives a restart and separates independent installations
-- sharing a data directory. Within it the Application id names the bare repo.
CREATE TABLE hosted_git_store (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    namespace text NOT NULL CHECK (namespace ~ '^[0-9a-f]{32}$')
);

CREATE TABLE hosted_git_pushes (
    seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    application_id bigint NOT NULL REFERENCES applications(id) ON DELETE CASCADE,
    git_commit text NOT NULL CHECK (git_commit ~ '^[0-9a-f]{40}$'),
    pushed_by text NOT NULL,
    pushed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    receipt text NOT NULL UNIQUE,
    -- Only the checksum of the incremental pack needed for recovery.
    -- A repeated tip or a reset to existing objects needs no new pack.
    new_pack text CHECK (new_pack ~ '^[0-9a-f]{40}$'),
    UNIQUE (application_id, git_commit, pushed_by, receipt)
);
CREATE INDEX hosted_git_latest ON hosted_git_pushes(application_id, seq DESC);

ALTER TABLE versions ADD COLUMN hosted_receipt text,
    ADD FOREIGN KEY (application_id, git_commit, created_by, hosted_receipt)
        REFERENCES hosted_git_pushes(application_id, git_commit, pushed_by, receipt);

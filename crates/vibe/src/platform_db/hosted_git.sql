-- One self-contained pack per distinct tip. A force push cannot make a
-- Version's source disappear. Application deletion owns final cleanup.
CREATE TABLE hosted_git_packs (
    application_id bigint NOT NULL REFERENCES applications(id) ON DELETE CASCADE,
    git_commit text NOT NULL CHECK (git_commit ~ '^[0-9a-f]{40}$'),
    pack bytea NOT NULL CHECK (octet_length(pack) BETWEEN 32 AND 5242880),
    PRIMARY KEY (application_id, git_commit)
);

CREATE TABLE hosted_git_pushes (
    seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    application_id bigint NOT NULL,
    git_commit text NOT NULL,
    pushed_by text NOT NULL,
    pushed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    receipt text NOT NULL UNIQUE,
    FOREIGN KEY (application_id, git_commit)
        REFERENCES hosted_git_packs(application_id, git_commit) ON DELETE CASCADE,
    UNIQUE (application_id, git_commit, pushed_by, receipt)
);
CREATE INDEX hosted_git_latest ON hosted_git_pushes(application_id, seq DESC);

ALTER TABLE versions ADD COLUMN hosted_receipt text,
    ADD FOREIGN KEY (application_id, git_commit, created_by, hosted_receipt)
        REFERENCES hosted_git_pushes(application_id, git_commit, pushed_by, receipt);

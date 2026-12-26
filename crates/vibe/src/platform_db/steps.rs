//! The platform database's structure, as numbered steps kept in the
//! program and recorded in the database (table `structure_steps`).
//!
//! At start the program applies every step the database has not had yet,
//! each in a transaction of its own, so a step is applied whole or not at
//! all. Every such transaction first takes a transaction-level advisory
//! lock, so two programs starting at once on one platform database take
//! turns: the second finds the step recorded and goes on. A database that
//! records a step this program does not know was written by a newer
//! program, and start-up fails with a message saying so.
//!
//! Adding a table later is adding a step at the end of [`STEPS`]. A step
//! once released is never changed.

use crate::platform_db::Client;

use super::{DbError, Pool};

/// One step of the structure.
#[derive(Debug)]
pub struct Step {
    /// 1, 2, 3, ... in order, no gaps.
    pub number: i32,
    /// What it does, in a few words; recorded with it.
    pub name: &'static str,
    /// Statements run in the step's transaction.
    pub sql: &'static str,
}

/// The structure this program expects, oldest step first.
pub const STEPS: &[Step] = &[
    Step {
        number: 1,
        name: "applications, contributors and versions",
        sql: "
        CREATE TABLE applications (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            name text NOT NULL UNIQUE,
            description text,
            created_by text NOT NULL,
            created_at timestamptz NOT NULL DEFAULT now(),
            -- The number of the serving Version; null before the first.
            serving_version integer
        );
        CREATE TABLE contributors (
            -- The order Contributors were added in.
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            application_id bigint NOT NULL REFERENCES applications (id),
            user_id text NOT NULL,
            added_at timestamptz NOT NULL DEFAULT now(),
            UNIQUE (application_id, user_id)
        );
        CREATE TABLE versions (
            application_id bigint NOT NULL REFERENCES applications (id),
            number integer NOT NULL CHECK (number > 0),
            bundle text NOT NULL,
            bundle_sha256 text NOT NULL,
            declared_access jsonb NOT NULL,
            git_commit text NOT NULL,
            created_by text NOT NULL,
            created_at timestamptz NOT NULL DEFAULT now(),
            PRIMARY KEY (application_id, number)
        );
        ALTER TABLE applications
            ADD FOREIGN KEY (id, serving_version) REFERENCES versions (application_id, number);
    ",
    },
    Step {
        number: 2,
        name: "resources, grants and the operation log",
        sql: "
        CREATE TABLE resources (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            name text NOT NULL UNIQUE,
            kind text NOT NULL,
            description text NOT NULL,
            owner text NOT NULL,
            contact text NOT NULL,
            -- Where the database is and its logins, in the form
            -- resources::Sealed writes; read by nothing else.
            connection bytea NOT NULL,
            created_by text NOT NULL,
            created_at timestamptz NOT NULL DEFAULT now()
        );
        -- Rises with every write of a Grant, taken under the row's lock, so
        -- the program's memory keeps the latest whatever order writes
        -- report back in.
        CREATE SEQUENCE grant_revisions;
        CREATE TABLE grants (
            resource_id bigint NOT NULL REFERENCES resources (id),
            group_name text NOT NULL,
            access text NOT NULL CHECK (access IN ('structure', 'read', 'write')),
            revision bigint NOT NULL,
            PRIMARY KEY (resource_id, group_name)
        );
        CREATE TABLE operation_log (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            time timestamptz NOT NULL DEFAULT now(),
            request text,
            user_id text,
            application text NOT NULL,
            version integer NOT NULL,
            resource text NOT NULL,
            operation text NOT NULL,
            -- Without its values (crate::statement).
            statement text NOT NULL,
            outcome text NOT NULL
                CHECK (outcome IN ('allowed', 'refused', 'failed', 'unfinished')),
            reason text,
            error text,
            rows bigint,
            duration_ms bigint
        );
    ",
    },
    Step {
        number: 3,
        name: "own databases, migrations of versions, actors in the operation log",
        sql: "
        -- An Application's own database (crate::own_db): its roles'
        -- passwords, chosen once, before the roles exist; `ready` once the
        -- database and its privileges are set up. Read by nothing else.
        CREATE TABLE own_databases (
            application_id bigint PRIMARY KEY REFERENCES applications (id),
            owner_password text NOT NULL,
            runtime_password text NOT NULL,
            ready boolean NOT NULL DEFAULT false,
            created_at timestamptz NOT NULL DEFAULT now()
        );
        -- A Version's migrations, as its record shows them: [{name, sha256}].
        ALTER TABLE versions ADD COLUMN migrations jsonb NOT NULL DEFAULT '[]';
        ALTER TABLE operation_log
            ALTER COLUMN resource DROP NOT NULL,
            ADD COLUMN actor text NOT NULL DEFAULT 'user'
                CHECK (actor IN ('user', 'application')),
            ADD COLUMN own_database boolean NOT NULL DEFAULT false;
        -- Only the platform's role connects to the platform database, not
        -- the roles of Applications' own databases. Without effect (a
        -- warning) when the platform's role does not own it.
        DO $$ BEGIN
            EXECUTE format('REVOKE ALL ON DATABASE %I FROM PUBLIC', current_database());
        END $$;
    ",
    },
    Step {
        number: 4,
        name: "transactions in the operation log",
        sql: "
        -- The id of the transaction a statement ran in, or that a `begin`,
        -- `commit` or `rollback` was of; null otherwise. The id Application
        -- code holds, which works only inside the request that began it.
        ALTER TABLE operation_log ADD COLUMN transaction_id text;
    ",
    },
    Step {
        number: 5,
        name: "the platform's own role of each own database",
        sql: "
        -- Three roles per own database (ADR 0017): the platform's own role
        -- for it, whose password is kept here; the migration role, which
        -- has no password kept anywhere (a fresh one each time it is let in
        -- to apply migrations); the runtime role as before. `form`: the
        -- form of the platform's part of the own database the program last
        -- brought it to (crate::own_db); 1 is the form before this step.
        ALTER TABLE own_databases
            ADD COLUMN platform_password text,
            ADD COLUMN form integer NOT NULL DEFAULT 1,
            ALTER COLUMN owner_password DROP NOT NULL;
    ",
    },
    Step {
        number: 6,
        name: "what each own database's structure and capture were",
        sql: "
        -- What the structure and the capture of each own database's tables
        -- were when the last Version's migrations ended, or when the
        -- platform last compared and put the capture back (crate::own_db;
        -- blackbox/CONTRACT.md, \"What something else changed\"): a digest
        -- per table, {\"<schema>.<table>\": \"<hex>\"}. `pending`: what they
        -- are once the migrations being applied are committed, written just
        -- before that commit; `pending_record` the digest of the own
        -- database's record of migrations with them, by which the next
        -- comparison knows whether the commit was made.
        CREATE TABLE own_database_states (
            application_id bigint PRIMARY KEY REFERENCES applications (id),
            tables jsonb NOT NULL,
            pending jsonb,
            pending_record text
        );
        -- The platform's own entries: what it found changed outside its
        -- transactions (`capture-check`).
        ALTER TABLE operation_log
            DROP CONSTRAINT operation_log_actor_check,
            ADD CONSTRAINT operation_log_actor_check
                CHECK (actor IN ('user', 'application', 'platform'));
    ",
    },
    Step {
        number: 7,
        name: "the Change history",
        sql: "
        -- The Change history of every Application's own database (ADR 0017,
        -- second slice; blackbox/CONTRACT.md, \"The Change history in the
        -- platform database\"), shipped from each own database's outbox
        -- (crate::own_db::relay). `id` is the change's id in the outbox,
        -- which increases per own database; a change shipped twice is kept
        -- once. `json_nulls`: which `json` and `jsonb` columns of `old` and
        -- `new` held JSON null rather than SQL null, as the capture saw it.
        CREATE TABLE change_history (
            application text NOT NULL,
            id bigint NOT NULL,
            at timestamptz NOT NULL,
            schema_name text NOT NULL,
            table_name text NOT NULL,
            kind text NOT NULL,
            key jsonb,
            old jsonb,
            new jsonb,
            changed jsonb,
            user_id text NOT NULL,
            actor text NOT NULL,
            request text,
            migration text,
            structure jsonb,
            json_nulls jsonb,
            CONSTRAINT change_history_application_id UNIQUE (application, id)
        );
        -- A table's changes, newest first.
        CREATE INDEX change_history_table
            ON change_history (application, schema_name, table_name, id);
        -- One row's changes, newest first: by the hash of its key, since a
        -- key may be longer than a btree entry may be. The reader compares
        -- the key itself too.
        CREATE INDEX change_history_row
            ON change_history (application, schema_name, table_name,
                               jsonb_hash_extended(key, 0), id);
        -- A table's changes of structure, which are in every row's history.
        CREATE INDEX change_history_structure
            ON change_history (application, schema_name, table_name, id)
            WHERE kind = 'structure';
    ",
    },
    Step {
        number: 8,
        name: "tool credentials",
        sql: "
        -- The tool's credentials (crate::tool_credentials; blackbox/
        -- CONTRACT.md, \"The tool\"), each kept only as the SHA-256 of its
        -- text: what is here signs nobody in. The User and the Groups are
        -- those of the moment it was made, in the order first stated. A row
        -- is deleted when its credential is signed out; expired rows are
        -- deleted whenever a credential is made.
        CREATE TABLE tool_credentials (
            digest bytea PRIMARY KEY CHECK (length(digest) = 32),
            user_id text NOT NULL,
            groups text[] NOT NULL,
            created_at timestamptz NOT NULL DEFAULT now(),
            expires_at timestamptz NOT NULL
        );
        CREATE INDEX tool_credentials_expires ON tool_credentials (expires_at);
        -- The Applications a User contributes to (GET /v1/applications).
        CREATE INDEX contributors_user ON contributors (user_id);
    ",
    },
    Step {
        number: 9,
        name: "at most 16 live tool credentials a User",
        sql: "
        -- The order credentials were made in, so that a User's seventeenth
        -- ends the one made longest ago (crate::tool_credentials), and the
        -- lookup of a User's live ones.
        ALTER TABLE tool_credentials ADD COLUMN made bigint GENERATED ALWAYS AS IDENTITY;
        CREATE INDEX tool_credentials_user ON tool_credentials (user_id, made);
    ",
    },
    Step {
        number: 10,
        name: "pulls of a structure in the operation log",
        sql: "
        -- A pull of a Resource's structure (crate::structure; blackbox/
        -- CONTRACT.md, \"Pulling a Resource's structure\") is no
        -- Application's operation and sends no statement of its own: its
        -- entry has `application`, `version` and `statement` null.
        ALTER TABLE operation_log
            ALTER COLUMN application DROP NOT NULL,
            ALTER COLUMN version DROP NOT NULL,
            ALTER COLUMN statement DROP NOT NULL;
    ",
    },
    Step {
        number: 11,
        name: "the structures a version was built against",
        sql: "
        -- The fingerprint of each shared structure a Version was built
        -- against, as sent (blackbox/CONTRACT.md, \"Deploying: On the
        -- platform's API\"): {\"<resource>\": \"sha256:<hex>\"}. A Version
        -- sent before this step has none.
        ALTER TABLE versions ADD COLUMN structures jsonb NOT NULL DEFAULT '{}';
    ",
    },
    Step {
        number: 12,
        name: "going back, and the applications' logs",
        sql: "
        -- Which Version serves can now go down as well as up (going back,
        -- blackbox/CONTRACT.md \"Versions, going back, and logs\"): every
        -- change of serving_version adds one to serving_generation, under
        -- the row's lock, so the program's memory follows the latest change
        -- whatever order changes report back in (crate::registry).
        ALTER TABLE applications ADD COLUMN serving_generation bigint NOT NULL DEFAULT 0;
        -- One entry for each request an Application's code was given
        -- (crate::app_logs). Written by one writer, so `id` grows in the
        -- order entries became readable: it is the cursor. The newest 5,000
        -- of an Application are kept (at most 5,100 between trims). Keyed
        -- by the Application's id, and gone with it.
        CREATE TABLE log_entries (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            application_id bigint NOT NULL REFERENCES applications (id) ON DELETE CASCADE,
            version integer NOT NULL,
            made_at timestamptz NOT NULL,
            request text NOT NULL,
            user_id text NOT NULL,
            method text NOT NULL,
            path text NOT NULL,
            status integer NOT NULL,
            -- [ { level, message, loading } ], in order: what the script
            -- printed while it was loaded for the request, then the request's
            -- own lines.
            printed jsonb NOT NULL,
            -- [ \"<message and stack>\" ], in order.
            uncaught jsonb NOT NULL,
            truncated boolean NOT NULL,
            dropped_before bigint NOT NULL
        );
        CREATE INDEX log_entries_application ON log_entries (application_id, id);
    ",
    },
    Step {
        number: 13,
        name: "users, sessions and one-time codes",
        sql: "
        -- OIDC sign-in (crate::oidc; blackbox/CONTRACT.md, \"Sign-in and
        -- sessions\"). A User's record, made at their first sign-in: the
        -- `sub` as `id`; `name` and `email` brought up to date at each
        -- sign-in and renewal.
        CREATE TABLE users (
            id text PRIMARY KEY,
            name text,
            email text,
            first_sign_in timestamptz NOT NULL DEFAULT now(),
            updated_at timestamptz NOT NULL DEFAULT now()
        );
        -- A platform session, kept only as the SHA-256 of its cookie's
        -- value; its Groups as last read; its refresh token sealed
        -- (crate::credentials::seal), null when the sign-in brought none. At most
        -- 20 a User (crate::oidc::sessions).
        CREATE TABLE sessions (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            digest bytea NOT NULL UNIQUE CHECK (length(digest) = 32),
            user_id text NOT NULL REFERENCES users (id),
            groups text[] NOT NULL,
            refresh_token bytea,
            started_at timestamptz NOT NULL DEFAULT now(),
            renewed_at timestamptz NOT NULL DEFAULT now(),
            ends_at timestamptz NOT NULL
        );
        CREATE INDEX sessions_user ON sessions (user_id, id);
        -- Every ended session is deleted whenever anyone signs in.
        CREATE INDEX sessions_ends ON sessions (ends_at);
        -- An Application's session, made from a platform session and ended
        -- with it: the SHA-256 of its cookie's value, valid on that
        -- Application only.
        CREATE TABLE application_sessions (
            digest bytea PRIMARY KEY CHECK (length(digest) = 32),
            session_id bigint NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
            application text NOT NULL
        );
        CREATE INDEX application_sessions_session
            ON application_sessions (session_id, application);
        -- A one-time code of step 4: the SHA-256 of the code and of the
        -- step-1 cookie's value it is bound to. Deleted by the first
        -- request that shows it.
        CREATE TABLE session_codes (
            digest bytea PRIMARY KEY CHECK (length(digest) = 32),
            session_id bigint NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
            application text NOT NULL,
            state_digest bytea NOT NULL CHECK (length(state_digest) = 32),
            made_at timestamptz NOT NULL DEFAULT now()
        );
        CREATE INDEX session_codes_made ON session_codes (made_at);
    ",
    },
    Step {
        number: 14,
        name: "the OIDC connection, the setup credential, the tool's sign-ins",
        sql: "
        -- OIDC as a connection (crate::oidc::connection; blackbox/
        -- CONTRACT.md, \"The tool signs in through the browser, and OIDC is
        -- connected from the tool\"; ADR 0018). One row at most. The client
        -- secret is sealed (AES-256-GCM, a key made from VIBE_SECRET_KEY for
        -- this use alone): this table alone gives no secret.
        CREATE TABLE oidc_connection (
            id integer PRIMARY KEY CHECK (id = 1),
            issuer text NOT NULL,
            client_id text NOT NULL,
            client_secret bytea NOT NULL,
            groups_claim text NOT NULL,
            scopes text[] NOT NULL,
            administrators_group text NOT NULL,
            connected_at timestamptz NOT NULL DEFAULT now(),
            connected_by text NOT NULL,
            -- One more at each connection, under the row's lock: the
            -- running program takes a connection only over an older one.
            generation bigint NOT NULL DEFAULT 1
        );
        -- The setup credential (crate::setup): only its SHA-256, and when it
        -- ends. `vibe setup` deletes every row before it makes one, so there
        -- is one at most.
        CREATE TABLE setup_credentials (
            digest bytea PRIMARY KEY CHECK (length(digest) = 32),
            expires_at timestamptz NOT NULL
        );
        -- A sign-in of the tool awaiting an answer (crate::oidc::tool),
        -- made only once someone has signed in at the provider: the
        -- SHA-256 of the page's `sign_in` value, of the browser's cookie of
        -- the sign-in address, the challenge (32 bytes), the port, the
        -- machine's name, who signed in, their Groups, their refresh token
        -- sealed, the wrong check codes typed, and the SHA-256 of the
        -- grant once confirmed with a port. At most 5 a User; every one
        -- older than 10 minutes is deleted whenever one is made.
        CREATE TABLE tool_sign_ins (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            digest bytea NOT NULL UNIQUE CHECK (length(digest) = 32),
            browser bytea NOT NULL CHECK (length(browser) = 32),
            challenge bytea NOT NULL CHECK (length(challenge) = 32),
            port integer CHECK (port BETWEEN 1024 AND 65535),
            machine text NOT NULL,
            user_id text NOT NULL,
            name text,
            email text,
            groups text[] NOT NULL,
            refresh_token bytea,
            wrong_codes integer NOT NULL DEFAULT 0,
            confirmed boolean NOT NULL DEFAULT false,
            grant_digest bytea CHECK (length(grant_digest) = 32),
            made_at timestamptz NOT NULL DEFAULT now()
        );
        CREATE INDEX tool_sign_ins_user ON tool_sign_ins (user_id, id);
        CREATE INDEX tool_sign_ins_challenge ON tool_sign_ins (challenge);
        CREATE INDEX tool_sign_ins_made ON tool_sign_ins (made_at);
        -- A tool credential made by a sign-in through the browser is renewed
        -- like a session: its refresh token sealed (bound to its digest),
        -- when it was last renewed.
        ALTER TABLE tool_credentials
            ADD COLUMN refresh_token bytea,
            ADD COLUMN renewed_at timestamptz NOT NULL DEFAULT now(),
            ADD COLUMN from_sign_in boolean NOT NULL DEFAULT false;
    ",
    },
    Step {
        number: 15,
        name: "contributors and sharing",
        sql: "
        -- An Application's two lists (crate::registry; blackbox/CONTRACT.md,
        -- \"Contributors and sharing\"): its Contributors, who may change and
        -- deploy it, and whom it is shared with, who may open it. An entry
        -- names a person (`user`, their id), a Group (`group`) or, shared
        -- with only, every User (`everyone`, with an empty `name`). `id` is
        -- the order entries were added in; an entry added again keeps its
        -- row. Who added it and when are kept; a removal deletes the row.
        -- The bounds (100 Contributors, 1,000 shared with, never no
        -- Contributor) are checked by the program under the Application's
        -- row lock, in the transaction of the change.
        CREATE TABLE application_entries (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            application_id bigint NOT NULL REFERENCES applications (id) ON DELETE CASCADE,
            list text NOT NULL CHECK (list IN ('contributors', 'shared_with')),
            kind text NOT NULL CHECK (kind IN ('user', 'group', 'everyone')),
            name text NOT NULL,
            added_by text NOT NULL,
            added_at timestamptz NOT NULL DEFAULT now(),
            CHECK ((kind = 'everyone') = (name = '')),
            CHECK (kind <> 'everyone' OR list = 'shared_with'),
            -- An entry once; also the index of whether a User is a
            -- Contributor: by the Application, then what an entry names.
            UNIQUE (application_id, kind, name, list)
        );
        -- The generation of the two lists: added to, under the row's lock,
        -- by every change that changes one. The program holds the lists in
        -- memory and keeps the higher generation, so changes at once leave
        -- memory as the database whatever order they report back in.
        ALTER TABLE applications ADD COLUMN lists_generation bigint NOT NULL DEFAULT 0;
        -- The Applications a User contributes to or can open
        -- (GET /v1/applications).
        CREATE INDEX application_entries_named ON application_entries (kind, name);
        -- Today's Contributors become people's entries, each added by the
        -- Application's creator when it was created, in the order they were
        -- added.
        INSERT INTO application_entries (application_id, list, kind, name, added_by, added_at)
            SELECT c.application_id, 'contributors', 'user', c.user_id, a.created_by, a.created_at
            FROM contributors c JOIN applications a ON a.id = c.application_id
            ORDER BY c.id;
        DROP TABLE contributors;
        -- A person named by the email the platform last read of them, letter
        -- case ignored.
        CREATE INDEX users_email ON users (lower(email));
    ",
    },
    Step {
        number: 16,
        name: "disabling an application, its usage, the operation log's filters",
        sql: "
        -- An Application a Platform administrator disabled (blackbox/
        -- CONTRACT.md, \"What Platform administrators see and stop\"): since
        -- when and by whom, both null when it is not disabled. Its own
        -- generation, added to by every disable and enable that changes it,
        -- so that memory keeps the newer state whatever order changes report
        -- back in (as `lists_generation`).
        ALTER TABLE applications
            ADD COLUMN disabled_at timestamptz,
            ADD COLUMN disabled_by text,
            ADD COLUMN disabled_generation bigint NOT NULL DEFAULT 0,
            ADD CHECK ((disabled_at IS NULL) = (disabled_by IS NULL));
        -- How many requests of each User an Application's code was given, by
        -- UTC day. Written by the program every few seconds; rows older than
        -- 30 days are deleted.
        CREATE TABLE application_usage (
            application text NOT NULL,
            day date NOT NULL,
            user_id text NOT NULL,
            requests bigint NOT NULL CHECK (requests >= 0),
            UNIQUE (application, day, user_id)
        );
        CREATE INDEX application_usage_day ON application_usage (day);
        -- The Operation log's filters, each with `id` so that the newest
        -- come first; `outcome` is not indexed (it changes when an entry is
        -- completed, and four values do not narrow).
        CREATE INDEX operation_log_user ON operation_log (user_id, id);
        CREATE INDEX operation_log_application ON operation_log (application, id);
        CREATE INDEX operation_log_resource ON operation_log (resource, id);
        CREATE INDEX operation_log_time ON operation_log (time);
    ",
    },
    Step {
        number: 17,
        name: "the key storage lists' cursors are sealed with",
        sql: "
        -- One row: the key a Storage list's cursor is sealed with (blackbox/
        -- CONTRACT.md, \"Storage: Through the raw interface\"), kept here
        -- so that a cursor outlives a restart. 244 random bits from two
        -- version 4 UUIDs (Postgres's strong random source). Never printed.
        CREATE TABLE storage_cursor_key (
            only_row boolean PRIMARY KEY DEFAULT true CHECK (only_row),
            key bytea NOT NULL CHECK (length(key) = 32)
        );
        INSERT INTO storage_cursor_key (key)
            VALUES (decode(replace(gen_random_uuid()::text || gen_random_uuid()::text, '-', ''), 'hex'));
    ",
    },
    Step {
        number: 18,
        name: "the outbound list, and the Operation log's host",
        sql: "
        -- The hosts Applications may call (crate::outbound; blackbox/
        -- CONTRACT.md, \"Outbound calls: The list\"): one entry a row, as
        -- outbound::Entry writes it. At most 1,000 entries: the writer
        -- counts them under this table's EXCLUSIVE lock in the transaction
        -- that inserts one, so two writers cannot pass the bound together.
        CREATE TABLE outbound_hosts (
            host text PRIMARY KEY,
            added_by text NOT NULL,
            added_at timestamptz NOT NULL DEFAULT now()
        );
        -- Every entry of the Operation log gains the host a `fetch` called
        -- (null for every other operation). The index holds the entries
        -- that have a host only: nearly all entries are another operation's
        -- and pay nothing for it.
        ALTER TABLE operation_log ADD COLUMN host text;
        CREATE INDEX operation_log_host ON operation_log (host, id) WHERE host IS NOT NULL;
    ",
    },
    Step {
        number: 19,
        name: "who set a Grant and when, and a Resource's Grants' revision",
        sql: "
        -- Who set each Grant last and when, in the platform database's time
        -- (blackbox/CONTRACT.md, \"Resources and Grants in full: Grants in
        -- full\"); both NULL for a Grant set before this step.
        ALTER TABLE grants ADD COLUMN granted_by text;
        ALTER TABLE grants ADD COLUMN granted_at timestamptz;
        -- The highest revision of the Resource's Grants' writes, raised by
        -- every write of them under the row's lock, a revoke included, from
        -- the same sequence as the Grants' revisions (crate::resources): a
        -- reading of the row is taken only when its counter is at least
        -- every revision memory saw, so a revoke that removed the Grant
        -- written last does not leave the Resource unknown.
        ALTER TABLE resources ADD COLUMN grants_revision bigint NOT NULL DEFAULT 0;
        UPDATE resources r
           SET grants_revision = coalesce(
               (SELECT max(g.revision) FROM grants g WHERE g.resource_id = r.id), 0);
    ",
    },
    Step {
        number: 20,
        name: "the administrators' list, and the state of a person's Groups",
        sql: "
        -- Who is a Platform administrator (crate::administrators; blackbox/
        -- CONTRACT.md, \"The administrators' list, and Group information
        -- that is missing\"; ADR 0025): people by id (`user`), Groups
        -- (`group`), and addresses of people who have not signed in yet
        -- (`email`, pending; bound to the person at the sign-in that brings
        -- it, crate::who). `id` is the order entries were added in. At most
        -- 100 entries: the writer counts them under the generation row's
        -- lock, in the transaction that adds.
        CREATE TABLE administrators (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            kind text NOT NULL CHECK (kind IN ('user', 'group', 'email')),
            name text NOT NULL,
            added_by text NOT NULL,
            added_at timestamptz NOT NULL DEFAULT now(),
            UNIQUE (kind, name)
        );
        -- An address is one entry whatever its letter case.
        CREATE UNIQUE INDEX administrators_pending
            ON administrators (lower(name)) WHERE kind = 'email';
        -- One row: one more at every change of the list, under the row's
        -- lock, in the change's transaction; the program reads it every
        -- second and the list again when it moved.
        CREATE TABLE administrators_generation (
            id integer PRIMARY KEY CHECK (id = 1),
            generation bigint NOT NULL
        );
        INSERT INTO administrators_generation (id, generation) VALUES (1, 0);
        -- The Group of an installation connected before the list is its
        -- first entry, added when it was connected; the column that held it
        -- goes: the list is the one source of who is an administrator.
        INSERT INTO administrators (kind, name, added_by, added_at)
            SELECT 'group', administrators_group, 'upgrade', connected_at
              FROM oidc_connection;
        ALTER TABLE oidc_connection DROP COLUMN administrators_group;
        -- Whether a person's Groups were read at their last sign-in or
        -- renewal (crate::user::GroupsRead): `read`, `elsewhere`,
        -- `unreadable`, `absent`. Null for a person who has not signed in
        -- since this step. Each session, tool credential and tool sign-in
        -- carries the state its Groups were read in, as it carries them.
        ALTER TABLE users ADD COLUMN groups_read text
            CHECK (groups_read IN ('read', 'elsewhere', 'unreadable', 'absent'));
        ALTER TABLE sessions ADD COLUMN groups_read text NOT NULL DEFAULT 'read'
            CHECK (groups_read IN ('read', 'elsewhere', 'unreadable', 'absent'));
        ALTER TABLE tool_sign_ins ADD COLUMN groups_read text NOT NULL DEFAULT 'read'
            CHECK (groups_read IN ('read', 'elsewhere', 'unreadable', 'absent'));
        ALTER TABLE tool_credentials ADD COLUMN groups_read text NOT NULL DEFAULT 'read'
            CHECK (groups_read IN ('read', 'elsewhere', 'unreadable', 'absent'));
        -- The rows made before this step were read as before it: `read`.
        -- From here on every writer states it: a writer that forgets the
        -- column fails rather than say `read` of Groups nobody read.
        ALTER TABLE sessions ALTER COLUMN groups_read DROP DEFAULT;
        ALTER TABLE tool_sign_ins ALTER COLUMN groups_read DROP DEFAULT;
        ALTER TABLE tool_credentials ALTER COLUMN groups_read DROP DEFAULT;
        -- What the provider said of the person's address at their last
        -- sign-in or renewal (crate::who::Verified): `checked`,
        -- `not-checked`, `unsaid`. Null for a person who has not signed in
        -- since this step. Someone whose address was `not-checked` is known
        -- by no address (crate::who::person_of).
        ALTER TABLE users ADD COLUMN email_verified text
            CHECK (email_verified IN ('checked', 'not-checked', 'unsaid'));
    ",
    },
    Step {
        number: 21,
        name: "a Grant held by a person, a Group, everyone or a pending address; through",
        sql: "
        -- Who holds a Grant (crate::resources; blackbox/CONTRACT.md, \"A
        -- Grant is given to a person, a Group or everyone\"; ADR 0025): a
        -- person by id (`user`), a Group (`group`), everyone signed in
        -- (`everyone`, with an empty `name`), or an address nobody has
        -- signed in with yet (`email`, pending; bound to the person at the
        -- sign-in that brings it, crate::who). The Grants written before
        -- this step are Groups'. One holder holds one Grant on a Resource,
        -- an address whatever its letter case.
        ALTER TABLE grants RENAME COLUMN group_name TO name;
        ALTER TABLE grants ADD COLUMN kind text NOT NULL DEFAULT 'group'
            CHECK (kind IN ('user', 'group', 'everyone', 'email'));
        ALTER TABLE grants ALTER COLUMN kind DROP DEFAULT;
        ALTER TABLE grants ADD CHECK ((kind = 'everyone') = (name = ''));
        ALTER TABLE grants DROP CONSTRAINT grants_pkey;
        ALTER TABLE grants ADD PRIMARY KEY (resource_id, kind, name);
        CREATE UNIQUE INDEX grants_pending ON grants (resource_id, lower(name))
            WHERE kind = 'email';
        -- A sign-in asks whether its address is pending anywhere: one probe
        -- of each list's index of pending addresses.
        CREATE INDEX grants_pending_address ON grants (lower(name)) WHERE kind = 'email';
        -- An Application's Contributors and whom it is shared with keep a
        -- pending address too, as the administrators' list does.
        ALTER TABLE application_entries DROP CONSTRAINT application_entries_kind_check;
        ALTER TABLE application_entries ADD CONSTRAINT application_entries_kind_check
            CHECK (kind IN ('user', 'group', 'everyone', 'email'));
        CREATE UNIQUE INDEX application_entries_pending
            ON application_entries (application_id, list, lower(name)) WHERE kind = 'email';
        CREATE INDEX application_entries_pending_address
            ON application_entries (lower(name)) WHERE kind = 'email';
        -- The Grant that decided an operation (blackbox/CONTRACT.md, \"Who
        -- is allowed\"): its holder's kind and name (empty for everyone);
        -- both null for an operation that did not come to the check of a
        -- Grant, or that no Grant reached, and for every entry written
        -- before this step.
        ALTER TABLE operation_log ADD COLUMN through_kind text
            CHECK (through_kind IN ('user', 'group', 'everyone'));
        ALTER TABLE operation_log ADD COLUMN through_name text;
    ",
    },
    Step {
        number: 22,
        name: "Groups of the platform and their members",
        sql: "
        -- A Group of the platform (crate::platform_groups; blackbox/
        -- CONTRACT.md, \"Groups of the platform\"; ADR 0025): made by a
        -- Platform administrator, its members kept here by hand. At most
        -- 1,000: the writer counts them under the generation row's lock.
        CREATE TABLE platform_groups (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            name text NOT NULL UNIQUE,
            description text NOT NULL,
            created_by text NOT NULL,
            created_at timestamptz NOT NULL DEFAULT now()
        );
        -- Its members: people by id (`user`) and addresses of people who
        -- have not signed in yet (`email`, pending; bound at the sign-in
        -- that brings it, crate::who). `id` is the order they were added
        -- in. A Group removed takes its members with it.
        CREATE TABLE platform_group_members (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            group_id bigint NOT NULL REFERENCES platform_groups (id) ON DELETE CASCADE,
            kind text NOT NULL CHECK (kind IN ('user', 'email')),
            name text NOT NULL,
            added_by text NOT NULL,
            added_at timestamptz NOT NULL DEFAULT now(),
            UNIQUE (group_id, kind, name)
        );
        CREATE UNIQUE INDEX platform_group_members_pending
            ON platform_group_members (group_id, lower(name)) WHERE kind = 'email';
        CREATE INDEX platform_group_members_pending_address
            ON platform_group_members (lower(name)) WHERE kind = 'email';
        -- The Groups of the platform and their members are followed in
        -- memory as the administrators' list is, by the same row: a second
        -- generation beside the list's, raised under the same row lock.
        ALTER TABLE administrators_generation ADD COLUMN groups_generation bigint NOT NULL DEFAULT 0;
        -- Every list may name a Group of the platform (`platform-group`).
        ALTER TABLE administrators DROP CONSTRAINT administrators_kind_check;
        ALTER TABLE administrators ADD CONSTRAINT administrators_kind_check
            CHECK (kind IN ('user', 'group', 'platform-group', 'email'));
        ALTER TABLE grants DROP CONSTRAINT grants_kind_check;
        ALTER TABLE grants ADD CONSTRAINT grants_kind_check
            CHECK (kind IN ('user', 'group', 'platform-group', 'everyone', 'email'));
        ALTER TABLE application_entries DROP CONSTRAINT application_entries_kind_check;
        ALTER TABLE application_entries ADD CONSTRAINT application_entries_kind_check
            CHECK (kind IN ('user', 'group', 'platform-group', 'everyone', 'email'));
        -- An entry is found by the Group it names when the Group goes.
        CREATE INDEX administrators_named ON administrators (kind, name);
        CREATE INDEX grants_named ON grants (kind, name);
        -- `through` of an operation decided through a Group of the
        -- platform; a `group` written before is a Group from the directory.
        ALTER TABLE operation_log DROP CONSTRAINT operation_log_through_kind_check;
        ALTER TABLE operation_log ADD CONSTRAINT operation_log_through_kind_check
            CHECK (through_kind IN ('user', 'group', 'platform-group', 'everyone'));
    ",
    },
    Step {
        number: 23,
        name: "Asking the directory for a person's Groups",
        sql: "
        -- (blackbox/CONTRACT.md, \"Asking the directory for a person's
        -- Groups\"; ADR 0025, decision 6.) Two more states a person's
        -- Groups are read in: `asked` (the directory answered) and
        -- `refused` (it said no). Every row written before holds one of
        -- the four earlier words, which the new checks still take.
        ALTER TABLE users DROP CONSTRAINT users_groups_read_check;
        ALTER TABLE users ADD CONSTRAINT users_groups_read_check
            CHECK (groups_read IN ('read', 'elsewhere', 'unreadable', 'absent', 'asked', 'refused'));
        ALTER TABLE sessions DROP CONSTRAINT sessions_groups_read_check;
        ALTER TABLE sessions ADD CONSTRAINT sessions_groups_read_check
            CHECK (groups_read IN ('read', 'elsewhere', 'unreadable', 'absent', 'asked', 'refused'));
        ALTER TABLE tool_sign_ins DROP CONSTRAINT tool_sign_ins_groups_read_check;
        ALTER TABLE tool_sign_ins ADD CONSTRAINT tool_sign_ins_groups_read_check
            CHECK (groups_read IN ('read', 'elsewhere', 'unreadable', 'absent', 'asked', 'refused'));
        ALTER TABLE tool_credentials DROP CONSTRAINT tool_credentials_groups_read_check;
        ALTER TABLE tool_credentials ADD CONSTRAINT tool_credentials_groups_read_check
            CHECK (groups_read IN ('read', 'elsewhere', 'unreadable', 'absent', 'asked', 'refused'));
        -- What the directory answered a person it refused, at their last
        -- sign-in or renewal: its status and its code (at most 256 bytes,
        -- empty when it gave none); both null unless `groups_read` is
        -- `refused`. The installation's page says the newest.
        ALTER TABLE users ADD COLUMN directory_refused_status integer;
        ALTER TABLE users ADD COLUMN directory_refused_code text;
        -- Where a person's Groups come from (crate::oidc::directory): null
        -- for the claim alone, else `entra` (with `directory_ask`) or
        -- `google` (with the key's private half sealed as the client secret
        -- is, its address, its id, its `token_uri` and the `subject`);
        -- `directory_endpoint` the
        -- directory's root when it is not the vendor's.
        ALTER TABLE oidc_connection ADD COLUMN directory_kind text
            CHECK (directory_kind IN ('entra', 'google'));
        ALTER TABLE oidc_connection ADD COLUMN directory_ask text
            CHECK (directory_ask IN ('when-elsewhere', 'always'));
        ALTER TABLE oidc_connection ADD COLUMN directory_endpoint text;
        ALTER TABLE oidc_connection ADD COLUMN google_key bytea;
        ALTER TABLE oidc_connection ADD COLUMN google_client_email text;
        ALTER TABLE oidc_connection ADD COLUMN google_key_id text;
        ALTER TABLE oidc_connection ADD COLUMN google_token_uri text;
        ALTER TABLE oidc_connection ADD COLUMN google_subject text;
        -- What the platform was told of each directory Group a sign-in or
        -- a renewal brought: its id, its name (null when the directory gave
        -- none), its address (Google), when it was last seen. At most
        -- 50,000: the writer drops the longest unseen past it. Emptied when
        -- a connection changes the kind of its directory.
        CREATE TABLE directory_groups (
            group_id text PRIMARY KEY,
            display_name text,
            address text,
            seen_at timestamptz NOT NULL DEFAULT now()
        );
        CREATE INDEX directory_groups_seen ON directory_groups (seen_at, group_id);
        CREATE INDEX directory_groups_by_name ON directory_groups (lower(display_name), group_id);
    ",
    },
    Step {
        number: 24,
        name: "the limits of a request, and what an entry of the logs says of them",
        sql: "
        -- The installation's limits (crate::limits; blackbox/CONTRACT.md,
        -- \"Limits per request\"; ADR 0042): one row for each limit that is
        -- set, a limit with no row is at its default. The program writes
        -- all four columns. It reads a row whose name is no limit's, or
        -- whose value is outside its range, as nothing (its log says so).
        CREATE TABLE limits (
            name text PRIMARY KEY,
            value bigint NOT NULL,
            set_by text NOT NULL,
            set_at timestamptz NOT NULL
        );
        -- The limits a request reached (blackbox/CONTRACT.md, \"Limits per
        -- request: What the logs say\"), stored as `printed` is; an entry
        -- written before this step reads as none.
        ALTER TABLE log_entries ADD COLUMN limits jsonb NOT NULL DEFAULT '[]'::jsonb;
    ",
    },
    Step {
        number: 25,
        name: "the static files of an Application's Versions",
        sql: "
        -- The files sent for an Application's name (crate::static_store;
        -- blackbox/CONTRACT.md, \"Static files\"): each once for a name,
        -- whole when this row is there. A file no Version lists is removed
        -- an hour after `sent_at`, which `missing` refreshes.
        CREATE TABLE static_files (
            application_name text NOT NULL,
            sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
            size bigint NOT NULL CHECK (size >= 0),
            sent_at timestamptz NOT NULL DEFAULT now(),
            sent_by text NOT NULL,
            PRIMARY KEY (application_name, sha256)
        );
        -- The numbers of the uploads under way: a file is received in pieces,
        -- each stored as it arrives under the upload's number, and made the
        -- file's (upload 0) in one transaction once its hash and length are
        -- right. Pieces of an upload that never finished are removed an
        -- hour after they were staged (chosen by the agent: a connection of
        -- the pool is not held for the minutes an upload may take).
        CREATE SEQUENCE static_uploads;
        CREATE TABLE static_file_pieces (
            application_name text NOT NULL,
            sha256 text NOT NULL,
            upload bigint NOT NULL,
            piece integer NOT NULL CHECK (piece >= 0),
            bytes bytea NOT NULL CHECK (length(bytes) <= 262144),
            staged_at timestamptz NOT NULL DEFAULT now(),
            PRIMARY KEY (application_name, sha256, upload, piece)
        );
        ALTER TABLE static_file_pieces ALTER COLUMN bytes SET STORAGE EXTERNAL;
        CREATE INDEX static_file_pieces_staged ON static_file_pieces (staged_at)
            WHERE upload <> 0;
        -- A Version's files, and what is done when a path matches none.
        ALTER TABLE versions ADD COLUMN not_found text;
        CREATE TABLE version_static_files (
            application_id bigint NOT NULL,
            number integer NOT NULL,
            application_name text NOT NULL,
            path text NOT NULL,
            sha256 text NOT NULL,
            size bigint NOT NULL CHECK (size >= 0),
            PRIMARY KEY (application_id, number, path),
            FOREIGN KEY (application_id, number) REFERENCES versions (application_id, number)
                ON DELETE CASCADE,
            FOREIGN KEY (application_name, sha256) REFERENCES static_files (application_name, sha256)
        );
        CREATE INDEX version_static_files_by_file
            ON version_static_files (application_name, sha256);
    ",
    },
    Step {
        number: 26,
        name: "Application Secrets bound to an outbound host",
        sql: "
        CREATE TABLE application_secrets (
            application_id bigint NOT NULL REFERENCES applications (id) ON DELETE CASCADE,
            name text NOT NULL,
            host text NOT NULL,
            kind text NOT NULL,
            sealed bytea NOT NULL,
            PRIMARY KEY (application_id, name)
        );
    ",
    },
    Step {
        number: 27,
        name: "Scheduled and background work belongs to one User",
        sql: "
        CREATE TABLE jobs (
            seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            id text UNIQUE NOT NULL,
            application text NOT NULL REFERENCES applications(name) ON DELETE CASCADE,
            user_id text NOT NULL,
            name text NOT NULL,
            payload_json text CHECK (octet_length(payload_json) <= 16384),
            tool_digest bytea,
            session_id bigint,
            stand_in_groups text[],
            every_seconds integer CHECK (every_seconds BETWEEN 1 AND 31536000),
            state text NOT NULL,
            reason text,
            next_at timestamptz,
            ended_at timestamptz,
            run_id text,
            attempt integer CHECK (attempt BETWEEN 1 AND 3),
            scheduled_at timestamptz,
            request text,
            outcome text,
            retry boolean NOT NULL DEFAULT false,
            lease text,
            lease_until timestamptz,
            check_after timestamptz,
            revision bigint NOT NULL DEFAULT 0,
            CHECK (num_nonnulls(tool_digest, session_id, stand_in_groups) =
                   CASE WHEN ended_at IS NULL THEN 1 ELSE 0 END),
            CHECK ((lease IS NULL) = (lease_until IS NULL))
        );
        CREATE INDEX jobs_owner ON jobs (application, user_id, seq DESC);
        CREATE INDEX jobs_live ON jobs (application, user_id) WHERE ended_at IS NULL;
        CREATE INDEX jobs_due ON jobs (next_at, seq) WHERE next_at IS NOT NULL;
        CREATE INDEX jobs_leased ON jobs (lease_until) WHERE lease_until IS NOT NULL;
        CREATE INDEX jobs_retention ON jobs (ended_at) WHERE ended_at IS NOT NULL;
        CREATE INDEX jobs_terminal ON jobs (application, user_id, ended_at DESC, seq DESC)
            WHERE ended_at IS NOT NULL;
    ",
    },
    Step {
        number: 28,
        name: "visible shared database structures and the latest successful pull",
        sql: "
        CREATE TABLE pulled_structures (
            resource_id bigint NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
            fingerprint text NOT NULL,
            snapshot bytea NOT NULL CHECK (octet_length(snapshot) <= 16777216),
            PRIMARY KEY (resource_id, fingerprint)
        );
        CREATE TABLE latest_pulls (
            resource_id bigint PRIMARY KEY,
            fingerprint text NOT NULL,
            -- The Operation log can expire independently.
            pull_id bigint NOT NULL,
            FOREIGN KEY (resource_id, fingerprint)
                REFERENCES pulled_structures(resource_id, fingerprint) ON DELETE CASCADE
        );
        ",
    },
    Step {
        number: 29,
        name: "Application retention and private file identity",
        sql: "
        ALTER TABLE applications ADD COLUMN expires_at timestamptz,
            ADD COLUMN retiring boolean NOT NULL DEFAULT false,
            ADD COLUMN private_by_id boolean NOT NULL DEFAULT false;
        -- Existing Applications keep the original private namespaces.
        ALTER TABLE applications ALTER COLUMN private_by_id SET DEFAULT true;
        CREATE INDEX applications_expiring ON applications (id)
            WHERE expires_at IS NOT NULL AND name NOT LIKE ':%';
        -- Keep the immutable parent through the retirement batches. A
        -- name foreign key would cascade an unbounded number of old Jobs.
        ALTER TABLE jobs DROP CONSTRAINT jobs_application_fkey,
            ADD COLUMN application_id bigint REFERENCES applications(id);
        UPDATE jobs j SET application_id=a.id FROM applications a
            WHERE j.application=a.name;
        ALTER TABLE session_codes ADD COLUMN application_id bigint;
        UPDATE session_codes c SET application_id=a.id FROM applications a
            WHERE c.application=a.name;
        CREATE INDEX application_sessions_by_name ON application_sessions(application);
        CREATE INDEX session_codes_by_name ON session_codes(application);
        ",
    },
    Step {
        number: 30,
        name: "hosted bare Git repository namespace, push history and Version source receipts",
        sql: include_str!("hosted_git.sql"),
    },
    Step {
        number: 31,
        name: "the installation's Application retention period",
        sql: "
        -- One period for the installation (ADR 0049): at most one row, the
        -- setter's user id and time. No row means the default, 30 days.
        CREATE TABLE retention (
            one boolean PRIMARY KEY DEFAULT true CHECK (one),
            days bigint NOT NULL CHECK (days BETWEEN 1 AND 365),
            set_by text NOT NULL,
            set_at timestamptz NOT NULL DEFAULT now()
        );
    ",
    },
    Step {
        number: 32,
        name: "the installation's bound private Storage root",
        sql: "
        -- One row once this installation has bound a Storage root for
        -- Application private Storage (ADR 0050). binding_id is the
        -- durable identifier chosen once at that first binding; the
        -- portable marker in the root's reserved private subtree records
        -- both the installation's durable identity and this binding_id.
        -- No path, device or inode is stored.
        CREATE TABLE private_storage_root (
            one boolean PRIMARY KEY DEFAULT true CHECK (one),
            binding_id text NOT NULL CHECK (binding_id ~ '^[0-9a-f]{32}$')
        );
    ",
    },
];

/// The advisory lock every step's transaction takes first: "vm steps".
const LOCK: i64 = 0x766d_5f73_7465_7073;

/// Why the structure could not be brought up to date.
#[derive(Debug, thiserror::Error)]
pub enum StepsError {
    /// The database records a step this program does not know.
    #[error(
        "it was written by a newer program (its structure is at step {database}; this program knows steps up to {program}): run that newer program, or this one against another platform database"
    )]
    Newer { database: i32, program: i32 },
    #[error("its structure could not be brought up to date: {0}")]
    Database(#[from] DbError),
}

/// Applies the steps of `steps` the database has not had, each in its own
/// transaction. Returns the numbers of the steps this call applied.
pub async fn bring_up_to_date(pool: &Pool, steps: &[Step]) -> Result<Vec<i32>, StepsError> {
    let known = i32::try_from(steps.len()).unwrap_or(i32::MAX);
    let mut applied = Vec::new();
    loop {
        let outcome = pool
            .run(async |client: &mut Client| next_step(client, steps, known).await)
            .await?;
        match outcome {
            Next::Applied(number) => applied.push(number),
            Next::UpToDate => return Ok(applied),
            Next::Newer(database) => {
                return Err(StepsError::Newer {
                    database,
                    program: known,
                });
            }
        }
    }
}

enum Next {
    Applied(i32),
    UpToDate,
    Newer(i32),
}

/// In one transaction, under the lock: applies the first step the
/// database has not had, if any.
async fn next_step(client: &mut Client, steps: &[Step], known: i32) -> Result<Next, DbError> {
    let transaction = client.transaction().await?;
    transaction
        .execute("SELECT pg_advisory_xact_lock($1)", &[&LOCK])
        .await?;
    transaction
        .batch_execute(
            "CREATE TABLE IF NOT EXISTS structure_steps (
                number integer PRIMARY KEY,
                name text NOT NULL,
                applied_at timestamptz NOT NULL DEFAULT now()
            )",
        )
        .await?;
    let newest: i32 = transaction
        .query_one(
            "SELECT coalesce(max(number), 0) AS newest FROM structure_steps",
            &[],
        )
        .await
        .and_then(|row| row.try_get("newest"))?;
    let next = if newest > known {
        Next::Newer(newest)
    } else if let Some(step) = steps.iter().find(|s| s.number == newest + 1) {
        transaction
            .batch_execute(step.sql)
            .await
            .map_err(|e| DbError::from(e).context(&format!("step {}", step.number)))?;
        transaction
            .execute(
                "INSERT INTO structure_steps (number, name) VALUES ($1, $2)",
                &[&step.number, &step.name],
            )
            .await?;
        Next::Applied(step.number)
    } else {
        Next::UpToDate
    };
    transaction.commit().await?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// The texts the hand-written `Display` gave (HEAD).
    #[test]
    fn steps_error_prints_what_it_printed() {
        assert_eq!(
            StepsError::Newer {
                database: 9,
                program: 7
            }
            .to_string(),
            "it was written by a newer program (its structure is at step 9; this program knows steps up to 7): run that newer program, or this one against another platform database"
        );
        assert_eq!(
            StepsError::from(DbError::closed()).to_string(),
            "its structure could not be brought up to date: the pool is closed"
        );
    }
    use crate::platform_db::{PlatformDatabase, testing};

    #[test]
    fn the_steps_are_numbered_from_one_without_gaps() {
        for (index, step) in STEPS.iter().enumerate() {
            assert_eq!(usize::try_from(step.number).unwrap(), index + 1, "{step:?}");
        }
    }

    const OLDER: &[Step] = &[Step {
        number: 1,
        name: "notes",
        sql: "CREATE TABLE notes (id integer PRIMARY KEY, text text NOT NULL)",
    }];

    const NEWER: &[Step] = &[
        Step {
            number: 1,
            name: "notes",
            sql: "CREATE TABLE notes (id integer PRIMARY KEY, text text NOT NULL)",
        },
        Step {
            number: 2,
            name: "notes have authors",
            sql: "ALTER TABLE notes ADD COLUMN author text NOT NULL DEFAULT 'nobody'",
        },
    ];

    async fn recorded(database: &PlatformDatabase) -> Vec<i32> {
        database
            .pool()
            .run(async |c: &mut Client| {
                let rows = c
                    .query("SELECT number FROM structure_steps ORDER BY number", &[])
                    .await?;
                Ok(rows
                    .iter()
                    .map(|r| r.try_get::<_, i32>("number"))
                    .collect::<Result<Vec<_>, _>>()?)
            })
            .await
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_fresh_database_gets_every_step_once_and_a_second_start_applies_none() {
        let address = testing::fresh_address();
        let database = PlatformDatabase::connect(&address, &testing::limits())
            .await
            .unwrap();
        assert_eq!(
            bring_up_to_date(database.pool(), NEWER).await.unwrap(),
            vec![1, 2]
        );
        assert_eq!(
            bring_up_to_date(database.pool(), NEWER).await.unwrap(),
            Vec::<i32>::new()
        );
        assert_eq!(recorded(&database).await, vec![1, 2]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_newer_program_brings_an_older_database_up_to_date_in_place() {
        let address = testing::fresh_address();
        let database = PlatformDatabase::connect(&address, &testing::limits())
            .await
            .unwrap();
        assert_eq!(
            bring_up_to_date(database.pool(), OLDER).await.unwrap(),
            vec![1]
        );
        database
            .pool()
            .run(async |c: &mut Client| {
                c.execute("INSERT INTO notes (id, text) VALUES (1, 'kept')", &[])
                    .await
                    .map_err(DbError::from)
            })
            .await
            .unwrap();
        assert_eq!(
            bring_up_to_date(database.pool(), NEWER).await.unwrap(),
            vec![2]
        );
        let row: (String, String) = database
            .pool()
            .run(async |c: &mut Client| {
                let row = c
                    .query_one("SELECT text, author FROM notes WHERE id = 1", &[])
                    .await?;
                Ok((row.try_get("text")?, row.try_get("author")?))
            })
            .await
            .unwrap();
        assert_eq!(row, ("kept".to_owned(), "nobody".to_owned()));
        assert_eq!(recorded(&database).await, vec![1, 2]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_older_program_refuses_a_database_a_newer_one_wrote() {
        let address = testing::fresh_address();
        let database = PlatformDatabase::connect(&address, &testing::limits())
            .await
            .unwrap();
        bring_up_to_date(database.pool(), NEWER).await.unwrap();
        let error = bring_up_to_date(database.pool(), OLDER).await.unwrap_err();
        assert!(
            matches!(
                error,
                StepsError::Newer {
                    database: 2,
                    program: 1
                }
            ),
            "{error:?}"
        );
        assert!(error.to_string().contains("newer program"), "{error}");
        assert_eq!(recorded(&database).await, vec![1, 2]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn programs_starting_at_once_apply_each_step_exactly_once() {
        let address = testing::fresh_address();
        let first = PlatformDatabase::connect(&address, &testing::limits())
            .await
            .unwrap();
        let first = Arc::new(first);
        let mut starts = tokio::task::JoinSet::new();
        for _ in 0..6 {
            let database = Arc::new(
                PlatformDatabase::connect(&address, &testing::limits())
                    .await
                    .unwrap(),
            );
            starts.spawn(async move { bring_up_to_date(database.pool(), NEWER).await });
        }
        let mut applied = Vec::new();
        while let Some(started) = starts.join_next().await {
            applied.extend(started.unwrap().unwrap());
        }
        applied.sort_unstable();
        assert_eq!(
            applied,
            vec![1, 2],
            "each step applied by exactly one program"
        );
        assert_eq!(recorded(&first).await, vec![1, 2]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn opening_a_database_a_newer_program_wrote_fails_saying_so() {
        let address = testing::fresh_address();
        let database = PlatformDatabase::connect(&address, &testing::limits())
            .await
            .unwrap();
        let beyond = i32::try_from(STEPS.len()).unwrap() + 1;
        let mut ahead: Vec<Step> = Vec::new();
        for step in STEPS {
            ahead.push(Step { ..*step });
        }
        ahead.push(Step {
            number: beyond,
            name: "from the future",
            sql: "CREATE TABLE from_the_future (id integer)",
        });
        bring_up_to_date(database.pool(), &ahead).await.unwrap();
        drop(database);
        let error = PlatformDatabase::open(&address, &testing::limits())
            .await
            .err()
            .expect("opening must fail")
            .message;
        assert!(error.contains("newer program"), "{error}");
        assert!(error.contains(address.database()), "{error}");
    }
}

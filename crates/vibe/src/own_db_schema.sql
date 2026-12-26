-- The platform's schema `vm` in an Application's own database
-- (blackbox/CONTRACT.md, "Identity and Change history in the own
-- database", and "The platform's part of an own database is out of a
-- migration's reach"; ADR 0017). Run by the platform's own role for the
-- database (`<p>_app_<n>_platform`), which owns the schema and everything
-- in it, in a transaction, whenever the own database is made or brought to
-- the present form (crate::own_db): every statement is idempotent, so an
-- own database made before any of this gets it whole, and one that has it
-- is left as it is. The grants to the runtime role and to the migration
-- role follow it (crate::own_db), since they name the roles.
--
-- Every function pins its search path to the catalog (then nothing: no
-- role of the Application can make a temporary object), and names the
-- platform's own objects with `vm.`, so that no name a migration or
-- Application SQL could make is found first. Only the migration role
-- reads Application tables for rewrites and attachments. With the
-- platform's rights the capture reads only its transition tables and the
-- catalog, and refuses to convert rows while a user-made cast to json
-- exists (Postgres would call it inside `to_jsonb`).
--
-- What the migration role may call is called by the host on the migration
-- role's own session, inside the migrations' transaction (only that
-- session sees its uncommitted catalog). A migration may call them as
-- well; it gains nothing by it: they report on the catalog, put the
-- platform's own capture on its tables, or read the names of migrations
-- already recorded, and recording one needs an identity only the host can
-- attach.

CREATE SCHEMA IF NOT EXISTS vm;
REVOKE ALL ON SCHEMA vm FROM PUBLIC;

-- One checkpoint for an interrupted form upgrade. Only the host reads it,
-- while the platform database still records the source form.
CREATE TABLE IF NOT EXISTS vm.form_upgrade (
    one boolean PRIMARY KEY DEFAULT true CHECK (one),
    source_form integer NOT NULL,
    target_form integer NOT NULL,
    installed jsonb NOT NULL,
    changed text[] NOT NULL
);

-- Which migrations have been applied (ticket "An Application's own
-- database"). Written only by vm.record_migration().
CREATE TABLE IF NOT EXISTS vm.migrations (
    position integer PRIMARY KEY,
    name text NOT NULL UNIQUE,
    sha256 text NOT NULL,
    sql text NOT NULL,
    applied_at timestamptz NOT NULL DEFAULT now()
);

-- The platform's secret: two keys of 32 bytes with a generation, made
-- here from the server's strong random source (four version 4 UUIDs, 488
-- random bits, through sha256), so that neither ever travels in a
-- statement. One row, made once. Only the platform's role reads it: the
-- host, once per own database and program run (a result, which Postgres
-- does not log), and the functions below.
CREATE TABLE IF NOT EXISTS vm.keys (
    one boolean PRIMARY KEY DEFAULT true CHECK (one),
    k1 bytea NOT NULL CHECK (length(k1) = 32),
    k2 bytea NOT NULL CHECK (length(k2) = 32),
    generation bigint NOT NULL DEFAULT 1 CHECK (generation >= 1)
);
ALTER TABLE vm.keys
    ADD COLUMN IF NOT EXISTS generation bigint NOT NULL DEFAULT 1 CHECK (generation >= 1);
INSERT INTO vm.keys (k1, k2)
SELECT pg_catalog.sha256(pg_catalog.convert_to(
           pg_catalog.gen_random_uuid()::text || pg_catalog.gen_random_uuid()::text
           || pg_catalog.gen_random_uuid()::text || pg_catalog.gen_random_uuid()::text, 'UTF8')),
       pg_catalog.sha256(pg_catalog.convert_to(
           pg_catalog.gen_random_uuid()::text || pg_catalog.gen_random_uuid()::text
           || pg_catalog.gen_random_uuid()::text || pg_catalog.gen_random_uuid()::text, 'UTF8'))
ON CONFLICT (one) DO NOTHING;

-- Retired identity key pairs, accepted only by read-write transactions
-- whose transaction id is older than the retirement's (`retired_before_xid`),
-- and by the read-only transactions recorded with the pair when it was
-- retired. At most 8 pairs are kept; pruning uses the database's
-- transaction-id horizon and read-only sessions.
CREATE TABLE IF NOT EXISTS vm.key_history (
    generation bigint PRIMARY KEY,
    k1 bytea NOT NULL CHECK (length(k1) = 32),
    k2 bytea NOT NULL CHECK (length(k2) = 32),
    retired_before_xid xid8 NOT NULL,
    retired_at timestamptz NOT NULL,
    read_only_transactions text[] NOT NULL DEFAULT '{}'
);
ALTER TABLE vm.key_history
    ADD COLUMN IF NOT EXISTS read_only_transactions text[] NOT NULL DEFAULT '{}';

-- Durable audit of rotations: the administrator and new generation are
-- written in the rotation's transaction and drained to the program log.
-- Rows are kept; `emitted` marks a row whose program-log record was written.
CREATE TABLE IF NOT EXISTS vm.key_rotations (
    generation bigint PRIMARY KEY,
    by_user text NOT NULL CHECK (length(by_user) > 0),
    rotated_at timestamptz NOT NULL,
    emitted boolean NOT NULL DEFAULT false
);
CREATE INDEX IF NOT EXISTS key_rotations_pending
    ON vm.key_rotations (generation) WHERE NOT emitted;

-- Removes retired key pairs that no active transaction can need: their
-- retirement transaction id is not newer than the database's transaction-id
-- horizon, and no other read-only transaction is open in this database.
-- Returns how many rows were removed.
CREATE OR REPLACE FUNCTION vm.prune_key_history() RETURNS integer
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_read_only boolean;
    v_deleted integer;
BEGIN
    SELECT EXISTS (
        SELECT 1
          FROM pg_catalog.pg_locks l
          JOIN pg_catalog.pg_stat_activity a ON a.pid = l.pid
         WHERE l.locktype = 'virtualxid'
           AND l.pid <> pg_catalog.pg_backend_pid()
           AND a.datname = pg_catalog.current_database()
           AND NOT EXISTS (
               SELECT 1
                 FROM pg_catalog.pg_locks t
                WHERE t.pid = l.pid
                  AND t.locktype = 'transactionid'
           )
    ) INTO v_read_only;
    IF coalesce(v_read_only, false) THEN
        RETURN 0;
    END IF;
    DELETE FROM vm.key_history h
     WHERE h.retired_before_xid <= pg_catalog.pg_snapshot_xmin(pg_catalog.pg_current_snapshot());
    GET DIAGNOSTICS v_deleted = ROW_COUNT;
    RETURN v_deleted;
END
$f$;

-- Replaces the current key pair with an independent random pair, records
-- the old pair retired at this transaction's id with the transaction keys
-- of the read-only transactions already open, increments the generation,
-- records durable audit and answers the generation and new pair. Refuses
-- with VM008 when 8 retired pairs are still retained, rolling back
-- everything. Never called with a key value.
DROP FUNCTION IF EXISTS vm.rotate_keys(text);
CREATE OR REPLACE FUNCTION vm.rotate_keys(p_by text, p_readers text[] DEFAULT '{}')
RETURNS TABLE (generation bigint, k1 bytea, k2 bytea)
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_rotation_xid xid8;
    v_retired bigint;
    v_generation bigint;
    v_old_k1 bytea;
    v_old_k2 bytea;
    v_new_k1 bytea;
    v_new_k2 bytea;
    v_now timestamptz;
BEGIN
    v_rotation_xid := pg_catalog.pg_current_xact_id();
    PERFORM vm.prune_key_history();
    SELECT pg_catalog.count(*) INTO v_retired FROM vm.key_history;
    IF v_retired >= 8 THEN
        RAISE EXCEPTION USING ERRCODE = 'VM008',
            MESSAGE = 'the own database retains the most 8 retired identity key pairs';
    END IF;
    SELECT k.generation, k.k1, k.k2
      INTO v_generation, v_old_k1, v_old_k2
      FROM vm.keys k
     WHERE k.one
       FOR UPDATE;
    IF v_generation IS NULL OR v_old_k1 IS NULL OR v_old_k2 IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = 'VM001',
            MESSAGE = 'the own database has no identity keys';
    END IF;
    v_now := pg_catalog.clock_timestamp();
    SELECT pg_catalog.sha256(pg_catalog.convert_to(
               pg_catalog.gen_random_uuid()::text || pg_catalog.gen_random_uuid()::text
               || pg_catalog.gen_random_uuid()::text || pg_catalog.gen_random_uuid()::text, 'UTF8'))
      INTO v_new_k1;
    SELECT pg_catalog.sha256(pg_catalog.convert_to(
               pg_catalog.gen_random_uuid()::text || pg_catalog.gen_random_uuid()::text
               || pg_catalog.gen_random_uuid()::text || pg_catalog.gen_random_uuid()::text, 'UTF8'))
      INTO v_new_k2;
    INSERT INTO vm.key_history (
        generation, k1, k2, retired_before_xid, retired_at, read_only_transactions
    )
    VALUES (v_generation, v_old_k1, v_old_k2, v_rotation_xid, v_now, coalesce(p_readers, '{}'));
    UPDATE vm.keys
       SET generation = v_generation + 1, k1 = v_new_k1, k2 = v_new_k2
     WHERE one;
    INSERT INTO vm.key_rotations (generation, by_user, rotated_at, emitted)
    VALUES (v_generation + 1, p_by, v_now, false);
    RETURN QUERY SELECT v_generation + 1, v_new_k1, v_new_k2;
END
$f$;

-- The outbox (ADR 0017, second slice; blackbox/CONTRACT.md, "The Change
-- history in the platform database"): every change the capture records, in
-- the transaction of the change, until the host has shipped it to the
-- platform database's `change_history` and deleted it here. Only the
-- platform's role reads or writes it. `id` is the change's id in
-- `change_history`. `json_nulls`: the `json` and `jsonb` columns of `old`
-- and `new` whose value was JSON `null`, not SQL null (`to_jsonb` of a row
-- writes both as `null`), as `{"old": [...], "new": [...]}`; null when
-- none. `structure`: what a change of structure changed (kind
-- `structure`, `vm.record_structure`).
--
-- An own database of the earlier form had the history itself here, as
-- `vm.history`: that table becomes the outbox, its rows and its identity
-- (so later ids are greater) kept, and is shipped like any outbox.
DO $do$
BEGIN
    IF pg_catalog.to_regclass('vm.history') IS NOT NULL
       AND pg_catalog.to_regclass('vm.outbox') IS NULL THEN
        ALTER TABLE vm.history RENAME TO outbox;
    END IF;
END
$do$;
CREATE TABLE IF NOT EXISTS vm.outbox (
    id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    at timestamptz NOT NULL,
    schema_name text NOT NULL,
    table_name text NOT NULL,
    kind text NOT NULL,
    key jsonb,
    old jsonb,
    new jsonb,
    changed jsonb,
    user_id text NOT NULL,
    application text NOT NULL,
    actor text NOT NULL,
    request text,
    migration text,
    structure jsonb,
    json_nulls jsonb
);
-- `BY DEFAULT`, not `ALWAYS`: with `ALWAYS`, Postgres refuses an `INSERT`
-- that names `id` (`428C9`) before it asks whether the role may insert at
-- all, and the roles of the Application are to be refused for want of the
-- right (`42501`), whatever they send. Only the platform's role, which
-- names no `id`, writes here.
ALTER TABLE vm.outbox ALTER COLUMN id SET GENERATED BY DEFAULT,
                      ADD COLUMN IF NOT EXISTS structure jsonb,
                      ADD COLUMN IF NOT EXISTS json_nulls jsonb;
-- The earlier form's index for reading a row's history here: nothing
-- reads the outbox by key.
DROP INDEX IF EXISTS vm.history_row;

-- The backend, transaction id and transaction start in epoch microseconds.
-- Read-write setup allocates the top-level xid8 even if no rows change.
-- It survives savepoint rollback and avoids scanning pg_locks on each
-- verification. Read-only setup keeps the virtual id without allocating
-- an xid. The host also checks this key after each migration statement
-- to detect a transaction ended and begun again behind its back.
-- The two branches repeat the pid/.../timestamp_us format on purpose: keeping
-- the pg_locks virtual-id subquery out of the read-write expression lets
-- PL/pgSQL use simple-expression evaluation for its RETURN, without a SELECT.
CREATE OR REPLACE FUNCTION vm.transaction_key() RETURNS text
LANGUAGE plpgsql VOLATILE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
BEGIN
    IF pg_catalog.current_setting('transaction_read_only')::boolean THEN
        RETURN pg_catalog.pg_backend_pid()::text
            || '/' || coalesce((SELECT l.virtualtransaction FROM pg_catalog.pg_locks l
                                WHERE l.locktype = 'virtualxid'
                                  AND l.pid = pg_catalog.pg_backend_pid()
                                  AND l.virtualxid = l.virtualtransaction
                                LIMIT 1), '-')
            || '/' || ((EXTRACT(epoch FROM pg_catalog.transaction_timestamp()) * 1000000)::bigint)::text;
    END IF;
    RETURN pg_catalog.pg_backend_pid()::text
        || '/' || pg_catalog.pg_current_xact_id()::text
        || '/' || ((EXTRACT(epoch FROM pg_catalog.transaction_timestamp()) * 1000000)::bigint)::text;
END
$f$;

-- The identity attached to this transaction, as the host wrote it: the
-- setting `vm.ctx` is 64 hex digits of a tag, then the identity as JSON;
-- the tag is sha256(k2 || sha256(k1 || 'vm.ctx v1' \n transaction key \n
-- identity)). Raises VM001 unless the tag is the one the keys give for
-- this transaction: nothing set, anything made up, anything set in
-- another transaction.
CREATE OR REPLACE FUNCTION vm.attached() RETURNS jsonb
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_ctx text := pg_catalog.current_setting('vm.ctx', true);
    v_identity text;
    v_k1 bytea;
    v_k2 bytea;
    v_matches boolean;
    v_key text;
BEGIN
    IF v_ctx IS NULL OR pg_catalog.length(v_ctx) <= 64 THEN
        RAISE EXCEPTION USING ERRCODE = 'VM001',
            MESSAGE = 'no verifiable identity is attached to this transaction';
    END IF;
    v_identity := pg_catalog.substr(v_ctx, 65);
    -- Look the transaction key up once for this verification call.
    v_key := vm.transaction_key();
    SELECT k.k1, k.k2 INTO v_k1, v_k2 FROM vm.keys k;
    IF v_k1 IS NOT NULL AND v_k2 IS NOT NULL
       AND pg_catalog.encode(pg_catalog.sha256(v_k2 || pg_catalog.sha256(
               v_k1 || pg_catalog.convert_to(
                   'vm.ctx v1' || pg_catalog.chr(10) || v_key
                   || pg_catalog.chr(10) || v_identity,
                   'UTF8'))), 'hex')
           = pg_catalog.substr(v_ctx, 1, 64) THEN
        RETURN v_identity::jsonb;
    END IF;
    IF pg_catalog.current_setting('transaction_read_only')::boolean THEN
        SELECT EXISTS (
            SELECT 1
              FROM vm.key_history h
             WHERE v_key = ANY(h.read_only_transactions)
               AND pg_catalog.encode(pg_catalog.sha256(h.k2 || pg_catalog.sha256(
                       h.k1 || pg_catalog.convert_to(
                           'vm.ctx v1' || pg_catalog.chr(10) || v_key
                           || pg_catalog.chr(10) || v_identity,
                           'UTF8'))), 'hex')
                   = pg_catalog.substr(v_ctx, 1, 64)
        ) INTO v_matches;
    ELSE
        SELECT EXISTS (
            SELECT 1
              FROM vm.key_history h
             WHERE h.retired_before_xid > pg_catalog.pg_current_xact_id()
               AND pg_catalog.encode(pg_catalog.sha256(h.k2 || pg_catalog.sha256(
                       h.k1 || pg_catalog.convert_to(
                           'vm.ctx v1' || pg_catalog.chr(10) || v_key
                           || pg_catalog.chr(10) || v_identity,
                           'UTF8'))), 'hex')
                   = pg_catalog.substr(v_ctx, 1, 64)
        ) INTO v_matches;
    END IF;
    IF NOT coalesce(v_matches, false) THEN
        RAISE EXCEPTION USING ERRCODE = 'VM001',
            MESSAGE = 'no verifiable identity is attached to this transaction';
    END IF;
    RETURN v_identity::jsonb;
END
$f$;

-- Who the transaction is for (blackbox/CONTRACT.md, "Identity").
CREATE OR REPLACE FUNCTION vm.identity()
RETURNS TABLE (user_id text, application text, actor text, request text)
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_who jsonb := vm.attached();
BEGIN
    user_id := v_who ->> 'user_id';
    application := v_who ->> 'application';
    actor := v_who ->> 'actor';
    request := v_who ->> 'request';
    RETURN NEXT;
END
$f$;

-- Refuses (VM003) while a cast from a type of the Application's to json
-- or jsonb exists whose function is not written in C or internal (only a
-- superuser, or a trusted extension's script, makes those): `to_jsonb`
-- would call it inside the capture, with the platform's rights. First asks
-- only whether any such cast exists, so the common case with none avoids
-- joining and checking the function and language catalogs.
CREATE OR REPLACE FUNCTION vm.capture_guard() RETURNS void
LANGUAGE plpgsql STABLE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
BEGIN
    IF NOT EXISTS (SELECT FROM pg_catalog.pg_cast c
                    WHERE c.casttarget IN ('pg_catalog.json'::pg_catalog.regtype,
                                           'pg_catalog.jsonb'::pg_catalog.regtype)
                      AND c.castsource >= 16384) THEN
        RETURN;
    END IF;
    IF EXISTS (SELECT FROM pg_catalog.pg_cast c
                 JOIN pg_catalog.pg_proc p ON p.oid = c.castfunc
                 JOIN pg_catalog.pg_language l ON l.oid = p.prolang
                WHERE c.casttarget IN ('pg_catalog.json'::pg_catalog.regtype,
                                       'pg_catalog.jsonb'::pg_catalog.regtype)
                  AND c.castsource >= 16384
                  AND l.lanname NOT IN ('c', 'internal')) THEN
        RAISE EXCEPTION USING ERRCODE = 'VM003',
            MESSAGE = 'a cast to json or jsonb from a type of the Application''s exists: the Change history capture refuses to run it, so no captured table can be changed until the cast is dropped';
    END IF;
END
$f$;

-- The row trigger keeps one pair per affected row until the statement
-- trigger writes the outbox. Postgres can spill these rows to disk; the
-- trigger holds only the current pair. A savepoint rollback undoes both
-- staging and consumption. The top transaction id isolates concurrent
-- writers, trigger depth isolates nested updates, and relation separates
-- simultaneous targets. The sequence orders pairs, never their halves.
CREATE UNLOGGED TABLE IF NOT EXISTS vm.update_pairs (
    xid xid8 NOT NULL,
    depth integer NOT NULL,
    relation oid NOT NULL,
    seq bigint GENERATED BY DEFAULT AS IDENTITY,
    prior jsonb NOT NULL,
    successor jsonb NOT NULL,
    prior_nulls jsonb,
    successor_nulls jsonb
);
CREATE INDEX IF NOT EXISTS update_pairs_statement ON vm.update_pairs (xid, depth, relation);

-- Partitions in which rows were written or whose rows changed during the
-- current migration statement, staged by `vm.capture_touch()` and read by
-- `vm.rewrite_after()` (blackbox/CONTRACT.md, rule `partition-capture`).
CREATE UNLOGGED TABLE IF NOT EXISTS vm.partition_touches (
    relid oid PRIMARY KEY,
    schema_name text NOT NULL,
    table_name text NOT NULL
);

-- Present only inside a Version's migration transaction, while the
-- partition-touch triggers the migration audit needs are installed. The
-- migration role cannot write here; a rollback removes it with the
-- temporary triggers, and the host removes both before the commit.
CREATE UNLOGGED TABLE IF NOT EXISTS vm.migration_audit (
    one boolean PRIMARY KEY DEFAULT true CHECK (one)
);

-- The root partition-touch triggers the platform installed for the
-- migration audit in this transaction. Any trigger calling
-- `vm.capture_touch()` that is not one of these or their Postgres clones
-- was made by a migration and is refused.
CREATE UNLOGGED TABLE IF NOT EXISTS vm.migration_touch_roots (
    trigger_oid oid PRIMARY KEY
);

-- Records that a row of the partition being changed was touched during a
-- migration statement. The table owner is the migration role only while a
-- migration session runs as that role; an Application's runtime session
-- writes nothing here. `vm.rewrite_after()` consumes the marks after the
-- statement; `vm.rewrites_seen()` clears them when no partition changed.
CREATE OR REPLACE FUNCTION vm.capture_touch() RETURNS trigger
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_owner text;
BEGIN
    SELECT pg_catalog.pg_get_userbyid(c.relowner) INTO v_owner
      FROM pg_catalog.pg_class c WHERE c.oid = TG_RELID;
    IF v_owner = SESSION_USER THEN
        INSERT INTO vm.partition_touches (relid, schema_name, table_name)
        VALUES (TG_RELID, TG_TABLE_SCHEMA, TG_TABLE_NAME)
        ON CONFLICT (relid) DO UPDATE
        SET schema_name = excluded.schema_name, table_name = excluded.table_name;
    END IF;
    RETURN NULL;
END
$f$;

CREATE OR REPLACE FUNCTION vm.capture_pair() RETURNS trigger
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
SET TimeZone = 'UTC'
SET extra_float_digits = 1
SET IntervalStyle = 'postgres'
SET DateStyle = 'ISO, YMD'
SET bytea_output = 'hex'
SET lc_monetary = 'C'
AS $f$
DECLARE
    v_old jsonb;
    v_new jsonb;
    v_tests text;
    v_old_nulls jsonb;
    v_new_nulls jsonb;
BEGIN
    -- A move has no AFTER UPDATE row event; an in-place update of a leaf
    -- partition fires this row trigger and keeps its OLD/NEW pair. The
    -- statement trigger on the named table consumes them and refuses a
    -- mismatch (a move) as VM007.
    -- An Application trigger may have changed the casts between rows.
    PERFORM vm.capture_guard();
    v_old := pg_catalog.to_jsonb(OLD);
    v_new := pg_catalog.to_jsonb(NEW);
    -- Only a null in the image can mean either JSON null or SQL null.
    -- Inspect the original typed fields while the pair is still together.
    IF v_old @? '$.* ? (@ == null)' OR v_new @? '$.* ? (@ == null)' THEN
        SELECT pg_catalog.string_agg(pg_catalog.format(
                   '(%L, ($1).%I IS NOT NULL, ($2).%I IS NOT NULL)',
                   a.attname, a.attname, a.attname), ', ' ORDER BY a.attnum)
          INTO v_tests
          FROM pg_catalog.pg_attribute a
         WHERE a.attrelid = TG_RELID AND a.attnum > 0 AND NOT a.attisdropped
           AND a.atttypid IN ('pg_catalog.json'::pg_catalog.regtype, 'pg_catalog.jsonb'::pg_catalog.regtype);
        IF v_tests IS NOT NULL THEN
            EXECUTE 'WITH t(c,o,n) AS (VALUES ' || v_tests || ')
                     SELECT pg_catalog.to_jsonb(ARRAY(SELECT c FROM t WHERE o AND $3 -> c = ''null''::jsonb)),
                            pg_catalog.to_jsonb(ARRAY(SELECT c FROM t WHERE n AND $4 -> c = ''null''::jsonb))'
               INTO v_old_nulls, v_new_nulls USING OLD, NEW, v_old, v_new;
        END IF;
    END IF;
    INSERT INTO vm.update_pairs (xid, depth, relation, prior, successor, prior_nulls, successor_nulls)
    VALUES (pg_catalog.pg_current_xact_id(), pg_catalog.pg_trigger_depth(), TG_RELID,
            v_old, v_new, v_old_nulls, v_new_nulls);
    RETURN NULL;
END
$f$;

-- An AFTER STATEMENT trigger verifies identity once per nonempty change.
-- Updates use capture_pair's OLD and NEW pairs, from the named table and
-- its descendant physical relations (ordinary inheritance children and
-- partition leaves). A partitioned UPDATE whose pairs do not cover every
-- row of its OLD and NEW transition sets moved a row between partitions
-- and is refused as VM007; no outbox row is written for it.
--
-- A row is turned into JSON whole, as `to_jsonb(vm_row.*)`: a column
-- named like the alias (`t`, `vm_row`, `vm_new`, `vm_old`) cannot stand
-- for it. The settings that change how values print are pinned, so what
-- is recorded does not depend on the writer's session.
--
-- `to_jsonb` writes a `json` or `jsonb` column holding JSON `null` as it
-- writes SQL null. For a table with such columns, which of them hold JSON
-- `null` in each row is found by a second scan of the same transition
-- table (in the same order: Postgres reads it as it was written), with
-- Postgres's own `json_typeof`/`jsonb_typeof`, and kept in `json_nulls`.
CREATE OR REPLACE FUNCTION vm.capture() RETURNS trigger
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
SET TimeZone = 'UTC'
SET extra_float_digits = 1
SET IntervalStyle = 'postgres'
SET DateStyle = 'ISO, YMD'
SET bytea_output = 'hex'
SET lc_monetary = 'C'
AS $f$
DECLARE
    v_relation oid := TG_RELID;
    v_schema text := TG_TABLE_SCHEMA;
    v_table text := TG_TABLE_NAME;
    v_who jsonb;
    v_at timestamptz;
    v_key text[];
    v_columns text[];
    v_tests text;
    v_old_nulls jsonb;
    v_new_nulls jsonb;
    v_written bigint;
    v_old_count bigint;
    v_new_count bigint;
    v_pairs bigint;
    v_direct_child boolean := false;
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NOT EXISTS (SELECT FROM vm_new) THEN
            RETURN NULL;
        END IF;
    ELSIF NOT EXISTS (SELECT FROM vm_old) THEN
        RETURN NULL;
    END IF;
    v_who := vm.attached();
    PERFORM vm.capture_guard();
    v_at := pg_catalog.clock_timestamp();
    IF v_who ->> 'actor' = 'migration' THEN
        SELECT t.ordinary_child INTO v_direct_child
          FROM vm.rewrite_nodes t WHERE t.relid = TG_RELID AND NOT t.history;
        IF NOT FOUND THEN
            v_direct_child := false;
        ELSIF NOT v_direct_child THEN
            -- A partition made during this migration has no independent
            -- history yet. Use the highest ancestor with history.
            v_relation := coalesce(vm.partition_history(TG_RELID), TG_RELID);
            SELECT ns.nspname, c.relname INTO STRICT v_schema, v_table
              FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace ns ON ns.oid = c.relnamespace
             WHERE c.oid = v_relation;
        END IF;
    END IF;
    -- indkey is zero-based. Only positions below indnkeyatts identify
    -- the row; the remaining INCLUDE columns belong to the images alone.
    SELECT pg_catalog.array_agg(a.attname::text ORDER BY pg_catalog.array_position(i.indkey::int2[], a.attnum))
      INTO v_key
      FROM pg_catalog.pg_index i
      JOIN pg_catalog.pg_attribute a ON a.attrelid = i.indrelid
       AND pg_catalog.array_position(i.indkey::int2[], a.attnum) < i.indnkeyatts
     WHERE i.indrelid = v_relation AND i.indisprimary;
    IF TG_OP = 'UPDATE' THEN
        SELECT pg_catalog.array_agg(a.attname::text ORDER BY a.attnum)
          INTO v_columns
          FROM pg_catalog.pg_attribute a
         WHERE a.attrelid = v_relation AND a.attnum > 0 AND NOT a.attisdropped;
        -- An inherited or partitioned UPDATE fires row triggers on the
        -- physical children but the statement trigger on the named table.
        WITH RECURSIVE targets(id) AS (
            SELECT TG_RELID
            UNION
            SELECT i.inhrelid FROM pg_catalog.pg_inherits i JOIN targets t ON t.id = i.inhparent)
        SELECT pg_catalog.count(*) INTO v_pairs
          FROM vm.update_pairs p
         WHERE p.xid = pg_catalog.pg_current_xact_id()
           AND p.depth = pg_catalog.pg_trigger_depth()
           AND p.relation IN (SELECT id FROM targets);
        SELECT pg_catalog.count(*) INTO v_old_count FROM vm_old;
        SELECT pg_catalog.count(*) INTO v_new_count FROM vm_new;
        IF EXISTS (
            SELECT FROM pg_catalog.pg_class c
             WHERE c.oid = TG_RELID AND (c.relkind = 'p' OR c.relispartition)) THEN
            IF v_pairs <> v_old_count OR v_pairs <> v_new_count THEN
                -- A touched partition leaf in this statement's tree with
                -- its capture_pair trigger disabled or missing is a capture
                -- change the check at the migration's end reports; record
                -- nothing and leave the statement to it. An untouched leaf
                -- (for example a new empty partition) does not hide VM007.
                IF (v_who ->> 'actor') = 'migration'
                   AND EXISTS (
                       WITH RECURSIVE targets(id) AS (
                           SELECT TG_RELID
                           UNION
                           SELECT i.inhrelid FROM pg_catalog.pg_inherits i
                             JOIN targets t ON t.id = i.inhparent)
                       SELECT 1
                         FROM targets t
                         JOIN pg_catalog.pg_class c ON c.oid = t.id
                        WHERE c.relkind = 'r'
                          AND (EXISTS (SELECT FROM vm.partition_touches pt
                                        WHERE pt.relid = c.oid)
                               OR NOT EXISTS (
                                   SELECT FROM pg_catalog.pg_trigger g
                                    WHERE g.tgrelid = c.oid
                                      AND g.tgfoid = 'vm.capture_touch()'::pg_catalog.regprocedure
                                      AND g.tgenabled IN ('O', 'A')))
                          AND NOT EXISTS (
                              SELECT FROM pg_catalog.pg_trigger g
                               WHERE g.tgrelid = c.oid
                                 AND g.tgfoid = 'vm.capture_pair()'::pg_catalog.regprocedure
                                 AND g.tgenabled IN ('O', 'A'))) THEN
                    RETURN NULL;
                END IF;
                -- #197 precedence: when this migration statement also
                -- touched a partition new in this statement, record nothing
                -- here so the statement succeeds and the host's
                -- partition-capture audit refuses the Version with its own
                -- partition and split guidance.
                IF (v_who ->> 'actor') = 'migration'
                   AND EXISTS (
                       SELECT FROM vm.partition_touches pt
                        WHERE NOT EXISTS (
                            SELECT FROM vm.rewrite_nodes rn
                             WHERE rn.kids IS NOT NULL
                               AND pt.relid = ANY (rn.kids))) THEN
                    RETURN NULL;
                END IF;
                RAISE EXCEPTION USING ERRCODE = 'VM007',
                    MESSAGE = pg_catalog.format(
                        'UPDATE of %I.%I moved a row between partitions, which Change history cannot pair: keep the partition-key columns unchanged in an UPDATE, or move the row with separate DELETE and INSERT statements (delete the old row, then insert the new row)',
                        v_schema, v_table);
            END IF;
        ELSIF NOT v_direct_child AND v_pairs <> v_old_count THEN
            RAISE EXCEPTION USING ERRCODE = 'VM004', MESSAGE = 'incomplete Change history update pairs';
        END IF;
        WITH RECURSIVE targets(id) AS (
            SELECT TG_RELID
            UNION
            SELECT i.inhrelid FROM pg_catalog.pg_inherits i JOIN targets t ON t.id = i.inhparent),
        taken AS (
            DELETE FROM vm.update_pairs p
             WHERE p.xid = pg_catalog.pg_current_xact_id() AND p.depth = pg_catalog.pg_trigger_depth()
               AND p.relation IN (SELECT id FROM targets)
            RETURNING p.*),
        pairs AS (
            SELECT p.seq,
                   CASE WHEN p.relation = v_relation THEN p.prior ELSE
                       (SELECT pg_catalog.jsonb_object_agg(c, p.prior -> c) FROM pg_catalog.unnest(v_columns) c) END AS o,
                   CASE WHEN p.relation = v_relation THEN p.successor ELSE
                       (SELECT pg_catalog.jsonb_object_agg(c, p.successor -> c) FROM pg_catalog.unnest(v_columns) c) END AS n,
                   CASE WHEN p.relation = v_relation THEN p.prior_nulls ELSE
                       pg_catalog.to_jsonb(ARRAY(SELECT c FROM pg_catalog.unnest(v_columns) c WHERE p.prior_nulls ? c)) END AS oz,
                   CASE WHEN p.relation = v_relation THEN p.successor_nulls ELSE
                       pg_catalog.to_jsonb(ARRAY(SELECT c FROM pg_catalog.unnest(v_columns) c WHERE p.successor_nulls ? c)) END AS nz
              FROM taken p)
        INSERT INTO vm.outbox (at, schema_name, table_name, kind, key, old, new, changed,
                               user_id, application, actor, request, migration, json_nulls)
        SELECT v_at, v_schema, v_table, 'update',
               (SELECT pg_catalog.jsonb_object_agg(c, p.o -> c) FROM pg_catalog.unnest(v_key) c),
               p.o, p.n,
               pg_catalog.to_jsonb(ARRAY(SELECT c FROM pg_catalog.unnest(v_columns) c
                   WHERE (p.o -> c)::text COLLATE "C" IS DISTINCT FROM (p.n -> c)::text
                      OR (p.oz ? c) IS DISTINCT FROM (p.nz ? c))),
               v_who ->> 'user_id', v_who ->> 'application', v_who ->> 'actor',
               v_who ->> 'request', v_who ->> 'migration', vm.json_nulls(p.oz, p.nz)
          -- A direct UPDATE of a new ordinary child has no history yet.
          -- The DELETE in taken still runs to completion, so a later
          -- parent UPDATE cannot pick up these pairs.
          FROM pairs p WHERE NOT v_direct_child ORDER BY p.seq;
        GET DIAGNOSTICS v_written = ROW_COUNT;
        IF NOT v_direct_child AND v_written <> v_old_count THEN
            RAISE EXCEPTION USING ERRCODE = 'VM004', MESSAGE = 'incomplete Change history update pairs';
        END IF;
        RETURN NULL;
    END IF;
    -- One test per json or jsonb column: (its name, whether it is JSON null).
    SELECT pg_catalog.string_agg(
               pg_catalog.format('(%L, pg_catalog.%s(vm_row.%I) OPERATOR(pg_catalog.=) %L)',
                                 a.attname,
                                 CASE WHEN a.atttypid = 'pg_catalog.json'::pg_catalog.regtype
                                      THEN 'json_typeof' ELSE 'jsonb_typeof' END,
                                 a.attname, 'null'),
               ', ' ORDER BY a.attnum)
      INTO v_tests
      FROM pg_catalog.pg_attribute a
     WHERE a.attrelid = v_relation AND a.attnum > 0 AND NOT a.attisdropped
       AND a.atttypid IN ('pg_catalog.json'::pg_catalog.regtype, 'pg_catalog.jsonb'::pg_catalog.regtype);
    IF v_tests IS NOT NULL THEN
        IF TG_OP IN ('INSERT', 'UPDATE') THEN
            EXECUTE 'SELECT pg_catalog.jsonb_agg(x.z ORDER BY x.i) FROM (SELECT pg_catalog.row_number() OVER () AS i, '
                    || 'ARRAY(SELECT v.c FROM (VALUES ' || v_tests || ') AS v(c, n) WHERE v.n) AS z '
                    || 'FROM vm_new vm_row) x'
               INTO v_new_nulls;
        END IF;
        IF TG_OP IN ('DELETE', 'UPDATE') THEN
            EXECUTE 'SELECT pg_catalog.jsonb_agg(x.z ORDER BY x.i) FROM (SELECT pg_catalog.row_number() OVER () AS i, '
                    || 'ARRAY(SELECT v.c FROM (VALUES ' || v_tests || ') AS v(c, n) WHERE v.n) AS z '
                    || 'FROM vm_old vm_row) x'
               INTO v_old_nulls;
        END IF;
    END IF;
    IF TG_OP = 'INSERT' THEN
        INSERT INTO vm.outbox (at, schema_name, table_name, kind, key, old, new, changed,
                               user_id, application, actor, request, migration, json_nulls)
        SELECT v_at, v_schema, v_table, 'insert',
               CASE WHEN v_key IS NULL THEN NULL
                    ELSE (SELECT pg_catalog.jsonb_object_agg(c, r.j -> c) FROM pg_catalog.unnest(v_key) c) END,
               NULL, r.j, NULL,
               v_who ->> 'user_id', v_who ->> 'application', v_who ->> 'actor',
               v_who ->> 'request', v_who ->> 'migration',
               vm.json_nulls(NULL, v_new_nulls -> (r.i - 1)::integer)
          FROM (SELECT pg_catalog.to_jsonb(vm_row.*) AS j, pg_catalog.row_number() OVER () AS i
                  FROM vm_new vm_row) r
         ORDER BY r.i;
    ELSIF TG_OP = 'DELETE' THEN
        INSERT INTO vm.outbox (at, schema_name, table_name, kind, key, old, new, changed,
                               user_id, application, actor, request, migration, json_nulls)
        SELECT v_at, v_schema, v_table, 'delete',
               CASE WHEN v_key IS NULL THEN NULL
                    ELSE (SELECT pg_catalog.jsonb_object_agg(c, r.j -> c) FROM pg_catalog.unnest(v_key) c) END,
               r.j, NULL, NULL,
               v_who ->> 'user_id', v_who ->> 'application', v_who ->> 'actor',
               v_who ->> 'request', v_who ->> 'migration',
               vm.json_nulls(v_old_nulls -> (r.i - 1)::integer, NULL)
          FROM (SELECT pg_catalog.to_jsonb(vm_row.*) AS j, pg_catalog.row_number() OVER () AS i
                  FROM vm_old vm_row) r
         ORDER BY r.i;
    END IF;
    RETURN NULL;
END
$f$;

-- `json_nulls` of one row of the outbox: from the names of the `json` and
-- `jsonb` columns holding JSON `null` in its old row and in its new row
-- (each a jsonb array, or null), `{"old": [...], "new": [...]}` with the
-- empty ones left out; null when both are.
CREATE OR REPLACE FUNCTION vm.json_nulls(p_old jsonb, p_new jsonb) RETURNS jsonb
LANGUAGE sql IMMUTABLE PARALLEL SAFE
SET search_path = pg_catalog, pg_temp
AS $f$
SELECT NULLIF(
           pg_catalog.jsonb_strip_nulls(pg_catalog.jsonb_build_object(
               'old', NULLIF(p_old, '[]'::jsonb),
               'new', NULLIF(p_new, '[]'::jsonb))),
           '{}'::jsonb)
$f$;

-- The fourth capture trigger's function: TRUNCATE of a table with history
-- is refused, whoever runs it, also through CASCADE and through a
-- partition (each truncated table fires its own).
CREATE OR REPLACE FUNCTION vm.capture_truncate() RETURNS trigger
LANGUAGE plpgsql VOLATILE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
BEGIN
    RAISE EXCEPTION USING ERRCODE = 'VM002',
        MESSAGE = pg_catalog.format(
            'TRUNCATE of %I.%I is refused: the rows it removes would leave no Change history. Use DELETE FROM %I.%I instead, which is recorded',
            TG_TABLE_SCHEMA, TG_TABLE_NAME, TG_TABLE_SCHEMA, TG_TABLE_NAME);
END
$f$;

-- Puts the capture triggers on every table, in any schema but the
-- platform's and the catalog's, that does not have them yet: partitioned
-- tables and partitions both, since a statement fires the statement
-- triggers of the table it names only. Runs with the platform's role's
-- rights, which may make triggers on the migration role's tables through
-- its inheriting membership; a table of another role's (a superuser made
-- it there) is left as it is, and `vm.capture_problems()` names it.
-- Between statements, install full capture on discovered partitions but
-- only the two UPDATE triggers on new ordinary inheritance children. The
-- remaining triggers arrive at migration end (NULL), as for any new table.
CREATE OR REPLACE FUNCTION vm.install_capture(p_tables oid[]) RETURNS integer
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_table record;
    v_made integer := 0;
    v_name text;
    v_suffix integer;
BEGIN
    FOR v_table IN
        SELECT c.oid::pg_catalog.regclass AS relation, e.event, e.timing, e.referencing, e.fn
          FROM pg_catalog.pg_class c
          JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         CROSS JOIN (VALUES ('insert', 'AFTER', 'REFERENCING NEW TABLE AS vm_new', 'vm.capture()'),
                            ('update', 'AFTER', 'REFERENCING OLD TABLE AS vm_old NEW TABLE AS vm_new', 'vm.capture()'),
                            ('update_pair', 'AFTER', '', 'vm.capture_pair()'),
                            ('delete', 'AFTER', 'REFERENCING OLD TABLE AS vm_old', 'vm.capture()'),
                            ('truncate', 'BEFORE', '', 'vm.capture_truncate()'))
               AS e(event, timing, referencing, fn)
         WHERE c.relkind IN ('r', 'p')
           AND n.nspname <> 'vm' AND n.nspname <> 'information_schema'
           AND pg_catalog.left(n.nspname, 3) <> 'pg_'
           AND pg_catalog.pg_has_role(c.relowner, 'USAGE')
           AND (e.event <> 'update_pair' OR c.relkind = 'r')
           AND (p_tables IS NULL OR c.oid = ANY (p_tables))
           AND (p_tables IS NULL OR c.relispartition OR e.event IN ('update', 'update_pair'))
           AND NOT EXISTS (SELECT FROM pg_catalog.pg_trigger t
                            WHERE t.tgrelid = c.oid AND CASE WHEN e.event = 'update_pair'
                                THEN t.tgfoid = 'vm.capture_pair()'::pg_catalog.regprocedure
                                ELSE t.tgname = 'vm_capture_' || e.event END)
         ORDER BY c.oid, e.event
    LOOP
        v_name := 'vm_capture_' || v_table.event;
        IF v_table.event = 'update_pair' THEN
            -- Form 4 allowed an Application trigger with this name. Each
            -- occupied candidate consumes a distinct trigger on this table.
            v_suffix := 0;
            WHILE EXISTS (SELECT FROM pg_catalog.pg_trigger g
                           WHERE g.tgrelid = v_table.relation AND g.tgname = v_name) LOOP
                v_suffix := v_suffix + 1;
                v_name := 'vm_capture_update_pair_' || v_suffix;
            END LOOP;
        END IF;
        EXECUTE pg_catalog.format(
            'CREATE TRIGGER %I %s %s ON %s %s FOR EACH %s EXECUTE FUNCTION %s',
            v_name, v_table.timing,
            CASE WHEN v_table.event = 'update_pair' THEN 'UPDATE' ELSE pg_catalog.upper(v_table.event) END,
            v_table.relation, v_table.referencing,
            CASE WHEN v_table.event = 'update_pair' THEN 'ROW' ELSE 'STATEMENT' END, v_table.fn);
        v_made := v_made + 1;
    END LOOP;
    -- Inside a Version's migration transaction only, every partitioned
    -- root carries a row trigger for row touches (Postgres clones it to
    -- its existing and future partitions). It is dropped again before the
    -- Version commits; outside a migration no touch trigger is made.
    IF EXISTS (SELECT FROM vm.migration_audit) THEN
        FOR v_table IN
            SELECT c.oid AS table_oid, c.oid::pg_catalog.regclass AS relation
              FROM pg_catalog.pg_class c
              JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind = 'p'
               AND n.nspname <> 'vm' AND n.nspname <> 'information_schema'
               AND pg_catalog.left(n.nspname, 3) <> 'pg_'
               AND pg_catalog.pg_has_role(c.relowner, 'USAGE')
               AND c.oid = pg_catalog.pg_partition_root(c.oid)
               AND (p_tables IS NULL OR c.oid = ANY (p_tables))
               AND NOT EXISTS (SELECT FROM pg_catalog.pg_trigger g
                                WHERE g.tgrelid = c.oid
                                  AND g.tgfoid = 'vm.capture_touch()'::pg_catalog.regprocedure)
             ORDER BY c.oid
        LOOP
            v_name := 'vm_capture_touch_' || v_table.table_oid::text;
            EXECUTE pg_catalog.format(
                'CREATE TRIGGER %I AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION vm.capture_touch()',
                v_name, v_table.relation);
            INSERT INTO vm.migration_touch_roots (trigger_oid)
            SELECT g.oid FROM pg_catalog.pg_trigger g
             WHERE g.tgrelid = v_table.table_oid AND g.tgname = v_name;
            v_made := v_made + 1;
        END LOOP;
    END IF;
    RETURN v_made;
END
$f$;

-- Remember the same catalog facts as capture_state for a table
-- whose triggers did not exist at the start of the migration.
CREATE OR REPLACE FUNCTION vm.capture_stamp(p_table oid) RETURNS text
LANGUAGE sql STABLE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
SELECT coalesce((SELECT pg_catalog.string_agg(
                            pg_catalog.format('%s|%s|%s|%s|%s', g.tgname, g.oid, g.xmin, g.ctid, g.tgenabled),
                            ';' ORDER BY g.oid)
                   FROM pg_catalog.pg_trigger g
                  WHERE g.tgrelid = p_table
                    AND g.tgname LIKE 'vm\_capture\_%'), '')
$f$;

-- Whether `p_trigger` is one of the platform's own partition-touch
-- triggers: row-level AFTER INSERT, UPDATE and DELETE on a partitioned table
-- or one of its partitions, enabled, unrestricted, and named after a
-- partitioned table in its partition tree. A trigger of a migration's own
-- that calls the touch function has another name, shape, or table.
CREATE OR REPLACE FUNCTION vm.partition_touch_ok(p_trigger oid) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
WITH RECURSIVE chain(oid, parentid) AS (
    SELECT g.oid, g.tgparentid
      FROM pg_catalog.pg_trigger g
     WHERE g.oid = p_trigger
    UNION ALL
    SELECT p.oid, p.tgparentid
      FROM pg_catalog.pg_trigger p
      JOIN chain c ON p.oid = c.parentid
)
SELECT EXISTS (
    SELECT 1
      FROM pg_catalog.pg_trigger g
      JOIN pg_catalog.pg_class c ON c.oid = g.tgrelid
     WHERE g.oid = p_trigger
       AND NOT g.tgisinternal
       AND g.tgfoid = 'vm.capture_touch()'::pg_catalog.regprocedure
       AND g.tgtype = 29
       AND g.tgenabled IN ('O', 'A')
       AND g.tgqual IS NULL
       AND g.tgnargs = 0
       AND coalesce(pg_catalog.array_length(g.tgattr::int2[], 1), 0) = 0
       AND NOT g.tgdeferrable
       AND g.tgconstraint = 0
       AND g.tgoldtable IS NULL
       AND g.tgnewtable IS NULL
       AND (c.relkind = 'p' OR c.relispartition)
       AND ((c.relkind = 'p' AND g.tgparentid = 0
             AND g.tgname = 'vm_capture_touch_' || c.oid::text)
            OR (g.tgparentid <> 0
                AND g.tgname = 'vm_capture_touch_' || (pg_catalog.pg_partition_root(c.oid)::pg_catalog.oid)::text
                AND EXISTS (SELECT FROM pg_catalog.pg_trigger p
                             WHERE p.oid = g.tgparentid
                               AND p.tgname = g.tgname
                               AND p.tgfoid = g.tgfoid)))
       AND EXISTS (SELECT FROM chain c
                     JOIN vm.migration_touch_roots r ON r.trigger_oid = c.oid
                    WHERE c.parentid = 0))
$f$;

CREATE OR REPLACE FUNCTION vm.capture_new_tables() RETURNS integer
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_changed oid;
BEGIN
    SELECT t.relid INTO v_changed
      FROM vm.rewrite_nodes t JOIN pg_catalog.pg_class c ON c.oid = t.relid
     WHERE NOT t.history AND t.stamp IS DISTINCT FROM vm.capture_stamp(t.relid)
     LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION USING ERRCODE = 'VM004', MESSAGE = pg_catalog.format(
            'a Change history capture trigger of the new table %s was changed during the migration',
            v_changed::pg_catalog.regclass);
    END IF;
    RETURN vm.install_capture(NULL);
END
$f$;

-- Whether the table `p_table` has its whole capture: the triggers as
-- `vm.capture_new_tables()` makes them, enabled, and no other trigger
-- calling a function of `vm`.
CREATE OR REPLACE FUNCTION vm.capture_whole(p_table oid) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
SELECT NOT EXISTS (
    SELECT FROM (VALUES
        ('vm_capture_insert', 4, 'vm.capture()'::pg_catalog.regprocedure, NULL, 'vm_new'),
        ('vm_capture_update', 16, 'vm.capture()'::pg_catalog.regprocedure, 'vm_old', 'vm_new'),
        ('vm_capture_update_pair', 17, 'vm.capture_pair()'::pg_catalog.regprocedure, NULL, NULL),
        ('vm_capture_delete', 8, 'vm.capture()'::pg_catalog.regprocedure, 'vm_old', NULL),
        ('vm_capture_truncate', 34, 'vm.capture_truncate()'::pg_catalog.regprocedure, NULL, NULL))
        AS w(name, tgtype, fn, oldt, newt)
     WHERE (w.tgtype <> 17 OR EXISTS (SELECT FROM pg_catalog.pg_class c WHERE c.oid = p_table AND c.relkind = 'r'))
       AND NOT EXISTS (
        SELECT FROM pg_catalog.pg_trigger g
         WHERE g.tgrelid = p_table
           AND (g.tgname = w.name OR (w.tgtype = 17 AND g.tgname ~ '^vm_capture_update_pair_[1-9][0-9]*$'))
           AND g.tgtype = w.tgtype AND g.tgfoid = w.fn
           AND g.tgenabled IN ('O', 'A') AND g.tgqual IS NULL
           AND g.tgnargs = 0 AND coalesce(pg_catalog.array_length(g.tgattr::int2[], 1), 0) = 0
           AND NOT g.tgdeferrable AND g.tgconstraint = 0
           AND g.tgoldtable IS NOT DISTINCT FROM w.oldt
           AND g.tgnewtable IS NOT DISTINCT FROM w.newt))
   AND (SELECT pg_catalog.count(*) FROM pg_catalog.pg_trigger g
      JOIN pg_catalog.pg_proc p ON p.oid = g.tgfoid
     WHERE g.tgrelid = p_table AND p.pronamespace = 'vm'::pg_catalog.regnamespace
       AND g.tgfoid <> 'vm.capture_touch()'::pg_catalog.regprocedure)
       = (SELECT CASE WHEN c.relkind = 'r' THEN 5 ELSE 4 END FROM pg_catalog.pg_class c WHERE c.oid = p_table)
   AND NOT EXISTS (SELECT FROM pg_catalog.pg_trigger g
                    WHERE g.tgrelid = p_table
                      AND g.tgfoid = 'vm.capture_touch()'::pg_catalog.regprocedure
                      AND NOT vm.partition_touch_ok(g.oid))
   AND (NOT EXISTS (SELECT FROM vm.migration_audit)
        OR NOT EXISTS (SELECT FROM pg_catalog.pg_class c
                        WHERE c.oid = p_table AND (c.relkind = 'p' OR c.relispartition))
        OR EXISTS (SELECT FROM pg_catalog.pg_trigger g
                    WHERE g.tgrelid = p_table AND vm.partition_touch_ok(g.oid)))
$f$;

-- Puts the capture back whole (blackbox/CONTRACT.md, "What something else
-- changed"): on every table of the migration role's without its whole
-- capture, every trigger calling a function of `vm` is dropped and the
-- expected ones are made again (so one found disabled, missing, renamed or
-- replaced is as the platform makes it). Answers the tables the platform
-- may not put the capture on (another role's) that are without it.
-- Called by the host as the platform's role, outside any migration.
CREATE OR REPLACE FUNCTION vm.restore_capture() RETURNS TABLE (uncaptured text)
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_trigger record;
    v_root oid;
    v_touch record;
BEGIN
    -- A change outside the host could have disabled only the statement
    -- trigger. Its abandoned pairs are the only committed ones visible
    -- here: concurrent writers stage and consume in their own transaction.
    DELETE FROM vm.update_pairs;
    -- A partition without its touch clone is restored with its whole
    -- tree: dropping the root's trigger removes every clone, then the
    -- installation below makes it again and Postgres clones it again.
    FOR v_root IN
        SELECT DISTINCT pg_catalog.pg_partition_root(c.oid) AS root
          FROM pg_catalog.pg_class c
          JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE c.relkind IN ('r', 'p')
           AND n.nspname <> 'vm' AND n.nspname <> 'information_schema'
           AND pg_catalog.left(n.nspname, 3) <> 'pg_'
           AND pg_catalog.pg_has_role(c.relowner, 'USAGE')
           AND NOT vm.capture_whole(c.oid)
    LOOP
        FOR v_touch IN
            SELECT g.tgname, g.tgrelid::pg_catalog.regclass AS relation
              FROM pg_catalog.pg_trigger g
             WHERE g.tgrelid = v_root
               AND g.tgfoid = 'vm.capture_touch()'::pg_catalog.regprocedure
        LOOP
            EXECUTE pg_catalog.format('DROP TRIGGER %I ON %s', v_touch.tgname, v_touch.relation);
        END LOOP;
    END LOOP;
    FOR v_trigger IN
        SELECT g.tgname, g.tgrelid::pg_catalog.regclass AS relation
          FROM pg_catalog.pg_trigger g
          JOIN pg_catalog.pg_proc p ON p.oid = g.tgfoid
          JOIN pg_catalog.pg_class c ON c.oid = g.tgrelid
          JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE p.pronamespace = 'vm'::pg_catalog.regnamespace AND NOT g.tgisinternal
           AND c.relkind IN ('r', 'p')
           AND n.nspname <> 'vm' AND n.nspname <> 'information_schema'
           AND pg_catalog.left(n.nspname, 3) <> 'pg_'
           AND pg_catalog.pg_has_role(c.relowner, 'USAGE')
           AND NOT vm.capture_whole(c.oid)
         ORDER BY g.tgrelid, g.tgname
    LOOP
        EXECUTE pg_catalog.format('DROP TRIGGER %I ON %s', v_trigger.tgname, v_trigger.relation);
    END LOOP;
    PERFORM vm.capture_new_tables();
    RETURN QUERY
        SELECT n.nspname::text || '.' || c.relname::text
          FROM pg_catalog.pg_class c
          JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE c.relkind IN ('r', 'p')
           AND n.nspname <> 'vm' AND n.nspname <> 'information_schema'
           AND pg_catalog.left(n.nspname, 3) <> 'pg_'
           AND NOT vm.capture_whole(c.oid)
         ORDER BY 1;
END
$f$;

-- What the structure and the capture of every table outside `vm` are, as
-- a digest per table (blackbox/CONTRACT.md, "What something else
-- changed"; research part F): the values of its `pg_class` row that make
-- it what it is (object id, name, schema, owner, kind, persistence,
-- partition), the object id and `xmin` of each of its `pg_attribute` and
-- `pg_trigger` rows, and its `pg_inherits` rows. Ordinary maintenance
-- (`VACUUM`, `VACUUM FULL`, `CLUSTER`, `REINDEX`, `ANALYZE`) changes none of
-- these; disabling, enabling, dropping, renaming or making a trigger, and
-- adding, dropping or retyping a column, change one. Neither `ctid` nor
-- `pg_class`'s `xmin` is used: maintenance moves them. The host keeps the
-- answer in the platform database and compares.
CREATE OR REPLACE FUNCTION vm.structure_state() RETURNS TABLE (table_name text, digest text)
LANGUAGE sql STABLE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
SELECT n.nspname::text || '.' || c.relname::text,
       pg_catalog.encode(pg_catalog.sha256(pg_catalog.convert_to(pg_catalog.concat_ws('|',
           c.oid::text, c.relname::text, n.nspname::text, c.relowner::text, c.relkind::text,
           c.relpersistence::text, c.relispartition::text,
           (SELECT pg_catalog.string_agg(a.attnum::text || ':' || a.xmin::text, ',' ORDER BY a.attnum)
              FROM pg_catalog.pg_attribute a WHERE a.attrelid = c.oid),
           (SELECT pg_catalog.string_agg(g.oid::text || ':' || g.xmin::text, ',' ORDER BY g.oid)
              FROM pg_catalog.pg_trigger g WHERE g.tgrelid = c.oid),
           (SELECT pg_catalog.string_agg(i.inhparent::text || ':' || i.inhseqno::text, ',' ORDER BY i.inhseqno)
              FROM pg_catalog.pg_inherits i WHERE i.inhrelid = c.oid)), 'UTF8')), 'hex')
  FROM pg_catalog.pg_class c
  JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
 WHERE c.relkind IN ('r', 'p')
   AND n.nspname <> 'vm' AND n.nspname <> 'information_schema'
   AND pg_catalog.left(n.nspname, 3) <> 'pg_'
 ORDER BY 1
$f$;

-- The check before the commit of every read-write transaction the host
-- runs on the own database (blackbox/CONTRACT.md, "Checked before every
-- commit that could carry a change"; ADR 0017; research part F): raises
-- VM004 while this session holds a lock on a relation of a mode that
-- reading and writing rows never takes (`SHARE UPDATE EXCLUSIVE` or
-- stronger). Every change of a table's structure or of the capture takes
-- one and keeps it until the transaction ends; one made in a
-- subtransaction that was rolled back was let go with it, and so was what
-- it changed. The host sends it in the same simple query as the `COMMIT`,
-- after `SET CONSTRAINTS ALL IMMEDIATE` and `CLOSE ALL`, so a raised error
-- turns the commit into a rollback and nothing runs in between. The
-- runtime role may call it itself, to no end: it reads the lock manager's
-- own view of this session, and it cannot be replaced (the platform's
-- role owns it and `vm`).
CREATE OR REPLACE FUNCTION vm.before_commit() RETURNS void
LANGUAGE plpgsql VOLATILE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
BEGIN
    IF EXISTS (SELECT FROM pg_catalog.pg_locks l
                WHERE l.locktype = 'relation'
                  AND l.pid = pg_catalog.pg_backend_pid()
                  AND l.mode IN ('ShareUpdateExclusiveLock', 'ShareLock', 'ShareRowExclusiveLock',
                                 'ExclusiveLock', 'AccessExclusiveLock')) THEN
        RAISE EXCEPTION USING ERRCODE = 'VM004',
            MESSAGE = 'the transaction changed the structure of a table or the Change history capture, or locked, analyzed or refreshed a table, which only a migration may: an Application''s structure changes in migrations only. Everything the transaction did was rolled back';
    END IF;
END
$f$;

-- Which catalog rows the capture triggers of every table are: one row per
-- table outside `vm`, with its capture triggers (those named like the
-- platform's; another trigger calling a function of `vm` is
-- `capture-missing`, below) as their names and the
-- identity of their `pg_trigger` tuples (object id, `xmin`, `ctid`).
-- Disabling, enabling, renaming, replacing or dropping one gives another
-- tuple, also when it is put back, so the host compares what this answers
-- before and after each migration (kept in the host's memory, not here).
CREATE OR REPLACE FUNCTION vm.capture_state()
RETURNS TABLE (table_oid oid, table_name text, triggers text)
LANGUAGE sql STABLE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
SELECT c.oid, c.oid::pg_catalog.regclass::text,
       coalesce((SELECT pg_catalog.string_agg(
                            pg_catalog.format('%s|%s|%s|%s|%s', g.tgname, g.oid, g.xmin, g.ctid, g.tgenabled),
                            ';' ORDER BY g.oid)
                   FROM pg_catalog.pg_trigger g
                  WHERE g.tgrelid = c.oid
                    AND g.tgname LIKE 'vm\_capture\_%'), '')
  FROM pg_catalog.pg_class c
  JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
 WHERE c.relkind IN ('r', 'p')
   AND n.nspname <> 'vm' AND n.nspname <> 'information_schema'
   AND pg_catalog.left(n.nspname, 3) <> 'pg_'
$f$;

-- Whether what the role `p_owner` owns is code of the Application's for
-- `index-code`: owned by any role but a superuser and the platform's role
-- of the database (which owns `vm`). Postgres's own functions, and a
-- trusted extension's, belong to the bootstrap superuser; nothing of the
-- platform's can be changed by a role of the Application's. Membership of
-- an extension says nothing: the migration role owns a trusted extension
-- it installs and may add its own code to it (`ALTER EXTENSION ... ADD`),
-- still owning that code (research part F, "An extension's membership is
-- not a mark of trust"). So every other owner is a role of the
-- Application's: the migration role, or the runtime role where a migration
-- let it create.
CREATE OR REPLACE FUNCTION vm.application_owned(p_owner oid) RETURNS boolean
LANGUAGE sql STABLE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
SELECT NOT EXISTS (SELECT FROM pg_catalog.pg_roles r WHERE r.oid = p_owner AND r.rolsuper)
   AND p_owner <> (SELECT n.nspowner FROM pg_catalog.pg_namespace n WHERE n.nspname = 'vm')
$f$;

-- Earlier forms had `vm.application_code(oid, oid)`, by extension
-- membership; it is gone.
DROP FUNCTION IF EXISTS vm.application_code(oid, oid);

-- What the platform refuses at the end of a migration, one row per
-- finding: the rule (as the answer names it) and what was found, where,
-- and what to do instead. No row: nothing to refuse. Called on the
-- migration role's own session. `security-definer`: "the migrations'" is
-- "the session's user owns" (`SESSION_USER`, which no statement of a
-- non-superuser changes), a function a migration added to an extension
-- among them. `index-code`: code a role of the Application's owns
-- (`vm.application_owned`), whatever extension it was added to.
-- `type-code`: a range type, whoever owns it, whose `subtype_diff` (which
-- ANALYZE calls for a column of the range or its multirange, as the
-- table's owner) is such code.
CREATE OR REPLACE FUNCTION vm.capture_problems()
RETURNS TABLE (rule text, message text)
LANGUAGE sql STABLE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
WITH tabs AS (
    SELECT c.oid, c.relkind FROM pg_catalog.pg_class c
      JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
     WHERE c.relkind IN ('r', 'p')
       AND n.nspname <> 'vm' AND n.nspname <> 'information_schema'
       AND pg_catalog.left(n.nspname, 3) <> 'pg_'),
want(name, tgtype, fn, oldt, newt) AS (VALUES
    ('vm_capture_insert', 4, 'vm.capture()'::pg_catalog.regprocedure, NULL, 'vm_new'),
    ('vm_capture_update', 16, 'vm.capture()'::pg_catalog.regprocedure, 'vm_old', 'vm_new'),
    ('vm_capture_update_pair', 17, 'vm.capture_pair()'::pg_catalog.regprocedure, NULL, NULL),
    ('vm_capture_delete', 8, 'vm.capture()'::pg_catalog.regprocedure, 'vm_old', NULL),
    ('vm_capture_truncate', 34, 'vm.capture_truncate()'::pg_catalog.regprocedure, NULL, NULL)),
vm_functions AS (
    SELECT p.oid FROM pg_catalog.pg_proc p WHERE p.pronamespace = 'vm'::pg_catalog.regnamespace)
SELECT 'capture-missing',
       pg_catalog.format('the table %s is without its whole Change history capture: its trigger %s is missing, disabled or altered. The platform puts its capture triggers (named vm_capture_...) on every table; leave them as they are: do not drop, disable, rename or replace them', t.oid::pg_catalog.regclass, w.name)
  FROM tabs t CROSS JOIN want w
 WHERE (w.tgtype <> 17 OR t.relkind = 'r') AND NOT EXISTS (
    SELECT FROM pg_catalog.pg_trigger g
     WHERE g.tgrelid = t.oid
       AND (g.tgname = w.name OR (w.tgtype = 17 AND g.tgname ~ '^vm_capture_update_pair_[1-9][0-9]*$'))
       AND g.tgtype = w.tgtype AND g.tgfoid = w.fn
       AND g.tgenabled IN ('O', 'A') AND g.tgqual IS NULL
       AND g.tgnargs = 0 AND coalesce(pg_catalog.array_length(g.tgattr::int2[], 1), 0) = 0
       AND NOT g.tgdeferrable AND g.tgconstraint = 0
       AND g.tgoldtable IS NOT DISTINCT FROM w.oldt
       AND g.tgnewtable IS NOT DISTINCT FROM w.newt)
UNION ALL
SELECT 'capture-missing',
       pg_catalog.format('the trigger %s on %s calls the platform''s function %s and is not one of its capture triggers: drop it; a trigger of the Application''s calls a function of the Application''s',
                         g.tgname, g.tgrelid::pg_catalog.regclass, g.tgfoid::pg_catalog.regprocedure)
  FROM pg_catalog.pg_trigger g
 WHERE g.tgfoid IN (SELECT oid FROM vm_functions)
   AND NOT (g.tgfoid = 'vm.capture_touch()'::pg_catalog.regprocedure
            AND vm.partition_touch_ok(g.oid))
   AND NOT EXISTS (
       SELECT FROM tabs t CROSS JOIN want w
        WHERE t.oid = g.tgrelid AND w.fn = g.tgfoid AND w.tgtype = g.tgtype
          AND (w.tgtype <> 17 OR t.relkind = 'r')
          AND (g.tgname = w.name OR (w.tgtype = 17 AND g.tgname ~ '^vm_capture_update_pair_[1-9][0-9]*$'))
          AND NOT EXISTS (SELECT FROM pg_catalog.pg_trigger other
                           WHERE other.tgrelid = g.tgrelid AND other.tgfoid = g.tgfoid
                             AND other.tgtype = g.tgtype AND other.oid <> g.oid))
UNION ALL
SELECT 'capture-missing',
       pg_catalog.format('the table %s is without its partition-touch capture trigger: leave the platform''s capture triggers (named vm_capture_...) alone; reinstall them by restoring this Version''s migration or restarting the platform',
                         t.oid::pg_catalog.regclass)
  FROM tabs t
  JOIN pg_catalog.pg_class c ON c.oid = t.oid
 WHERE (c.relkind = 'p' OR c.relispartition)
   AND EXISTS (SELECT FROM vm.migration_audit)
   AND NOT EXISTS (SELECT FROM pg_catalog.pg_trigger g
                    WHERE g.tgrelid = t.oid AND vm.partition_touch_ok(g.oid))
UNION ALL
SELECT 'deferrable',
       pg_catalog.format('the constraint %s on %s is DEFERRABLE: its work would run at the commit, after the platform''s checks. Declare it NOT DEFERRABLE (the default)',
                         co.conname, co.conrelid::pg_catalog.regclass)
  FROM pg_catalog.pg_constraint co
  JOIN pg_catalog.pg_namespace n ON n.oid = co.connamespace
 WHERE co.condeferrable AND co.conrelid <> 0
   AND n.nspname <> 'vm' AND n.nspname <> 'information_schema'
   AND pg_catalog.left(n.nspname, 3) <> 'pg_'
UNION ALL
SELECT 'deferrable',
       pg_catalog.format('the trigger %s on %s is DEFERRABLE: its work would run at the commit, after the platform''s checks. Make it an ordinary trigger, or a constraint trigger NOT DEFERRABLE',
                         g.tgname, g.tgrelid::pg_catalog.regclass)
  FROM pg_catalog.pg_trigger g
 WHERE g.tgdeferrable AND NOT g.tgisinternal AND g.tgconstraint = 0
UNION ALL
SELECT 'json-cast',
       pg_catalog.format('the cast from %s to %s runs the function %s, which Postgres would call inside the Change history capture with the platform''s rights: drop the cast (DROP CAST (%s AS %s)) and call the function where the conversion is wanted',
                         c.castsource::pg_catalog.regtype, c.casttarget::pg_catalog.regtype,
                         c.castfunc::pg_catalog.regprocedure,
                         c.castsource::pg_catalog.regtype, c.casttarget::pg_catalog.regtype)
  FROM pg_catalog.pg_cast c
  JOIN pg_catalog.pg_proc p ON p.oid = c.castfunc
  JOIN pg_catalog.pg_language l ON l.oid = p.prolang
 WHERE c.casttarget IN ('pg_catalog.json'::pg_catalog.regtype, 'pg_catalog.jsonb'::pg_catalog.regtype)
   AND c.castsource >= 16384 AND l.lanname NOT IN ('c', 'internal')
UNION ALL
SELECT 'in-vm',
       pg_catalog.format('the extension %s is in the platform''s schema vm, which holds only the platform''s: create it in a schema of the Application''s (CREATE EXTENSION %s SCHEMA public)',
                         e.extname, e.extname)
  FROM pg_catalog.pg_extension e
 WHERE e.extnamespace = 'vm'::pg_catalog.regnamespace
UNION ALL
SELECT 'in-vm',
       pg_catalog.format('the %s %s in the platform''s schema vm is not the platform''s: the schema vm holds only the platform''s; make it in a schema of the Application''s', o.kind, o.name)
  FROM (SELECT 'function' AS kind, p.oid::pg_catalog.regprocedure::text AS name, p.proowner AS owner
          FROM pg_catalog.pg_proc p WHERE p.pronamespace = 'vm'::pg_catalog.regnamespace
        UNION ALL
        SELECT 'relation', c.oid::pg_catalog.regclass::text, c.relowner
          FROM pg_catalog.pg_class c WHERE c.relnamespace = 'vm'::pg_catalog.regnamespace
        UNION ALL
        SELECT 'type', t.oid::pg_catalog.regtype::text, t.typowner
          FROM pg_catalog.pg_type t WHERE t.typnamespace = 'vm'::pg_catalog.regnamespace
        UNION ALL
        SELECT 'operator', o.oid::pg_catalog.regoperator::text, o.oprowner
          FROM pg_catalog.pg_operator o WHERE o.oprnamespace = 'vm'::pg_catalog.regnamespace
        UNION ALL
        SELECT 'operator class', oc.opcname::text, oc.opcowner
          FROM pg_catalog.pg_opclass oc WHERE oc.opcnamespace = 'vm'::pg_catalog.regnamespace
        UNION ALL
        SELECT 'operator family', of.opfname::text, of.opfowner
          FROM pg_catalog.pg_opfamily of WHERE of.opfnamespace = 'vm'::pg_catalog.regnamespace
        UNION ALL
        SELECT 'collation', co.collname::text, co.collowner
          FROM pg_catalog.pg_collation co WHERE co.collnamespace = 'vm'::pg_catalog.regnamespace
        UNION ALL
        SELECT 'conversion', cv.conname::text, cv.conowner
          FROM pg_catalog.pg_conversion cv WHERE cv.connamespace = 'vm'::pg_catalog.regnamespace
        UNION ALL
        SELECT 'text search configuration', ts.cfgname::text, ts.cfgowner
          FROM pg_catalog.pg_ts_config ts WHERE ts.cfgnamespace = 'vm'::pg_catalog.regnamespace
        UNION ALL
        SELECT 'text search dictionary', td.dictname::text, td.dictowner
          FROM pg_catalog.pg_ts_dict td WHERE td.dictnamespace = 'vm'::pg_catalog.regnamespace
        UNION ALL
        SELECT 'statistics object', se.stxname::text, se.stxowner
          FROM pg_catalog.pg_statistic_ext se WHERE se.stxnamespace = 'vm'::pg_catalog.regnamespace) o
 WHERE o.owner <> (SELECT n.nspowner FROM pg_catalog.pg_namespace n WHERE n.nspname = 'vm')
UNION ALL
SELECT 'security-definer',
       pg_catalog.format('the %s %s is SECURITY DEFINER: Postgres would run it with the rights of the role that owns the Application''s tables, which can switch the Change history capture off, whoever calls it. The runtime role may already read and write every table the migrations make: declare it SECURITY INVOKER (the default)',
                         CASE p.prokind WHEN 'p' THEN 'procedure' ELSE 'function' END,
                         p.oid::pg_catalog.regprocedure)
  FROM pg_catalog.pg_proc p
 WHERE p.prosecdef AND pg_catalog.pg_get_userbyid(p.proowner) = SESSION_USER
UNION ALL
SELECT 'index-code',
       pg_catalog.format('the %s %s calls %s, which a role of the Application''s owns: Postgres''s autovacuum would run it with the rights of the role that owns the Application''s tables, outside any transaction of the platform''s. Index or analyze Postgres''s own functions and operators only (or an extension''s), or keep the computed value in a column of its own',
                         x.what, x.name, x.called)
  FROM (SELECT DISTINCT
               CASE d.classid WHEN 'pg_catalog.pg_class'::pg_catalog.regclass THEN 'index'
                              WHEN 'pg_catalog.pg_constraint'::pg_catalog.regclass THEN 'exclusion constraint'
                              ELSE 'extended statistic' END AS what,
               CASE d.classid WHEN 'pg_catalog.pg_class'::pg_catalog.regclass
                                   THEN d.objid::pg_catalog.regclass::text
                              WHEN 'pg_catalog.pg_constraint'::pg_catalog.regclass
                                   THEN (SELECT co.conname::text FROM pg_catalog.pg_constraint co WHERE co.oid = d.objid)
                              ELSE (SELECT se.stxname::text FROM pg_catalog.pg_statistic_ext se WHERE se.oid = d.objid) END AS name,
               CASE d.refclassid WHEN 'pg_catalog.pg_proc'::pg_catalog.regclass
                                      THEN 'the function ' || d.refobjid::pg_catalog.regprocedure::text
                                 WHEN 'pg_catalog.pg_operator'::pg_catalog.regclass
                                      THEN (SELECT 'the operator ' || o.oid::pg_catalog.regoperator::text
                                                   || ' (its function ' || o.oprcode::pg_catalog.regprocedure::text || ')'
                                              FROM pg_catalog.pg_operator o WHERE o.oid = d.refobjid)
                                 WHEN 'pg_catalog.pg_cast'::pg_catalog.regclass
                                      THEN 'the cast ' || (SELECT ca.castsource::pg_catalog.regtype::text || ' AS ' || ca.casttarget::pg_catalog.regtype::text
                                                                  || ' (its function ' || ca.castfunc::pg_catalog.regprocedure::text || ')'
                                                             FROM pg_catalog.pg_cast ca WHERE ca.oid = d.refobjid)
                                 ELSE 'the domain ' || d.refobjid::pg_catalog.regtype::text END AS called
          FROM pg_catalog.pg_depend d
         WHERE (d.classid = 'pg_catalog.pg_statistic_ext'::pg_catalog.regclass
                OR (d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass
                    AND EXISTS (SELECT FROM pg_catalog.pg_class i
                                 WHERE i.oid = d.objid AND i.relkind IN ('i', 'I')))
                OR (d.classid = 'pg_catalog.pg_constraint'::pg_catalog.regclass
                    AND EXISTS (SELECT FROM pg_catalog.pg_constraint co
                                 WHERE co.oid = d.objid AND co.contype = 'x')))
           AND ((d.refclassid = 'pg_catalog.pg_proc'::pg_catalog.regclass
                 AND EXISTS (SELECT FROM pg_catalog.pg_proc p
                              WHERE p.oid = d.refobjid AND vm.application_owned(p.proowner)))
             OR (d.refclassid = 'pg_catalog.pg_operator'::pg_catalog.regclass
                 AND EXISTS (SELECT FROM pg_catalog.pg_operator o
                              WHERE o.oid = d.refobjid
                                AND EXISTS (SELECT FROM pg_catalog.pg_proc p
                                             WHERE p.oid = o.oprcode AND vm.application_owned(p.proowner))))
             OR (d.refclassid = 'pg_catalog.pg_cast'::pg_catalog.regclass
                 AND EXISTS (SELECT FROM pg_catalog.pg_cast ca
                              WHERE ca.oid = d.refobjid AND ca.castfunc <> 0
                                AND EXISTS (SELECT FROM pg_catalog.pg_proc p
                                             WHERE p.oid = ca.castfunc AND vm.application_owned(p.proowner))))
             OR (d.refclassid = 'pg_catalog.pg_type'::pg_catalog.regclass
                 AND EXISTS (SELECT FROM pg_catalog.pg_type t
                              WHERE t.oid = d.refobjid AND t.typtype = 'd'
                                AND vm.application_owned(t.typowner))))) x
UNION ALL
SELECT 'type-code',
       pg_catalog.format('the range type %s has the subtype_diff %s, which a role of the Application''s owns: Postgres''s autovacuum would run it with the rights of the role that owns the Application''s tables, on any table with a column of the type, outside any transaction of the platform''s. Leave subtype_diff out, or make it one of Postgres''s own (float8mi, int4range_subdiff)',
                         r.rngtypid::pg_catalog.regtype, r.rngsubdiff::pg_catalog.regprocedure)
  FROM pg_catalog.pg_range r
  JOIN pg_catalog.pg_proc p ON p.oid = r.rngsubdiff
 WHERE vm.application_owned(p.proowner)
$f$;

-- The migrations recorded, in order: what the host compares a Version's
-- list with, and reads back after recording. `sql_sha256` is computed
-- from the text kept, not taken from the record.
CREATE OR REPLACE FUNCTION vm.applied_migrations()
RETURNS TABLE (place integer, name text, sha256 text, sql_sha256 text)
LANGUAGE sql STABLE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
SELECT m.position, m.name, m.sha256,
       pg_catalog.encode(pg_catalog.sha256(pg_catalog.convert_to(m.sql, 'UTF8')), 'hex')
  FROM vm.migrations m
 ORDER BY m.position
$f$;

-- Records one migration as applied. Only with the identity the host
-- attaches for this, after the Version's last migration and its checks
-- (`actor` `platform`), which a migration cannot make: it does not have
-- the keys.
CREATE OR REPLACE FUNCTION vm.record_migration(p_position integer, p_name text, p_sql text)
RETURNS void
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
BEGIN
    IF (vm.attached() ->> 'actor') IS DISTINCT FROM 'platform' THEN
        RAISE EXCEPTION USING ERRCODE = '42501',
            MESSAGE = 'only the platform records a migration';
    END IF;
    INSERT INTO vm.migrations (position, name, sha256, sql)
    VALUES (p_position, p_name,
            pg_catalog.encode(pg_catalog.sha256(pg_catalog.convert_to(p_sql, 'UTF8')), 'hex'),
            p_sql);
END
$f$;

-- What the tables outside `vm` and the enum types are, for the changes of
-- structure that change data (blackbox/CONTRACT.md, "Changes of structure
-- that change data"): `tables`, by object id, each with its schema `s`,
-- name `n`, file node `f` (a new one when Postgres writes the rows anew;
-- 0 for a partitioned table), columns `c` (number, name, type as
-- `format_type` prints it under this function's search path, which names
-- every type that is not Postgres's own with its schema, type's object id;
-- dropped ones left out) and partitions `p` (object ids); and `enums`, each
-- value by its object id, which renaming it keeps: [type, label]. Called
-- by the host on the migration role's session at the start of each
-- migration, kept in the host's memory, and given back to
-- `vm.record_structure` at its end. Reads only the catalog.
CREATE OR REPLACE FUNCTION vm.structure_snapshot() RETURNS jsonb
LANGUAGE sql STABLE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
SELECT pg_catalog.jsonb_build_object(
    'tables', coalesce((
        SELECT pg_catalog.jsonb_object_agg(c.oid::text, pg_catalog.jsonb_build_object(
                   's', n.nspname::text,
                   'n', c.relname::text,
                   'f', c.relfilenode::text,
                   'c', coalesce((
                        SELECT pg_catalog.jsonb_agg(pg_catalog.jsonb_build_array(
                                   a.attnum, a.attname::text,
                                   pg_catalog.format_type(a.atttypid, a.atttypmod),
                                   a.atttypid::text) ORDER BY a.attnum)
                          FROM pg_catalog.pg_attribute a
                         WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped), '[]'::jsonb),
                   'p', coalesce((
                        SELECT pg_catalog.jsonb_agg(i.inhrelid::text ORDER BY i.inhrelid)
                          FROM pg_catalog.pg_inherits i
                          JOIN pg_catalog.pg_class k ON k.oid = i.inhrelid
                         WHERE i.inhparent = c.oid AND k.relispartition AND k.relkind IN ('r', 'p')), '[]'::jsonb)))
          FROM pg_catalog.pg_class c
          JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE c.relkind IN ('r', 'p')
           AND n.nspname <> 'vm' AND n.nspname <> 'information_schema'
           AND pg_catalog.left(n.nspname, 3) <> 'pg_'), '{}'::jsonb),
    'enums', coalesce((
        SELECT pg_catalog.jsonb_object_agg(e.oid::text,
                   pg_catalog.jsonb_build_array(e.enumtypid::text, e.enumlabel::text))
          FROM pg_catalog.pg_enum e), '{}'::jsonb))
$f$;

-- Records, as entries of the outbox of kind `structure`, what the
-- migration that just ended changed of the structure of the tables there
-- were when it began (`p_before`, `vm.structure_snapshot()` then), against
-- what the catalog says now (blackbox/CONTRACT.md, "Changes of structure
-- that change data"); answers how many. Only with the identity the host
-- attaches for this at the end of each migration (`actor` `platform`,
-- with the Contributor and the migration's name), which a migration
-- cannot make: it does not have the keys. The entries have `actor`
-- `migration`, that Contributor and that migration. On a table there is
-- still: `column-dropped`, `column-type`, `table-rewritten` (a new file
-- node and no `column-type` entry; on a partitioned table, when a table
-- under it was), `enum-value-renamed` (one per value renamed, on every
-- such table with a column of a type that holds it: a domain over it, an
-- array, a range or multirange over it, a composite type or row type with
-- an attribute of it, at any depth), `partition-attached` (a table that
-- was there, attached) and `partition-detached` (detached or dropped),
-- under the table's name now. On a table that is gone, or whose name
-- another table has now, and that was not a partition: `table-dropped` or
-- `table-replaced`, under the name it had.
CREATE OR REPLACE FUNCTION vm.record_structure(p_before jsonb) RETURNS integer
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_who jsonb := vm.attached();
    v_now jsonb;
    v_at timestamptz := pg_catalog.clock_timestamp();
    v_made integer;
    v_enums oid[] := '{}';
    v_types oid[] := '{}';
BEGIN
    IF (v_who ->> 'actor') IS DISTINCT FROM 'platform' OR (v_who ->> 'migration') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '42501',
            MESSAGE = 'only the platform records a change of structure';
    END IF;
    v_now := vm.structure_snapshot();
    -- The types whose values hold a renamed enum's: the enum, and every
    -- domain over one of these, array of one, range over one and its
    -- multirange, and composite type with an attribute of one (a table's
    -- row type among them), to any depth; as pairs (enum, type). Looked
    -- for only when a label changed: the statement that would look costs
    -- its plan's start (a hash table for the recursion) even when it finds
    -- nothing, about 5 ms (research section 13).
    IF EXISTS (SELECT FROM pg_catalog.jsonb_each(p_before -> 'enums') o
                 JOIN pg_catalog.jsonb_each(v_now -> 'enums') w ON w.key = o.key
                WHERE (w.value ->> 1) IS DISTINCT FROM (o.value ->> 1)) THEN
        WITH RECURSIVE renamed AS (
            SELECT DISTINCT (o.value ->> 0)::oid AS typid
              FROM pg_catalog.jsonb_each(p_before -> 'enums') o
              JOIN pg_catalog.jsonb_each(v_now -> 'enums') w ON w.key = o.key
             WHERE (w.value ->> 1) IS DISTINCT FROM (o.value ->> 1)),
        holding (enum, typid) AS (
            SELECT r.typid, r.typid FROM renamed r
            UNION
            SELECT h.enum, x.typid
              FROM holding h
              CROSS JOIN LATERAL (
                  SELECT t.oid FROM pg_catalog.pg_type t
                   WHERE t.typtype = 'd' AND t.typbasetype = h.typid
                  UNION ALL
                  SELECT u.typarray FROM pg_catalog.pg_type u
                   WHERE u.oid = h.typid AND u.typarray <> 0
                  UNION ALL
                  SELECT g.rngtypid FROM pg_catalog.pg_range g WHERE g.rngsubtype = h.typid
                  UNION ALL
                  SELECT g.rngmultitypid FROM pg_catalog.pg_range g WHERE g.rngsubtype = h.typid
                  UNION ALL
                  SELECT c.oid FROM pg_catalog.pg_attribute a
                    JOIN pg_catalog.pg_type c ON c.typrelid = a.attrelid
                   WHERE a.atttypid = h.typid AND a.attnum > 0 AND NOT a.attisdropped) x(typid))
        SELECT coalesce(pg_catalog.array_agg(h.enum ORDER BY h.enum, h.typid), '{}'),
               coalesce(pg_catalog.array_agg(h.typid ORDER BY h.enum, h.typid), '{}')
          INTO v_enums, v_types
          FROM holding h;
    END IF;
    WITH b AS (
        SELECT t.key AS id, t.value ->> 's' AS s, t.value ->> 'n' AS n, t.value AS v
          FROM pg_catalog.jsonb_each(p_before -> 'tables') t),
    a AS (
        SELECT t.key AS id, t.value ->> 's' AS s, t.value ->> 'n' AS n, t.value AS v
          FROM pg_catalog.jsonb_each(v_now -> 'tables') t),
    kept AS (
        SELECT b.id, a.s, a.n, b.v AS bv, a.v AS av FROM b JOIN a ON a.id = b.id),
    bcols AS (
        SELECT k.id, (c.value ->> 0)::integer AS attnum, c.value ->> 1 AS name, c.value ->> 2 AS type
          FROM kept k CROSS JOIN LATERAL pg_catalog.jsonb_array_elements(k.bv -> 'c') c),
    acols AS (
        SELECT k.id, (c.value ->> 0)::integer AS attnum, c.value ->> 1 AS name, c.value ->> 2 AS type,
               (c.value ->> 3)::oid AS typid
          FROM kept k CROSS JOIN LATERAL pg_catalog.jsonb_array_elements(k.av -> 'c') c),
    retyped AS (
        SELECT x.id, y.attnum, y.name, x.type AS from_type, y.type AS to_type
          FROM bcols x JOIN acols y ON y.id = x.id AND y.attnum = x.attnum
         WHERE y.type IS DISTINCT FROM x.type),
    renamed AS (
        SELECT (o.value ->> 0)::oid AS typid, o.value ->> 1 AS from_label, w.value ->> 1 AS to_label
          FROM pg_catalog.jsonb_each(p_before -> 'enums') o
          JOIN pg_catalog.jsonb_each(v_now -> 'enums') w ON w.key = o.key
         WHERE (w.value ->> 1) IS DISTINCT FROM (o.value ->> 1)),
    -- The types whose values hold a renamed enum's (v_enums, v_types).
    holding (enum, typid) AS (
        SELECT u.enum, u.typid
          FROM ROWS FROM (pg_catalog.unnest(v_enums), pg_catalog.unnest(v_types)) u(enum, typid)),
    -- Written anew, and no type change says why.
    rewritten AS (
        SELECT k.id FROM kept k
         WHERE (k.bv ->> 'f') <> '0' AND (k.av ->> 'f') IS DISTINCT FROM (k.bv ->> 'f')
           AND NOT EXISTS (SELECT FROM retyped r WHERE r.id = k.id)),
    -- What was a partition when the migration began: its own history has
    -- no entry of a change of structure; its parent's has.
    was_partition AS (
        SELECT ch.id FROM b CROSS JOIN LATERAL pg_catalog.jsonb_array_elements_text(b.v -> 'p') ch(id)),
    entries (s, n, place, structure) AS (
        SELECT b.s, b.n, 1,
               pg_catalog.jsonb_build_object('change',
                   CASE WHEN EXISTS (SELECT FROM a WHERE a.s = b.s AND a.n = b.n)
                        THEN 'table-replaced' ELSE 'table-dropped' END)
          FROM b
         WHERE (NOT EXISTS (SELECT FROM a WHERE a.id = b.id)
                OR EXISTS (SELECT FROM a WHERE a.s = b.s AND a.n = b.n AND a.id <> b.id))
           AND NOT EXISTS (SELECT FROM was_partition w WHERE w.id = b.id)
        UNION ALL
        SELECT k.s, k.n, 2, pg_catalog.jsonb_build_object('change', 'column-dropped', 'column', x.name)
          FROM bcols x JOIN kept k ON k.id = x.id
         WHERE NOT EXISTS (SELECT FROM acols y WHERE y.id = x.id AND y.attnum = x.attnum)
        UNION ALL
        SELECT k.s, k.n, 3, pg_catalog.jsonb_build_object('change', 'column-type', 'column', r.name,
                                                          'from', r.from_type, 'to', r.to_type)
          FROM retyped r JOIN kept k ON k.id = r.id
        UNION ALL
        SELECT k.s, k.n, 4, pg_catalog.jsonb_build_object('change', 'table-rewritten')
          FROM kept k
         WHERE EXISTS (SELECT FROM rewritten w WHERE w.id = k.id)
            OR ((k.av ->> 'f') = '0'
                AND NOT EXISTS (SELECT FROM retyped r WHERE r.id = k.id)
                AND EXISTS (SELECT FROM pg_catalog.pg_partition_tree(k.id::oid) u
                            JOIN rewritten w ON w.id = u.relid::oid::text
                           WHERE u.relid::oid OPERATOR(pg_catalog.<>) k.id::oid))
        UNION ALL
        SELECT k.s, k.n, 5, pg_catalog.jsonb_build_object('change', 'enum-value-renamed',
                   'type', pg_catalog.format_type(e.typid, NULL),
                   'from', e.from_label, 'to', e.to_label,
                   'columns', (SELECT pg_catalog.jsonb_agg(y.name ORDER BY y.attnum)
                                 FROM acols y
                                WHERE y.id = k.id
                                  AND y.typid IN (SELECT h.typid FROM holding h WHERE h.enum = e.typid)))
          FROM renamed e
          CROSS JOIN kept k
         WHERE EXISTS (SELECT FROM acols y
                        WHERE y.id = k.id
                          AND y.typid IN (SELECT h.typid FROM holding h WHERE h.enum = e.typid))
        UNION ALL
        SELECT k.s, k.n, 6, pg_catalog.jsonb_build_object('change', 'partition-attached',
                                                          'partition', p.s || '.' || p.n)
          FROM kept k
          CROSS JOIN LATERAL pg_catalog.jsonb_array_elements_text(k.av -> 'p') ch(id)
          JOIN a p ON p.id = ch.id
         WHERE NOT (k.bv -> 'p') @> pg_catalog.to_jsonb(ch.id)
           AND EXISTS (SELECT FROM b WHERE b.id = ch.id)
        UNION ALL
        SELECT k.s, k.n, 7, pg_catalog.jsonb_build_object('change', 'partition-detached',
                   'partition', coalesce((SELECT p.s || '.' || p.n FROM a p WHERE p.id = ch.id),
                                         (SELECT p.s || '.' || p.n FROM b p WHERE p.id = ch.id)))
          FROM kept k
          CROSS JOIN LATERAL pg_catalog.jsonb_array_elements_text(k.bv -> 'p') ch(id)
         WHERE NOT (k.av -> 'p') @> pg_catalog.to_jsonb(ch.id))
    INSERT INTO vm.outbox (at, schema_name, table_name, kind, key, old, new, changed,
                           user_id, application, actor, request, migration, structure)
    SELECT v_at, e.s, e.n, 'structure', NULL, NULL, NULL, NULL,
           v_who ->> 'user_id', v_who ->> 'application', 'migration', NULL,
           v_who ->> 'migration', e.structure
      FROM entries e
     ORDER BY e.s, e.n, e.place, e.structure::text;
    GET DIAGNOSTICS v_made = ROW_COUNT;
    RETURN v_made;
END
$f$;

-- A rewrite records each row it changed (blackbox/CONTRACT.md, "A rewrite
-- records each row it changed"; ADR 0017, third slice).
--
-- The host, on the migration role's own session and in the migration's
-- transaction:
--
-- - at the start of each migration, `vm.rewrite_begin` brings up to date
--   the tables it watches (`vm.rewrite_nodes`): every table there is (the
--   tables with history when the migration began), its name and its file
--   node; a partitioned table, its partitions;
-- - before a statement an earlier run saw write tables anew,
--   `vm.rewrite_before` reads the rows of those tables into
--   `vm.rewrite_rows`;
-- - after every statement, `vm.rewrites_seen()` says whether a watched
--   table has a new file node or its children may have changed. If so,
--   `vm.rewrite_after` installs capture on new descendants and says which tables with history
--   were written anew (each the highest above the table written anew in
--   its partition tree that had history when the migration began, by its
--   name then), watching from then on the partitions made under them, and
--   `vm.rewrite_record_after` reads their rows again and records each row
--   that differs (`vm.rewrite_record`).
--
-- The reading is done as the migration role, never with the platform's
-- rights: `vm.rewrite_before`, `vm.rewrite_read` and
-- `vm.rewrite_record_after` are SECURITY INVOKER, so whatever reading the
-- table runs (a policy, a cast) runs with the migration role's rights
-- only. No identity of the platform's is attached meanwhile: the
-- migration's own is, as for its statements.
--
-- What lets the reading put rows where the migration cannot is a token:
-- the host's tag over the transaction's key and the migration's identity,
-- made with the own database's keys (`vm.keys`, which the migration role
-- cannot read), passed as a parameter of the host's statements and from
-- there as an argument, never in a statement's text (which
-- `current_query()` would show to code running in it). Every function
-- that writes in `vm` checks it (`vm.rewrite_who`), and checks that the
-- statement running is one of the host's, by its exact text: code of the
-- migration's runs inside its own statements, whose text is the
-- migration's. The tables are the platform's role's alone; the functions
-- that write them are SECURITY DEFINER and touch nothing outside `vm` and
-- the catalog.
--
-- The platform's own SQLSTATEs, each with one meaning: VM001 no verifiable
-- identity, or a call that is not the host's; VM002 `TRUNCATE` of a table
-- with history; VM003 a cast to json of the Application's; VM004 a commit
-- refused while a strong lock is held (`vm.before_commit`); VM005 a
-- rewrite of a table whose rows cannot be paired; VM006 row security that
-- applies to a rewrite's reading; VM007 a partitioned `UPDATE` that moved
-- a row between partitions.
--
-- `vm.rewrite_nodes`: `stamp`, the trigger tuples checked at migration
-- end for a child first seen during the migration (the host has the
-- other tables' tuples); `history`, whether the table was there when the
-- migration began (a partition made by the migration is not, until the
-- next migration); `node`, its file node when last looked at (none for a
-- partitioned table); `kids`, a partitioned table's partitions when last
-- looked at (none for any other).
--
-- `vm.rewrite_mark`: one row, this transaction's count of rows written in
-- `pg_inherits` (`vm.rewrite_inherits()`) when the watched partitioned
-- tables' partitions were last noted. A table's partitions change only by
-- a row of `pg_inherits` written, which this count, the transaction's own,
-- counts at once, and which it keeps when a subtransaction is rolled back:
-- it only grows within the transaction (part I of
-- docs/research/change-history-out-of-reach.md, on 16, 17 and 18; it is
-- written out to the statistics, and begins again, only between
-- transactions). So after a statement whose count is the noted one, the
-- partitions are as noted, and are not read. Counted only with
-- `track_counts` on (a superuser's setting; on by default); with it off,
-- the count is unknown and the partitions are read after every statement.
CREATE UNLOGGED TABLE IF NOT EXISTS vm.rewrite_mark (
    inherits bigint
);
CREATE UNLOGGED TABLE IF NOT EXISTS vm.rewrite_nodes (
    relid oid PRIMARY KEY,
    node oid,
    s text NOT NULL,
    n text NOT NULL,
    history boolean NOT NULL,
    kids oid[]
);
ALTER TABLE vm.rewrite_nodes ADD COLUMN IF NOT EXISTS stamp text;
-- An ordinary child needs pairs for its parent's statements while its
-- own direct writes still follow the new-table rule.
ALTER TABLE vm.rewrite_nodes ADD COLUMN IF NOT EXISTS ordinary_child boolean NOT NULL DEFAULT false;

-- A new partition belongs to the highest ancestor that already had
-- history when the migration began. A detached subtree can have none.
CREATE OR REPLACE FUNCTION vm.partition_history(p_table oid) RETURNS oid
LANGUAGE sql STABLE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
SELECT t.relid
  FROM pg_catalog.pg_partition_ancestors(p_table) WITH ORDINALITY a(id, depth)
  JOIN vm.rewrite_nodes t ON t.relid = a.id AND t.history
 ORDER BY a.depth DESC LIMIT 1
$f$;

CREATE UNLOGGED TABLE IF NOT EXISTS vm.rewrite_columns (
    relid oid NOT NULL,
    phase smallint NOT NULL,
    attnum smallint NOT NULL,
    name text NOT NULL,
    virtual boolean NOT NULL,
    key smallint,
    PRIMARY KEY (relid, phase, attnum)
);
-- `id`: `BY DEFAULT`, as for the outbox, so that the roles of the
-- Application are refused for want of the right (`42501`) whatever they
-- send.
CREATE UNLOGGED TABLE IF NOT EXISTS vm.rewrite_rows (
    id bigint GENERATED BY DEFAULT AS IDENTITY,
    relid oid NOT NULL,
    phase smallint NOT NULL,
    j jsonb NOT NULL,
    n jsonb
);

-- The identity a token of the host's carries, once its tag is checked
-- against the keys and this transaction, and the statement running is one
-- of the host's own; raises VM001 otherwise.
CREATE OR REPLACE FUNCTION vm.rewrite_who(p_token text) RETURNS jsonb
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_who text;
    v_k1 bytea;
    v_k2 bytea;
    v_matches boolean;
BEGIN
    IF p_token IS NULL OR pg_catalog.length(p_token) <= 64
       OR pg_catalog.current_query() IS NULL
       OR pg_catalog.current_query() NOT IN (
           'SELECT vm.rewrite_begin($1)',
           'SELECT vm.rewrite_before($1, $2::pg_catalog.text[])',
           'SELECT r.relid, r.s, r.n, coalesce(r.read, true) AS read, r.rewrite_row, r.new_partition, r.touched, r.attached, r.maybe_rows FROM vm.rewrite_after($1) r WHERE r.rewrite_row OR r.new_partition',
           'SELECT vm.rewrite_record_after($1, $2::pg_catalog.oid[])',
           'SELECT vm.rewrite_done($1, false)',
           'SELECT vm.rewrite_done($1, true)') THEN
        RAISE EXCEPTION USING ERRCODE = 'VM001',
            MESSAGE = 'only the platform reads and records a rewrite';
    END IF;
    v_who := pg_catalog.substr(p_token, 65);
    SELECT k.k1, k.k2 INTO v_k1, v_k2 FROM vm.keys k;
    IF v_k1 IS NOT NULL AND v_k2 IS NOT NULL
       AND pg_catalog.encode(pg_catalog.sha256(v_k2 || pg_catalog.sha256(
               v_k1 || pg_catalog.convert_to(
                   'vm.rewrite v1' || pg_catalog.chr(10) || vm.transaction_key()
                   || pg_catalog.chr(10) || v_who,
                   'UTF8'))), 'hex')
           = pg_catalog.substr(p_token, 1, 64) THEN
        RETURN v_who::jsonb;
    END IF;
    IF pg_catalog.current_setting('transaction_read_only')::boolean THEN
        SELECT EXISTS (
            SELECT 1
              FROM vm.key_history h
             WHERE vm.transaction_key() = ANY(h.read_only_transactions)
               AND pg_catalog.encode(pg_catalog.sha256(h.k2 || pg_catalog.sha256(
                       h.k1 || pg_catalog.convert_to(
                           'vm.rewrite v1' || pg_catalog.chr(10) || vm.transaction_key()
                           || pg_catalog.chr(10) || v_who,
                           'UTF8'))), 'hex')
                   = pg_catalog.substr(p_token, 1, 64)
        ) INTO v_matches;
    ELSE
        SELECT EXISTS (
            SELECT 1
              FROM vm.key_history h
             WHERE h.retired_before_xid > pg_catalog.pg_current_xact_id()
               AND pg_catalog.encode(pg_catalog.sha256(h.k2 || pg_catalog.sha256(
                       h.k1 || pg_catalog.convert_to(
                           'vm.rewrite v1' || pg_catalog.chr(10) || vm.transaction_key()
                           || pg_catalog.chr(10) || v_who,
                           'UTF8'))), 'hex')
                   = pg_catalog.substr(p_token, 1, 64)
        ) INTO v_matches;
    END IF;
    IF NOT coalesce(v_matches, false) THEN
        RAISE EXCEPTION USING ERRCODE = 'VM001',
            MESSAGE = 'only the platform reads and records a rewrite';
    END IF;
    RETURN v_who::jsonb;
END
$f$;

-- At the start of a migration: the watched tables brought up to date. Of
-- the run's first migration, every table there is; of each next one, the
-- tables gone forgotten, the tables renamed under their new names, the
-- tables the migration before made noted, and every table had history
-- from now on. Answers how many tables were noted anew.
CREATE OR REPLACE FUNCTION vm.rewrite_begin(p_token text) RETURNS integer
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_made integer;
    v_table oid;
    v_root record;
    v_name text;
BEGIN
    PERFORM vm.rewrite_who(p_token);
    DELETE FROM vm.partition_touches;
    -- The migration audit lives only inside this transaction. Installing
    -- on roots is idempotent across the Version's migrations and retries.
    INSERT INTO vm.migration_audit (one) VALUES (true) ON CONFLICT (one) DO NOTHING;
    PERFORM pg_catalog.set_config('vm.migration_audit', 'on', true);
    FOR v_root IN
        SELECT c.oid AS table_oid, c.oid::pg_catalog.regclass AS relation
          FROM pg_catalog.pg_class c
          JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE c.relkind = 'p'
           AND n.nspname <> 'vm' AND n.nspname <> 'information_schema'
           AND pg_catalog.left(n.nspname, 3) <> 'pg_'
           AND pg_catalog.pg_has_role(c.relowner, 'USAGE')
           AND c.oid = pg_catalog.pg_partition_root(c.oid)
           AND NOT EXISTS (SELECT FROM pg_catalog.pg_trigger g
                            WHERE g.tgrelid = c.oid
                              AND g.tgfoid = 'vm.capture_touch()'::pg_catalog.regprocedure)
         ORDER BY c.oid
    LOOP
        v_name := 'vm_capture_touch_' || v_root.table_oid::text;
        EXECUTE pg_catalog.format(
            'CREATE TRIGGER %I AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION vm.capture_touch()',
            v_name, v_root.relation);
        INSERT INTO vm.migration_touch_roots (trigger_oid)
        SELECT g.oid FROM pg_catalog.pg_trigger g
         WHERE g.tgrelid = v_root.table_oid AND g.tgname = v_name;
    END LOOP;
    -- The tables gone: a table with storage by its file node, which
    -- Postgres has in its cache and has none of a table gone; a
    -- partitioned table, which has none ever, one by one (a few).
    DELETE FROM vm.rewrite_nodes r
     WHERE r.kids IS NULL AND pg_catalog.pg_relation_filenode(r.relid) IS NULL;
    FOR v_table IN SELECT p.relid FROM vm.rewrite_nodes p WHERE p.kids IS NOT NULL LOOP
        IF NOT EXISTS (SELECT FROM pg_catalog.pg_class c WHERE c.oid = v_table) THEN
            DELETE FROM vm.rewrite_nodes r WHERE r.relid = v_table;
        END IF;
    END LOOP;
    UPDATE vm.rewrite_nodes r SET s = ns.nspname::text, n = c.relname::text, history = true,
                                  ordinary_child = false
      FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace ns ON ns.oid = c.relnamespace
     WHERE c.oid = r.relid
       AND (NOT r.history OR r.s <> ns.nspname::text OR r.n <> c.relname::text);
    INSERT INTO vm.rewrite_mark (inherits)
    SELECT vm.rewrite_inherits() WHERE NOT EXISTS (SELECT FROM vm.rewrite_mark);
    INSERT INTO vm.rewrite_nodes (relid, node, s, n, history, kids)
    SELECT c.oid, pg_catalog.pg_relation_filenode(c.oid), ns.nspname::text, c.relname::text, true,
           CASE WHEN c.relkind = 'p'
                THEN ARRAY(SELECT i.inhrelid FROM pg_catalog.pg_inherits i
                            WHERE i.inhparent = c.oid ORDER BY i.inhrelid) END
      FROM pg_catalog.pg_class c
      JOIN pg_catalog.pg_namespace ns ON ns.oid = c.relnamespace
     WHERE c.relkind IN ('r', 'p')
       AND ns.nspname <> 'vm' AND ns.nspname <> 'information_schema'
       AND pg_catalog.left(ns.nspname, 3) <> 'pg_'
       AND NOT EXISTS (SELECT FROM vm.rewrite_nodes x WHERE x.relid = c.oid);
    GET DIAGNOSTICS v_made = ROW_COUNT;
    RETURN v_made;
END
$f$;

-- This transaction's count of rows written in `pg_inherits` (see
-- `vm.rewrite_mark`), or none with `track_counts` off.
CREATE OR REPLACE FUNCTION vm.rewrite_inherits() RETURNS bigint
LANGUAGE sql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
SELECT CASE WHEN pg_catalog.current_setting('track_counts')::boolean
            THEN pg_catalog.pg_stat_get_xact_tuples_inserted('pg_catalog.pg_inherits'::pg_catalog.regclass)
                 OPERATOR(pg_catalog.+) pg_catalog.pg_stat_get_xact_tuples_updated('pg_catalog.pg_inherits'::pg_catalog.regclass)
                 OPERATOR(pg_catalog.+) pg_catalog.pg_stat_get_xact_tuples_deleted('pg_catalog.pg_inherits'::pg_catalog.regclass) END
$f$;

-- Whether a watched table has a new file node or is gone, or a watched
-- table may have new descendants: asked after every
-- statement. Reads only `vm` and the catalog (the file node by
-- `pg_relation_filenode`, from Postgres's cache: no join of `pg_class`,
-- whose plan would be made on no statistics), writes nothing. The
-- partitions are compared only when the count of `vm.rewrite_mark` is
-- unknown; otherwise a count other than the one noted says yes, and
-- `vm.rewrite_after` finds out which descendants, if any, are new.
CREATE OR REPLACE FUNCTION vm.rewrites_seen() RETURNS boolean
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_seen boolean;
BEGIN
    SELECT EXISTS (
               SELECT FROM vm.rewrite_nodes r
                WHERE r.kids IS NULL
                  AND pg_catalog.pg_relation_filenode(r.relid) IS DISTINCT FROM r.node)
        OR (SELECT CASE WHEN k.n IS NULL
                        THEN EXISTS (
                            SELECT FROM vm.rewrite_nodes r
                             WHERE r.kids IS NOT NULL
                               AND r.kids IS DISTINCT FROM ARRAY(
                                   SELECT i.inhrelid FROM pg_catalog.pg_inherits i
                                    WHERE i.inhparent OPERATOR(pg_catalog.=) r.relid
                                    ORDER BY i.inhrelid))
                             OR EXISTS (
                                 SELECT FROM pg_catalog.pg_inherits i
                                   JOIN pg_catalog.pg_class c ON c.oid = i.inhrelid
                                   JOIN vm.rewrite_nodes parent ON parent.relid = i.inhparent
                                  WHERE c.relkind = 'r' AND NOT c.relispartition
                                    AND NOT EXISTS (SELECT FROM vm.rewrite_nodes t WHERE t.relid = c.oid))
                        ELSE NOT EXISTS (SELECT FROM vm.rewrite_mark m
                                          WHERE m.inherits OPERATOR(pg_catalog.=) k.n) END
              FROM (SELECT vm.rewrite_inherits() AS n) k)
      INTO v_seen;
    -- Touches are audited after every statement that wrote a partition,
    -- even when the final catalog is as it was before the statement.
    IF EXISTS (SELECT FROM vm.partition_touches) THEN
        v_seen := true;
    END IF;
    RETURN v_seen;
END
$f$;

-- After a statement `vm.rewrites_seen()` said yes to: the tables with
-- history it wrote anew, with their names when the migration began, and
-- whether their rows were read before the statement. Each is the highest
-- table above one written anew in its partition tree (itself included)
-- that had history when the migration began: a partition the migration
-- made counts for the partitioned table with history above it, and a
-- table with history put under a partitioned table the migration made
-- counts for itself. Written anew are a watched table whose file node
-- changed, and a partition not watched before, found under a watched
-- partitioned table, whose file node is not its oid (Postgres gives a
-- table made the file node that is its oid, and a table written anew
-- another: part I of docs/research/change-history-out-of-reach.md; what
-- else changes it, such as `SET UNLOGGED`, makes the table read when it
-- need not be, never missed). The partitions found are watched from now
-- on, the new file nodes and partitions noted, the tables gone forgotten.
-- A row is written again only for a table whose file node or partitions
-- changed, and only the partitions not there before, and what is under
-- them, are looked up. When inheritance may have changed, also follow
-- ordinary inheritance edges to find new tables needing UPDATE triggers.
-- A previous form returned only the roots of rewrites; replace the
-- signature so an own database brought to this form gets the audit columns.
DROP FUNCTION IF EXISTS vm.rewrite_after(text);
CREATE OR REPLACE FUNCTION vm.rewrite_after(p_token text)
RETURNS TABLE (relid oid, s text, n text, read boolean,
               rewrite_row boolean, new_partition boolean, touched boolean,
               attached boolean, maybe_rows boolean)
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_moved oid[];
    v_made oid[] := '{}';
    v_new oid[] := '{}';
    v_attached oid[] := '{}';
    v_added_parts oid[] := '{}';
    v_known_before oid[] := '{}';
    v_tops oid[] := '{}';
    v_table oid;
    v_child oid;
    v_parts oid[];
    v_up oid;
    v_best oid;
    v_was oid[];
    v_now oid[];
    v_todo oid[] := '{}';
    v_next oid[];
    v_node oid;
    v_kids oid[];
    v_stamp text;
BEGIN
    PERFORM vm.rewrite_who(p_token);
    -- Partitions that were already children before this statement: a
    -- touch of one of them is an ordinary write to captured history. A
    -- touch of any other partition is a partition the statement created
    -- or attached, even if it detached or dropped it again before ending.
    SELECT coalesce(pg_catalog.array_agg(DISTINCT k), '{}')
      INTO v_known_before
      FROM vm.rewrite_nodes r
      CROSS JOIN LATERAL pg_catalog.unnest(r.kids) k;
    -- The tables with storage gone, as in `vm.rewrite_begin`; the
    -- partitioned ones below.
    DELETE FROM vm.rewrite_nodes r
     WHERE r.kids IS NULL AND pg_catalog.pg_relation_filenode(r.relid) IS NULL;
    WITH moved AS (
        UPDATE vm.rewrite_nodes r SET node = pg_catalog.pg_relation_filenode(r.relid)
         WHERE r.kids IS NULL
           AND pg_catalog.pg_relation_filenode(r.relid) IS DISTINCT FROM r.node
        RETURNING r.relid)
    SELECT coalesce(pg_catalog.array_agg(m.relid), '{}') INTO v_moved FROM moved m;
    -- Each watched partitioned table (a few): gone, or its partitions
    -- noted again if they changed, and those not there before kept.
    FOR v_table, v_was IN SELECT p.relid, p.kids FROM vm.rewrite_nodes p WHERE p.kids IS NOT NULL LOOP
        IF NOT EXISTS (SELECT FROM pg_catalog.pg_class c WHERE c.oid = v_table) THEN
            DELETE FROM vm.rewrite_nodes r WHERE r.relid = v_table;
            CONTINUE;
        END IF;
        v_now := ARRAY(SELECT i.inhrelid FROM pg_catalog.pg_inherits i
                        WHERE i.inhparent = v_table ORDER BY i.inhrelid);
        IF v_now IS DISTINCT FROM v_was THEN
            UPDATE vm.rewrite_nodes r SET kids = v_now WHERE r.relid = v_table;
            v_parts := ARRAY(SELECT k FROM pg_catalog.unnest(v_now) k
                             EXCEPT SELECT k FROM pg_catalog.unnest(coalesce(v_was, '{}'::oid[])) k);
            FOR v_child IN SELECT k FROM pg_catalog.unnest(v_parts) k LOOP
                IF EXISTS (SELECT FROM pg_catalog.pg_class c
                            WHERE c.oid = v_child AND c.relispartition)
                   AND vm.partition_history(v_child) IS NOT NULL THEN
                    v_added_parts := v_added_parts || v_child;
                END IF;
            END LOOP;
            v_todo := v_todo || v_parts;
        END IF;
    END LOOP;
    -- The partitions not there before, and all under those of them that
    -- are partitioned, that are not watched yet: watched from now on, one
    -- by one (as many as were made or attached).
    WHILE pg_catalog.cardinality(v_todo) > 0 LOOP
        v_next := '{}';
        FOREACH v_table IN ARRAY v_todo LOOP
            IF EXISTS (SELECT FROM pg_catalog.pg_class c
                        WHERE c.oid = v_table AND c.relispartition)
               AND vm.partition_history(v_table) IS NOT NULL
               AND NOT v_table = ANY (v_added_parts) THEN
                v_added_parts := v_added_parts || v_table;
            END IF;
            -- A new ordinary child can lose its inheritance and then be
            -- attached as a partition. Check its pair triggers before
            -- replacing the watch with the normal partition watch.
            DELETE FROM vm.rewrite_nodes t
             WHERE t.relid = v_table AND t.ordinary_child
            RETURNING t.stamp INTO v_stamp;
            IF FOUND AND v_stamp IS DISTINCT FROM vm.capture_stamp(v_table) THEN
                RAISE EXCEPTION USING ERRCODE = 'VM004', MESSAGE = pg_catalog.format(
                    'a Change history capture trigger of the new table %s was changed during the migration',
                    v_table::pg_catalog.regclass);
            END IF;
            CONTINUE WHEN EXISTS (SELECT FROM vm.rewrite_nodes x WHERE x.relid = v_table);
            INSERT INTO vm.rewrite_nodes (relid, node, s, n, history, kids)
            SELECT c.oid, pg_catalog.pg_relation_filenode(c.oid), ns.nspname::text, c.relname::text, false,
                   CASE WHEN c.relkind = 'p'
                        THEN ARRAY(SELECT i.inhrelid FROM pg_catalog.pg_inherits i
                                    WHERE i.inhparent = c.oid ORDER BY i.inhrelid) END
              FROM pg_catalog.pg_class c
              JOIN pg_catalog.pg_namespace ns ON ns.oid = c.relnamespace
             WHERE c.oid = v_table AND c.relispartition AND c.relkind IN ('r', 'p')
            RETURNING vm.rewrite_nodes.node, vm.rewrite_nodes.kids INTO v_node, v_kids;
            IF FOUND THEN
                v_new := v_new || v_table;
                IF v_node <> v_table THEN
                    v_made := v_made || v_table;
                ELSIF v_kids IS NULL AND pg_catalog.pg_relation_size(v_table) > 0 THEN
                    -- Without a rewrite, only a nonempty heap could bring
                    -- rows in. Read that leaf alone, once, as the invoker.
                    v_attached := v_attached || v_table;
                END IF;
                IF v_kids IS NOT NULL THEN
                    v_next := v_next || v_kids;
                END IF;
            END IF;
        END LOOP;
        v_todo := v_next;
    END LOOP;
    -- An UPDATE naming a parent with history needs a physical row pair
    -- even from a child created in this migration. Follow ordinary edges
    -- only. UNION visits a multiply inherited descendant just once.
    IF NOT EXISTS (SELECT FROM vm.rewrite_mark m WHERE m.inherits = vm.rewrite_inherits()) THEN
        WITH RECURSIVE descendants(id) AS (
            SELECT i.inhrelid FROM pg_catalog.pg_inherits i
              JOIN vm.rewrite_nodes t ON t.relid = i.inhparent AND t.history
              JOIN pg_catalog.pg_class c ON c.oid = i.inhrelid
             WHERE c.relkind = 'r' AND NOT c.relispartition
            UNION
            SELECT i.inhrelid FROM pg_catalog.pg_inherits i
              JOIN descendants d ON d.id = i.inhparent),
        added AS (
            INSERT INTO vm.rewrite_nodes (relid, node, s, n, history, ordinary_child)
            SELECT c.oid, pg_catalog.pg_relation_filenode(c.oid), ns.nspname, c.relname, false, true
              FROM descendants d JOIN pg_catalog.pg_class c ON c.oid = d.id
              JOIN pg_catalog.pg_namespace ns ON ns.oid = c.relnamespace
             WHERE c.relkind = 'r' AND NOT c.relispartition
               AND NOT EXISTS (SELECT FROM vm.rewrite_nodes t WHERE t.relid = c.oid)
            RETURNING vm.rewrite_nodes.relid)
        SELECT v_new || ARRAY(SELECT a.relid FROM added a) INTO v_new;
    END IF;
    IF pg_catalog.cardinality(v_new) > 0 THEN
        PERFORM vm.install_capture(v_new);
        UPDATE vm.rewrite_nodes t SET stamp = vm.capture_stamp(t.relid)
         WHERE t.relid = ANY (v_new);
    END IF;
    UPDATE vm.rewrite_mark m SET inherits = vm.rewrite_inherits()
     WHERE m.inherits IS DISTINCT FROM vm.rewrite_inherits();
    FOREACH v_table IN ARRAY v_moved || v_made LOOP
        v_best := NULL;
        v_up := v_table;
        WHILE v_up IS NOT NULL LOOP
            IF EXISTS (SELECT FROM vm.rewrite_nodes t WHERE t.relid = v_up AND t.history) THEN
                v_best := v_up;
            END IF;
            v_up := (SELECT i.inhparent FROM pg_catalog.pg_inherits i
                       JOIN pg_catalog.pg_class c ON c.oid = i.inhrelid
                      WHERE i.inhrelid = v_up AND c.relispartition);
        END LOOP;
        IF v_best IS NOT NULL AND NOT v_best = ANY (v_tops) THEN
            v_tops := v_tops || v_best;
        END IF;
    END LOOP;
    -- A root already read for a rewrite includes all its incoming rows.
    -- NULL marks a new leaf that might have brought rows with it. Only
    -- for a standalone ATTACH does the host select it for an after-only
    -- reading. A block may have filled it through the captured parent.
    RETURN QUERY
    SELECT t.relid, t.s, t.n,
           CASE WHEN t.history THEN EXISTS (
               SELECT FROM vm.rewrite_columns k WHERE k.relid = t.relid AND k.phase = 0) END AS read,
           (t.relid = ANY (v_tops)
            OR (t.relid = ANY (v_attached) AND vm.partition_history(t.relid) IS NOT NULL
                AND vm.partition_history(t.relid) <> ALL (v_tops))) AS rewrite_row,
           (t.relid = ANY (v_added_parts)) AS new_partition,
           EXISTS (SELECT FROM vm.partition_touches p WHERE p.relid = t.relid) AS touched,
           (t.relid = ANY (v_attached)) AS attached,
           pg_catalog.pg_relation_size(t.relid) > 0 AS maybe_rows
      FROM vm.rewrite_nodes t
     WHERE t.relid = ANY (v_tops)
        OR (t.relid = ANY (v_attached) AND vm.partition_history(t.relid) IS NOT NULL
            AND vm.partition_history(t.relid) <> ALL (v_tops))
        OR t.relid = ANY (v_added_parts)
     ORDER BY t.s, t.n;
    RETURN QUERY
    SELECT p.relid, p.schema_name, p.table_name, NULL::boolean AS read,
           false AS rewrite_row, true AS new_partition, true AS touched,
           false AS attached, false AS maybe_rows
      FROM vm.partition_touches p
     WHERE NOT p.relid = ANY (v_known_before)
       AND NOT p.relid = ANY (v_added_parts)
     ORDER BY p.schema_name, p.table_name;
    DELETE FROM vm.partition_touches;
    RETURN;
END
$f$;

-- The tables whose rows are to be read before a statement: those with
-- history noted under the names `p_names` (schema and name by turns, as
-- when the migration began). What an earlier statement left is gone.
CREATE OR REPLACE FUNCTION vm.rewrite_roots(p_token text, p_names text[])
RETURNS oid[]
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_roots oid[];
BEGIN
    PERFORM vm.rewrite_who(p_token);
    IF EXISTS (SELECT FROM vm.rewrite_columns) OR EXISTS (SELECT FROM vm.rewrite_rows) THEN
        TRUNCATE vm.rewrite_rows, vm.rewrite_columns;
    END IF;
    SELECT coalesce(pg_catalog.array_agg(DISTINCT t.relid), '{}')
      INTO v_roots
      FROM pg_catalog.generate_subscripts(p_names, 1) i
      JOIN vm.rewrite_nodes t
        ON t.s = p_names[i] AND t.n = p_names[i + 1] AND t.history
     WHERE i % 2 = 1;
    RETURN v_roots;
END
$f$;

-- No before image exists for a new leaf. Write its rows in the reader's
-- bounded batches without staging a copy or pairing them by a key.
CREATE OR REPLACE FUNCTION vm.record_attachment(p_who jsonb, p_root oid,
                                                p_rows jsonb[], p_nulls jsonb[])
RETURNS integer
LANGUAGE plpgsql VOLATILE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_schema text;
    v_table text;
    v_key text[];
    v_at timestamptz := pg_catalog.clock_timestamp();
    v_made integer;
BEGIN
    SELECT ns.nspname, c.relname INTO STRICT v_schema, v_table
      FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace ns ON ns.oid = c.relnamespace
     WHERE c.oid = p_root;
    SELECT pg_catalog.array_agg(a.attname::text ORDER BY pg_catalog.array_position(i.indkey::int2[], a.attnum))
      INTO v_key
      FROM pg_catalog.pg_index i
      JOIN pg_catalog.pg_attribute a ON a.attrelid = i.indrelid
       AND pg_catalog.array_position(i.indkey::int2[], a.attnum) < i.indnkeyatts
     WHERE i.indrelid = p_root AND i.indisprimary;
    INSERT INTO vm.outbox (at, schema_name, table_name, kind, key, new,
                           user_id, application, actor, migration, json_nulls)
    SELECT v_at, v_schema, v_table, 'insert',
           (SELECT pg_catalog.jsonb_object_agg(c, x.j -> c) FROM pg_catalog.unnest(v_key) c),
           x.j, p_who ->> 'user_id', p_who ->> 'application', p_who ->> 'actor',
           p_who ->> 'migration', vm.json_nulls(NULL, x.n)
      FROM ROWS FROM (pg_catalog.unnest(p_rows), pg_catalog.unnest(p_nulls)) x(j, n);
    GET DIAGNOSTICS v_made = ROW_COUNT;
    RETURN v_made;
END
$f$;

-- Keeps what a reading `p_phase` (0 before the statement, 1 after) of
-- the table `p_relid` read. Without rows, it begins: the table's columns
-- as the reading sees them (number, name, whether virtual, place in the
-- primary key); once per table and phase between two clearings.
-- With rows, each as the capture records it (`p_rows`) with the names of
-- its `json` and `jsonb` columns holding JSON null (`p_nulls`).
CREATE OR REPLACE FUNCTION vm.rewrite_keep(p_token text, p_relid oid, p_phase smallint,
                                           p_rows jsonb[], p_nulls jsonb[])
RETURNS integer
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_made integer;
    v_who jsonb := vm.rewrite_who(p_token);
    v_root oid;
BEGIN
    IF p_phase = 1 AND EXISTS (SELECT FROM vm.rewrite_nodes t WHERE t.relid = p_relid AND NOT t.history) THEN
        v_root := vm.partition_history(p_relid);
        IF v_root IS NULL THEN
            RAISE EXCEPTION USING ERRCODE = 'VM001', MESSAGE = 'the partition has no table with history';
        END IF;
        IF p_rows IS NULL THEN
            RETURN 0;
        END IF;
        RETURN vm.record_attachment(v_who, v_root, p_rows, p_nulls);
    END IF;
    IF p_rows IS NULL THEN
        IF NOT EXISTS (SELECT FROM vm.rewrite_nodes t WHERE t.relid = p_relid AND t.history) THEN
            RAISE EXCEPTION USING ERRCODE = 'VM001',
                MESSAGE = 'only a table with history when the migration began is read';
        END IF;
        IF EXISTS (SELECT FROM vm.rewrite_columns k WHERE k.relid = p_relid AND k.phase = p_phase) THEN
            RAISE EXCEPTION USING ERRCODE = 'VM001',
                MESSAGE = 'a table is read once before a statement and once after it';
        END IF;
        INSERT INTO vm.rewrite_columns (relid, phase, attnum, name, virtual, key)
        SELECT p_relid, p_phase, a.attnum, a.attname::text, a.attgenerated = 'v',
               (SELECT pg_catalog.array_position(i.indkey::int2[], a.attnum)::smallint
                  FROM pg_catalog.pg_index i
                 WHERE i.indrelid = p_relid AND i.indisprimary
                   AND pg_catalog.array_position(i.indkey::int2[], a.attnum) < i.indnkeyatts)
          FROM pg_catalog.pg_attribute a
         WHERE a.attrelid = p_relid AND a.attnum > 0 AND NOT a.attisdropped;
        GET DIAGNOSTICS v_made = ROW_COUNT;
        RETURN v_made;
    END IF;
    IF NOT EXISTS (SELECT FROM vm.rewrite_columns k WHERE k.relid = p_relid AND k.phase = p_phase) THEN
        RAISE EXCEPTION USING ERRCODE = 'VM001',
            MESSAGE = 'rows are kept only for a reading begun';
    END IF;
    INSERT INTO vm.rewrite_rows (relid, phase, j, n)
    SELECT p_relid, p_phase, x.j, x.n
      FROM ROWS FROM (pg_catalog.unnest(p_rows), pg_catalog.unnest(p_nulls)) x(j, n);
    GET DIAGNOSTICS v_made = ROW_COUNT;
    RETURN v_made;
END
$f$;

-- One reading of the table `p_relid`'s own rows (`ONLY`; a partitioned
-- table's are its partitions', in its form), as the migration role
-- (SECURITY INVOKER), the settings that change how values print pinned as
-- in the capture, and `lc_monetary` (how `money` prints) to the
-- database's own, so that a statement cannot make the two readings of a
-- value print differently; row security off. Refused when row security would apply
-- to the reading (VM006), or a cast to json or jsonb of the Application's
-- exists (VM003: `to_jsonb` would call it). Each row is the object of its
-- columns as `to_jsonb` makes it, a virtual generated column null (as in
-- the capture, and never computed). The rows go to `vm.rewrite_keep` in
-- chunks of 5,000, so that no more than a chunk is held here at once.
-- Answers how many rows.
CREATE OR REPLACE FUNCTION vm.rewrite_read(p_token text, p_relid oid, p_phase smallint)
RETURNS bigint
LANGUAGE plpgsql VOLATILE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
SET TimeZone = 'UTC'
SET extra_float_digits = 1
SET IntervalStyle = 'postgres'
SET DateStyle = 'ISO, YMD'
SET bytea_output = 'hex'
SET lc_monetary FROM CURRENT
SET row_security = off
AS $f$
DECLARE
    v_kind "char";
    v_pairs text[];
    v_row text;
    v_tests text;
    v_nulls text;
    v_js jsonb[] := '{}';
    v_ns jsonb[] := '{}';
    v_held integer := 0;
    v_read bigint := 0;
    v_r record;
BEGIN
    PERFORM vm.capture_guard();
    SELECT c.relkind INTO v_kind FROM pg_catalog.pg_class c WHERE c.oid = p_relid;
    IF v_kind IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = 'VM001',
            MESSAGE = 'the table to read is not there';
    END IF;
    IF pg_catalog.row_security_active(p_relid) THEN
        RAISE EXCEPTION USING ERRCODE = 'VM006',
            MESSAGE = pg_catalog.format(
                'row security applies to the table %s as its owner reads it (FORCE ROW LEVEL SECURITY), so the platform cannot read all its rows before and after a statement that writes them anew, to record each row it changed: take FORCE ROW LEVEL SECURITY off before the statement and put it back after it',
                p_relid::pg_catalog.regclass);
    END IF;
    PERFORM vm.rewrite_keep(p_token, p_relid, p_phase, NULL, NULL);
    -- `jsonb_build_object` takes at most 50 pairs: one per 50 columns.
    SELECT pg_catalog.array_agg(x.o ORDER BY x.g)
      INTO v_pairs
      FROM (SELECT (a.i - 1) / 50 AS g,
                   'pg_catalog.jsonb_build_object(' || pg_catalog.string_agg(
                       CASE WHEN a.attgenerated = 'v'
                            THEN pg_catalog.format('%L, NULL::pg_catalog.jsonb', a.attname)
                            ELSE pg_catalog.format('%L, vm_row.%I', a.attname, a.attname) END,
                       ', ' ORDER BY a.attnum) || ')' AS o
              FROM (SELECT t.attname, t.attnum, t.attgenerated,
                           pg_catalog.row_number() OVER (ORDER BY t.attnum) AS i
                      FROM pg_catalog.pg_attribute t
                     WHERE t.attrelid = p_relid AND t.attnum > 0 AND NOT t.attisdropped) a
             GROUP BY 1) x;
    v_row := coalesce(pg_catalog.array_to_string(v_pairs, ' OPERATOR(pg_catalog.||) '),
                      '''{}''::pg_catalog.jsonb');
    SELECT pg_catalog.string_agg(
               pg_catalog.format('(%L, pg_catalog.%s(vm_row.%I) OPERATOR(pg_catalog.=) %L)',
                                 a.attname,
                                 CASE WHEN a.atttypid = 'pg_catalog.json'::pg_catalog.regtype
                                      THEN 'json_typeof' ELSE 'jsonb_typeof' END,
                                 a.attname, 'null'),
               ', ' ORDER BY a.attnum)
      INTO v_tests
      FROM pg_catalog.pg_attribute a
     WHERE a.attrelid = p_relid AND a.attnum > 0 AND NOT a.attisdropped AND a.attgenerated <> 'v'
       AND a.atttypid IN ('pg_catalog.json'::pg_catalog.regtype, 'pg_catalog.jsonb'::pg_catalog.regtype);
    IF v_tests IS NULL THEN
        v_nulls := 'NULL::pg_catalog.jsonb';
    ELSE
        v_nulls := 'pg_catalog.to_jsonb(ARRAY(SELECT v.c FROM (VALUES ' || v_tests || ') AS v(c, n) WHERE v.n))';
    END IF;
    FOR v_r IN EXECUTE pg_catalog.format('SELECT %s AS j, %s AS n FROM %s %s vm_row',
                                         v_row, v_nulls,
                                         CASE WHEN v_kind = 'p' THEN '' ELSE 'ONLY' END,
                                         p_relid::pg_catalog.regclass) LOOP
        v_js := pg_catalog.array_append(v_js, v_r.j);
        v_ns := pg_catalog.array_append(v_ns, v_r.n);
        v_held := v_held + 1;
        IF v_held >= 5000 THEN
            v_read := v_read + vm.rewrite_keep(p_token, p_relid, p_phase, v_js, v_ns);
            v_js := '{}';
            v_ns := '{}';
            v_held := 0;
        END IF;
    END LOOP;
    IF v_held > 0 THEN
        v_read := v_read + vm.rewrite_keep(p_token, p_relid, p_phase, v_js, v_ns);
    END IF;
    RETURN v_read;
END
$f$;

-- Before a statement: the rows of the tables `vm.rewrite_roots` names,
-- read as the migration role. Answers how many rows.
CREATE OR REPLACE FUNCTION vm.rewrite_before(p_token text, p_names text[])
RETURNS bigint
LANGUAGE plpgsql VOLATILE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_root oid;
    v_read bigint := 0;
BEGIN
    FOREACH v_root IN ARRAY vm.rewrite_roots(p_token, p_names) LOOP
        v_read := v_read + vm.rewrite_read(p_token, v_root, 0::smallint);
    END LOOP;
    RETURN v_read;
END
$f$;

-- After a statement: read each rewritten root again, or an attached leaf
-- for the first time, as the migration role. A leaf's rows are recorded
-- during the reading, so rewrite_record returns NULL for those.
-- Answers how many entries.
CREATE OR REPLACE FUNCTION vm.rewrite_record_after(p_token text, p_relids oid[])
RETURNS bigint
LANGUAGE plpgsql VOLATILE PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_root oid;
    v_read bigint;
    v_made bigint := 0;
BEGIN
    FOREACH v_root IN ARRAY p_relids LOOP
        v_read := vm.rewrite_read(p_token, v_root, 1::smallint);
        v_made := v_made + coalesce(vm.rewrite_record(p_token, v_root), v_read);
    END LOOP;
    RETURN v_made;
END
$f$;

-- Compares the rows of `p_relid` read before and after the statement and
-- records each that differs, under the identity the token carries, in
-- the outbox (`vm.rewrite_done` forgets them). Answers how many entries. Touches only
-- `vm` and the catalog: no value is cast to a type of the Application's,
-- nothing of the Application's runs. A table without a primary key that
-- is the same columns before and after is compared as a multiset of
-- rows, and refused (VM005) when they differ.
CREATE OR REPLACE FUNCTION vm.rewrite_record(p_token text, p_relid oid) RETURNS bigint
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_who jsonb := vm.rewrite_who(p_token);
    v_at timestamptz := pg_catalog.clock_timestamp();
    v_schema text;
    v_table text;
    v_keyed boolean;
    v_key_before text;
    v_key_after text;
    v_object_before text;
    v_object_after text;
    v_changed text;
    v_made bigint;
BEGIN
    -- A new leaf's reading already recorded every row in rewrite_keep.
    IF EXISTS (SELECT FROM vm.rewrite_nodes t WHERE t.relid = p_relid AND NOT t.history) THEN
        RETURN NULL;
    END IF;
    IF NOT EXISTS (SELECT FROM vm.rewrite_columns k WHERE k.relid = p_relid AND k.phase = 0)
       OR NOT EXISTS (SELECT FROM vm.rewrite_columns k WHERE k.relid = p_relid AND k.phase = 1) THEN
        RAISE EXCEPTION USING ERRCODE = 'VM001',
            MESSAGE = 'a rewrite is recorded only from its two readings';
    END IF;
    SELECT n.nspname::text, c.relname::text INTO v_schema, v_table
      FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
     WHERE c.oid = p_relid;
    -- Paired by the key only when it is the same columns before and after.
    SELECT EXISTS (SELECT FROM vm.rewrite_columns k WHERE k.relid = p_relid AND k.phase = 0 AND k.key IS NOT NULL)
       AND NOT EXISTS (
           SELECT FROM (SELECT k.attnum FROM vm.rewrite_columns k
                         WHERE k.relid = p_relid AND k.phase = 0 AND k.key IS NOT NULL) b
           FULL JOIN (SELECT k.attnum FROM vm.rewrite_columns k
                       WHERE k.relid = p_relid AND k.phase = 1 AND k.key IS NOT NULL) a
             ON a.attnum = b.attnum
          WHERE a.attnum IS NULL OR b.attnum IS NULL)
      INTO v_keyed;
    IF NOT v_keyed THEN
        IF EXISTS (
            WITH common AS (
                SELECT b.attnum, b.name AS bname, a.name AS aname
                  FROM vm.rewrite_columns b
                  JOIN vm.rewrite_columns a ON a.relid = b.relid AND a.attnum = b.attnum AND a.phase = 1
                 WHERE b.relid = p_relid AND b.phase = 0 AND NOT b.virtual AND NOT a.virtual),
            rows_before AS (
                SELECT (SELECT coalesce(pg_catalog.jsonb_object_agg(c.aname, r.j -> c.bname), '{}') FROM common c) AS v,
                       (SELECT coalesce(pg_catalog.jsonb_agg(c.aname ORDER BY c.attnum), '[]') FROM common c
                         WHERE coalesce(r.n ? c.bname, false)) AS z
                  FROM vm.rewrite_rows r WHERE r.relid = p_relid AND r.phase = 0),
            rows_after AS (
                SELECT (SELECT coalesce(pg_catalog.jsonb_object_agg(c.aname, r.j -> c.aname), '{}') FROM common c) AS v,
                       (SELECT coalesce(pg_catalog.jsonb_agg(c.aname ORDER BY c.attnum), '[]') FROM common c
                         WHERE coalesce(r.n ? c.aname, false)) AS z
                  FROM vm.rewrite_rows r WHERE r.relid = p_relid AND r.phase = 1),
            counted_before AS (SELECT x.v, x.z, pg_catalog.count(*) AS c FROM rows_before x GROUP BY x.v, x.z),
            counted_after AS (SELECT x.v, x.z, pg_catalog.count(*) AS c FROM rows_after x GROUP BY x.v, x.z)
            SELECT FROM counted_before b
              FULL JOIN counted_after a ON a.v = b.v AND a.z = b.z
             WHERE a.c IS DISTINCT FROM b.c) THEN
            RAISE EXCEPTION USING ERRCODE = 'VM005',
                MESSAGE = pg_catalog.format(
                    'the statement wrote the rows of the table %I.%I anew with other values, and the table has no primary key that is the same columns before and after the statement, so its rows cannot be paired to record each one that changed: give it a primary key in an earlier statement',
                    v_schema, v_table);
        END IF;
        RETURN 0;
    END IF;
    -- The expressions the comparison is made of, written once per table
    -- from its columns (names as literals): no subquery per row.
    SELECT 'pg_catalog.jsonb_build_array(' || pg_catalog.string_agg(pg_catalog.format('r.j -> %L', k.name), ', ' ORDER BY k.attnum) || ')',
           'pg_catalog.jsonb_build_object(' || pg_catalog.string_agg(pg_catalog.format('%L, b.j -> %L', k.name, k.name), ', ' ORDER BY k.attnum) || ')'
      INTO v_key_before, v_object_before
      FROM vm.rewrite_columns k WHERE k.relid = p_relid AND k.phase = 0 AND k.key IS NOT NULL;
    SELECT 'pg_catalog.jsonb_build_array(' || pg_catalog.string_agg(pg_catalog.format('r.j -> %L', k.name), ', ' ORDER BY k.attnum) || ')',
           'pg_catalog.jsonb_build_object(' || pg_catalog.string_agg(pg_catalog.format('%L, a.j -> %L', k.name, k.name), ', ' ORDER BY k.attnum) || ')'
      INTO v_key_after, v_object_after
      FROM vm.rewrite_columns k WHERE k.relid = p_relid AND k.phase = 1 AND k.key IS NOT NULL;
    SELECT 'ARRAY[' || coalesce(pg_catalog.string_agg(pg_catalog.format(
               'CASE WHEN (b.j -> %L) IS DISTINCT FROM (a.j -> %L) OR coalesce(b.n ? %L, false) <> coalesce(a.n ? %L, false) THEN %L END',
               b.name, a.name, b.name, a.name, a.name), ', ' ORDER BY b.attnum), '') || ']::text[]'
      INTO v_changed
      FROM vm.rewrite_columns b
      JOIN vm.rewrite_columns a ON a.relid = b.relid AND a.attnum = b.attnum AND a.phase = 1
     WHERE b.relid = p_relid AND b.phase = 0 AND NOT b.virtual AND NOT a.virtual;
    EXECUTE pg_catalog.format($q$
    WITH rb AS MATERIALIZED (
        SELECT r.id, r.j, r.n, %1$s AS k FROM vm.rewrite_rows r WHERE r.relid = $1 AND r.phase = 0),
    ra AS MATERIALIZED (
        SELECT r.id, r.j, r.n, %2$s AS k FROM vm.rewrite_rows r WHERE r.relid = $1 AND r.phase = 1),
    exact AS MATERIALIZED (SELECT b.id AS bid, a.id AS aid FROM rb b JOIN ra a ON a.k = b.k),
    -- The rows the exact pairing left: each key's values made text the
    -- way a number, a boolean and the string that reads the same agree
    -- (a number without trailing zeros, a boolean as `true`/`false`, a
    -- string that reads as a number as that number), for the loose
    -- pairing only.
    left_before AS (
        SELECT b.id, b.k,
               (SELECT pg_catalog.jsonb_agg(
                       CASE pg_catalog.jsonb_typeof(e.v)
                            WHEN 'number' THEN pg_catalog.to_jsonb(pg_catalog.trim_scale((e.v #>> '{}')::pg_catalog.numeric)::pg_catalog.text)
                            WHEN 'boolean' THEN pg_catalog.to_jsonb(e.v #>> '{}')
                            WHEN 'string' THEN
                                CASE WHEN pg_catalog.pg_input_is_valid(e.v #>> '{}', 'numeric')
                                     THEN pg_catalog.to_jsonb(pg_catalog.trim_scale((e.v #>> '{}')::pg_catalog.numeric)::pg_catalog.text)
                                     ELSE e.v END
                            ELSE e.v END
                       ORDER BY e.o)
                  FROM pg_catalog.jsonb_array_elements(b.k) WITH ORDINALITY e(v, o)) AS t
          FROM rb b
         WHERE NOT EXISTS (SELECT FROM exact e WHERE e.bid = b.id)),
    left_after AS (
        SELECT a.id, a.k,
               (SELECT pg_catalog.jsonb_agg(
                       CASE pg_catalog.jsonb_typeof(e.v)
                            WHEN 'number' THEN pg_catalog.to_jsonb(pg_catalog.trim_scale((e.v #>> '{}')::pg_catalog.numeric)::pg_catalog.text)
                            WHEN 'boolean' THEN pg_catalog.to_jsonb(e.v #>> '{}')
                            WHEN 'string' THEN
                                CASE WHEN pg_catalog.pg_input_is_valid(e.v #>> '{}', 'numeric')
                                     THEN pg_catalog.to_jsonb(pg_catalog.trim_scale((e.v #>> '{}')::pg_catalog.numeric)::pg_catalog.text)
                                     ELSE e.v END
                            ELSE e.v END
                       ORDER BY e.o)
                  FROM pg_catalog.jsonb_array_elements(a.k) WITH ORDINALITY e(v, o)) AS t
          FROM ra a
         WHERE NOT EXISTS (SELECT FROM exact e WHERE e.aid = a.id)),
    -- Paired when each is the only one so made on its side, and each key
    -- column is equal as JSON values or is a number or a boolean against
    -- a string.
    loose AS (
        SELECT b.id AS bid, a.id AS aid
          FROM (SELECT x.*, pg_catalog.count(*) OVER (PARTITION BY x.t) AS c FROM left_before x) b
          JOIN (SELECT x.*, pg_catalog.count(*) OVER (PARTITION BY x.t) AS c FROM left_after x) a
            ON a.t = b.t
         WHERE b.c = 1 AND a.c = 1
           AND pg_catalog.jsonb_array_length(b.k) = pg_catalog.jsonb_array_length(a.k)
           AND NOT EXISTS (
               SELECT FROM pg_catalog.jsonb_array_elements(b.k) WITH ORDINALITY x(v, o)
                 JOIN pg_catalog.jsonb_array_elements(a.k) WITH ORDINALITY y(v, o) ON y.o = x.o
                WHERE x.v <> y.v
                  AND NOT ((pg_catalog.jsonb_typeof(x.v) IN ('number', 'boolean') AND pg_catalog.jsonb_typeof(y.v) = 'string')
                           OR (pg_catalog.jsonb_typeof(y.v) IN ('number', 'boolean') AND pg_catalog.jsonb_typeof(x.v) = 'string')))),
    pairs AS MATERIALIZED (SELECT * FROM exact UNION ALL SELECT * FROM loose),
    entries AS (
        SELECT 'update' AS kind, %4$s AS key, b.j AS old, a.j AS new, b.n AS old_nulls, a.n AS new_nulls,
               pg_catalog.array_remove(%5$s, NULL) AS changed
          FROM pairs p
          JOIN rb b ON b.id = p.bid
          JOIN ra a ON a.id = p.aid
        UNION ALL
        SELECT 'delete', %3$s, b.j, NULL, b.n, NULL, NULL
          FROM rb b WHERE NOT EXISTS (SELECT FROM pairs p WHERE p.bid = b.id)
        UNION ALL
        SELECT 'insert', %4$s, NULL, a.j, NULL, a.n, NULL
          FROM ra a WHERE NOT EXISTS (SELECT FROM pairs p WHERE p.aid = a.id))
    INSERT INTO vm.outbox (at, schema_name, table_name, kind, key, old, new, changed,
                           user_id, application, actor, request, migration, json_nulls)
    SELECT $2, $3, $4, e.kind, e.key, e.old, e.new, pg_catalog.to_jsonb(e.changed),
           $5 ->> 'user_id', $5 ->> 'application', $5 ->> 'actor', NULL, $5 ->> 'migration',
           vm.json_nulls(e.old_nulls, e.new_nulls)
      FROM entries e
     WHERE e.kind <> 'update' OR pg_catalog.cardinality(e.changed) > 0
    $q$, v_key_before, v_key_after, v_object_before, v_object_after, v_changed)
    USING p_relid, v_at, v_schema, v_table, v_who;
    GET DIAGNOSTICS v_made = ROW_COUNT;
    RETURN v_made;
END
$f$;

-- What is left of a statement's readings gone (`TRUNCATE`: a reading may
-- leave many rows, which `DELETE` would leave dead for the next to scan),
-- only when there is something; with `p_end`, once all the migrations
-- have run, the watched tables and the mark too (`DELETE`): nothing of the
-- rewrites is left in `vm`.
CREATE OR REPLACE FUNCTION vm.rewrite_done(p_token text, p_end boolean) RETURNS void
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_touch record;
BEGIN
    PERFORM vm.rewrite_who(p_token);
    DELETE FROM vm.partition_touches;
    IF EXISTS (SELECT FROM vm.rewrite_columns) OR EXISTS (SELECT FROM vm.rewrite_rows) THEN
        TRUNCATE vm.rewrite_rows, vm.rewrite_columns;
    END IF;
    IF p_end THEN
        -- A migration can temporarily put a captured inheritance child
        -- under a new parent without statement triggers, or drop a table
        -- whose statement trigger it disabled. No such pair can outlive it.
        DELETE FROM vm.update_pairs p WHERE p.xid = pg_catalog.pg_current_xact_id();
        -- The partition-touch triggers existed only for this transaction's
        -- migration audit: drop their roots (Postgres drops the clones).
        FOR v_touch IN
            SELECT g.tgname, g.tgrelid::pg_catalog.regclass AS relation
              FROM pg_catalog.pg_trigger g
              JOIN pg_catalog.pg_class c ON c.oid = g.tgrelid
              JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             WHERE g.tgfoid = 'vm.capture_touch()'::pg_catalog.regprocedure
               AND NOT g.tgisinternal
               AND n.nspname <> 'vm' AND n.nspname <> 'information_schema'
               AND pg_catalog.left(n.nspname, 3) <> 'pg_'
               AND g.tgparentid = 0
             ORDER BY g.tgrelid, g.tgname
        LOOP
            EXECUTE pg_catalog.format('DROP TRIGGER %I ON %s', v_touch.tgname, v_touch.relation);
        END LOOP;
        DELETE FROM vm.migration_audit;
        DELETE FROM vm.migration_touch_roots;
        PERFORM pg_catalog.set_config('vm.migration_audit', 'off', true);
        DELETE FROM vm.rewrite_nodes;
        DELETE FROM vm.rewrite_mark;
    END IF;
END
$f$;

-- Whether a partition has any row, read by the migration role alone: used
-- to refuse a populated partition brought in other than by a standalone
-- ALTER TABLE ... ATTACH PARTITION. Checks the file size first so an empty
-- partition costs one catalog call.
CREATE OR REPLACE FUNCTION vm.partition_has_rows(p_relid oid) RETURNS boolean
LANGUAGE plpgsql VOLATILE SECURITY INVOKER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_found boolean;
BEGIN
    -- If row security applies to the migration role's reading, whether the
    -- partition has rows cannot be told reliably: count it as populated.
    IF pg_catalog.row_security_active(p_relid) THEN
        RETURN true;
    END IF;
    IF pg_catalog.pg_relation_size(p_relid) = 0 THEN
        RETURN false;
    END IF;
    EXECUTE pg_catalog.format('SELECT EXISTS (SELECT 1 FROM ONLY %s)', p_relid::pg_catalog.regclass)
      INTO v_found;
    RETURN v_found;
END
$f$;

-- The host compares vm.structure_state() with the last committed baseline
-- before installing or repairing triggers, still in this transaction.

-- New functions are executable by PUBLIC: none is by anyone but the
-- platform's role, except as granted by name (crate::own_db).
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA vm FROM PUBLIC;
REVOKE ALL ON ALL TABLES IN SCHEMA vm FROM PUBLIC;
REVOKE ALL ON ALL SEQUENCES IN SCHEMA vm FROM PUBLIC;

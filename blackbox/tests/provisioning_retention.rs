//! First deployment interrupted on either side of installing the vm schema.

use std::io;
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use blackbox::api::{assert_served_by, marked_bundle};
use blackbox::own_database::{Migration, version_body_with_migrations};
use blackbox::people::{alice, carol};
use blackbox::postgres::{Platform, PrivatePostgres};
use blackbox::sql::Sql;
use blackbox::{Vm, admin, assert_api_error, wait};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

#[test]
fn retry_after_losing_create_database_reuses_the_database_and_roles() {
    interrupted(Fault::CreateReply, Finish::Retry);
}

#[test]
fn retry_after_restart_finishes_the_committed_installation() {
    interrupted(Fault::Publish, Finish::Retry);
}

#[test]
fn expiry_reclaims_a_database_without_a_vm_schema() {
    interrupted(Fault::CreateReply, Finish::Expire);
}

#[test]
fn expiry_reclaims_an_installed_but_unpublished_database() {
    interrupted(Fault::Publish, Finish::Expire);
}

#[derive(Clone, Copy)]
enum Finish {
    Retry,
    Expire,
}

#[derive(Clone, Copy)]
enum Fault {
    CreateReply,
    Publish,
}

fn deployment(marker: &str) -> Value {
    version_body_with_migrations(
        &marked_bundle(marker),
        &[],
        &[Migration::new(
            "0000_seed",
            &[
                "CREATE TABLE seed (n integer);",
                "INSERT INTO seed VALUES (51);",
            ],
        )],
    )
}

fn interrupted(fault: Fault, finish: Finish) {
    let pg = PrivatePostgres::start().unwrap();
    let target = format!("{}:{}", pg.host(), pg.port()).parse().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let platform = Platform::on_address(&pg, "provision", listener.local_addr().unwrap());
    let armed = Arc::new(AtomicBool::new(false));
    thread::scope(|scope| {
        let (stop, done) = oneshot::channel();
        scope.spawn(|| proxy(listener, target, &armed, done));
        let vm = Vm::start(&admin::options().platform(&platform));
        let sql = Sql::connect(&pg.url(platform.name())).unwrap();
        let api = vm.api_as(&alice());
        api.create_application("control").expect_status(201);
        api.send_version_verified("control", &deployment("normal"))
            .expect_status(201);
        api.create_application("board").expect_status(201);
        match fault {
            Fault::CreateReply => armed.store(true, Ordering::SeqCst),
            Fault::Publish => {
                // nextval survives rollback. Only the first publication fails.
                sql.batch(
                    "CREATE SEQUENCE publication;
                     CREATE FUNCTION reject_first() RETURNS trigger LANGUAGE plpgsql AS $$
                     BEGIN
                       IF nextval('publication') = 1 THEN RAISE EXCEPTION 'fixture'; END IF;
                       RETURN NEW;
                     END $$;
                     CREATE TRIGGER publishing BEFORE UPDATE ON own_databases
                     FOR EACH ROW WHEN (NOT OLD.ready AND NEW.ready)
                     EXECUTE FUNCTION reject_first()",
                );
            }
        }
        let answer = api.send_version_verified("board", &deployment("original"));
        match fault {
            Fault::CreateReply => assert!(!armed.load(Ordering::SeqCst), "no CREATE reply"),
            Fault::Publish => {
                assert_eq!(
                    sql.value("SELECT is_called FROM publication").as_deref(),
                    Some("t")
                );
                sql.batch("DROP TRIGGER publishing ON own_databases");
            }
        }
        answer.expect_status(503);
        let original = Catalog::board(&sql);
        original.assert_unfinished(&vm, &pg, &sql, fault);
        match finish {
            Finish::Retry => retry(vm, &pg, &sql, &original, fault),
            Finish::Expire => expire(&vm, &pg, &sql, &original),
        }
        drop(stop);
    });
}

#[derive(Debug, PartialEq)]
struct Catalog {
    name: String,
    database: String,
    roles: Vec<Vec<Option<String>>>,
}

impl Catalog {
    fn board(sql: &Sql) -> Self {
        // CREATE may have committed before the database has a comment.
        let name = sql
            .value(
                "SELECT current_database() || '_app_' || id FROM applications WHERE name='board'",
            )
            .unwrap();
        let database = sql
            .value(&format!(
                "SELECT oid FROM pg_database WHERE datname='{name}'"
            ))
            .expect("physical database");
        let roles = sql.batch(&format!(
            "SELECT rolname, oid FROM pg_roles
             WHERE rolname IN ('{name}_owner','{name}_runtime','{name}_platform') ORDER BY rolname"
        ));
        assert_eq!(roles.len(), 3);
        Self {
            name,
            database,
            roles,
        }
    }

    fn assert_unfinished(&self, vm: &Vm, pg: &PrivatePostgres, sql: &Sql, fault: Fault) {
        assert!(vm.api_as(&alice()).versions("board").is_empty());
        let response = vm.get_as(&alice(), "board", "/");
        response.expect_status(404);
        vm.records_of(&response).assert_no_application_code_ran();
        assert_eq!(
            sql.value(
                "SELECT ready FROM own_databases o JOIN applications a ON a.id=o.application_id
                 WHERE a.name='board'"
            )
            .as_deref(),
            Some("f")
        );
        wait::until(
            "release of the own database setup lock",
            Duration::from_secs(5),
            Duration::from_millis(20),
            || {
                sql.value(
                    "SELECT 1 FROM applications WHERE name='board' AND
                     pg_try_advisory_xact_lock(hashtextextended('vm own database ' || id::text, 0))",
                )
            },
        );
        let own = Sql::connect(&pg.url(&self.name)).unwrap();
        // Setup can hold a separate session lock in the own database
        // through publication. Check it before restart can hide a leak.
        wait::until(
            "release of advisory locks in the unfinished database",
            Duration::from_secs(5),
            Duration::from_millis(20),
            || {
                own.value(
                    "SELECT 1 WHERE NOT EXISTS (
                       SELECT FROM pg_locks WHERE locktype = 'advisory' AND granted
                         AND database = (SELECT oid FROM pg_database
                                         WHERE datname = current_database()))",
                )
            },
        );
        assert!(own.value("SELECT to_regclass('public.seed')").is_none());
        match fault {
            Fault::CreateReply => assert!(own.value("SELECT to_regnamespace('vm')").is_none()),
            Fault::Publish => {
                assert!(own.batch("SELECT * FROM vm.migrations").is_empty());
                assert!(own.batch("SELECT * FROM vm.outbox").is_empty());
            }
        }
    }
}

fn retry(vm: Vm, pg: &PrivatePostgres, sql: &Sql, original: &Catalog, fault: Fault) {
    let vm = match fault {
        Fault::CreateReply => vm,
        Fault::Publish => {
            let restarted = vm.restart();
            original.assert_unfinished(&restarted, pg, sql, fault);
            restarted
        }
    };
    assert_eq!(&deploy_board(&vm, pg, sql, "original"), original);
}

fn deploy_board(vm: &Vm, pg: &PrivatePostgres, sql: &Sql, marker: &str) -> Catalog {
    let api = vm.api_as(&alice());
    api.send_version_verified("board", &deployment(marker))
        .expect_status(201);
    assert_eq!(api.versions("board").len(), 1);
    let response = vm.get_as(&alice(), "board", "/");
    assert_served_by(vm, &response, "board", marker, 1);
    let forms = sql.batch(
        "SELECT o.form FROM applications a JOIN own_databases o ON o.application_id=a.id
         WHERE a.name IN ('board','control') AND o.ready AND o.form IS NOT NULL ORDER BY a.name",
    );
    assert_eq!(forms.len(), 2);
    assert_eq!(forms[0], forms[1]);
    let catalog = Catalog::board(sql);
    let own = Sql::connect(&pg.url(&catalog.name)).unwrap();
    assert_eq!(own.batch("SELECT * FROM vm.migrations").len(), 1);
    assert_eq!(
        own.batch("SELECT n FROM seed"),
        vec![vec![Some("51".into())]]
    );
    catalog
}

fn expire(vm: &Vm, pg: &PrivatePostgres, sql: &Sql, original: &Catalog) {
    let holder = Sql::connect(&pg.url(&original.name)).unwrap();
    holder.batch("BEGIN");
    let roles = format!("starts_with(rolname, '{}_')", original.name);
    let usable = format!(
        "SELECT 1 FROM pg_authid WHERE {roles} AND (rolcanlogin OR rolpassword IS NOT NULL)"
    );
    assert!(sql.value(&usable).is_some());
    thread::scope(|scope| {
        let cleanup = scope.spawn(|| {
            let state = Sql::connect(&pg.url(vm.platform().name())).unwrap();
            admin::expire_board(vm, &state);
        });
        wait::until(
            "retirement with credentials closed while DROP is blocked",
            Duration::from_secs(20),
            Duration::from_millis(50),
            || {
                sql.value("SELECT 1 FROM applications WHERE name='board' AND retiring")?;
                sql.value(&usable).is_none().then_some(())
            },
        );
        assert_api_error(
            &vm.api_as(&carol()).create_application("board"),
            409,
            "name-taken",
        );
        assert_eq!(holder.value("SELECT 1").as_deref(), Some("1"));
        drop(holder);
        cleanup.join().unwrap();
    });
    assert!(
        sql.value(&format!(
            "SELECT 1 FROM pg_database WHERE datname='{}' OR oid={}",
            original.name, original.database
        ))
        .is_none()
    );
    assert!(sql.value(&usable).is_none());
    vm.api_as(&alice())
        .create_application("board")
        .expect_status(201);
    let fresh = deploy_board(vm, pg, sql, "replacement");
    assert_ne!(fresh.name, original.name);
    assert_ne!(fresh.database, original.database);
    for role in fresh.roles {
        assert!(original.roles.iter().all(|old| old[1] != role[1]));
    }
    assert!(sql.value(&usable).is_none());
}

fn proxy(
    listener: TcpListener,
    target: SocketAddr,
    armed: &Arc<AtomicBool>,
    mut done: oneshot::Receiver<()>,
) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let mut connections = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    _ = &mut done => break,
                    Some(_) = connections.join_next() => (),
                    accepted = listener.accept(), if connections.len() < 64 => {
                        let (client, _) = accepted.unwrap();
                        connections.spawn(relay(client, target, Arc::clone(armed)));
                    }
                }
            }
            connections.shutdown().await;
        });
}

async fn relay(
    mut client: TcpStream,
    target: SocketAddr,
    armed: Arc<AtomicBool>,
) -> io::Result<()> {
    let mut server = TcpStream::connect(target).await?;
    server.set_nodelay(true)?;
    client.set_nodelay(true)?;
    let (mut input, mut output) = client.split();
    let (mut replies, mut requests) = server.split();
    let downstream = async {
        let mut frame = Vec::new();
        loop {
            let tag = replies.read_u8().await?;
            let length = replies.read_u32().await?;
            if !(4..=1024 * 1024).contains(&length) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            frame.resize(usize::try_from(length - 4).unwrap(), 0);
            replies.read_exact(&mut frame).await?;
            if tag == b'C' && frame == b"CREATE DATABASE\0" && armed.swap(false, Ordering::SeqCst) {
                return Ok(());
            }
            output.write_u8(tag).await?;
            output.write_u32(length).await?;
            output.write_all(&frame).await?;
        }
    };
    tokio::select! {
        result = tokio::io::copy(&mut input, &mut requests) => result.map(|_| ()),
        result = downstream => result,
    }
}

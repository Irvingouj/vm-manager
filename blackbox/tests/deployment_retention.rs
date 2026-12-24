//! A deployment outliving the Application whose name it resolved.

use std::io;
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use blackbox::admin::{self, expire_board, platform_sql};
use blackbox::api::{assert_served_by, marked_bundle};
use blackbox::outbound_surface::DbProxy;
use blackbox::own_database::{Migration, OwnDatabase, version_body_with_migrations};
use blackbox::people::alice;
use blackbox::postgres::{Platform, shared};
use blackbox::static_files::{File, put_file, static_member};
use blackbox::{Vm, wait};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, oneshot};

fn target() -> SocketAddr {
    let pg = shared();
    format!("{}:{}", pg.host(), pg.port()).parse().unwrap()
}

fn start(address: SocketAddr) -> Vm {
    let platform = Platform::on_address(shared(), Platform::fresh().name(), address);
    let vm = Vm::start(&admin::options().platform(&platform));
    vm.api_as(&alice())
        .create_application("board")
        .expect_status(201);
    vm
}

fn version(marker: &str, migrations: &[Migration]) -> Value {
    version_body_with_migrations(&marked_bundle(marker), &[], migrations)
}

fn served(vm: &Vm, marker: &str, number: u64) {
    let response = vm.get_as(&alice(), "board", "/");
    assert_served_by(vm, &response, "board", marker, number);
}

#[test]
fn a_pending_migration_cannot_extend_the_replacements_identical_history() {
    let base = Migration::new("0000_base", &["CREATE TABLE base (id integer);"]);
    delayed_migration(Some(&[base]));
}

#[test]
fn first_provisioning_cannot_migrate_a_replacement() {
    delayed_migration(Some(&[]));
}

#[test]
fn first_provisioning_cannot_create_the_replacements_database() {
    delayed_migration(None);
}

// None leaves the replacement without a Version until after the old answer.
fn delayed_migration(replacement: Option<&[Migration]>) {
    let base = replacement.unwrap_or_default();
    let (old, fresh) = if base.is_empty() {
        ("0000_old", "0000_fresh")
    } else {
        ("0001_old", "0001_fresh")
    };
    let proxy = DbProxy::start(target());
    let vm = start(proxy.address());
    let api = vm.api_as(&alice());
    let sql = platform_sql(&vm);
    let original_id = sql
        .value("SELECT id FROM applications WHERE name='board'")
        .unwrap();
    // Read the catalog directly: an orphan has no Application to join to
    // and provisioning can leave a row without creating a physical database.
    let owners = || sql.batch("SELECT application_id FROM own_databases ORDER BY 1");
    if base.is_empty() {
        assert!(owners().is_empty());
    }
    if !base.is_empty() {
        api.send_version("board", &version("original", base))
            .expect_status(201);
    }
    let file = File::new("old.txt", "only the delayed deployment lists this file");
    let stage = || {
        assert!(matches!(
            put_file(&api, "board", &file.bytes).status,
            200 | 201
        ));
    };
    stage();
    let mut history = base.to_vec();
    history.push(Migration::new(old, &["CREATE TABLE stale (id integer);"]));
    let mut body = version("stale", &history);
    body["static"] = static_member("handler", std::slice::from_ref(&file));
    let request = api
        .request("/v1/applications/board/versions")
        .method("POST")
        .json(&body)
        .timeout(Duration::from_secs(40));
    // Staging is complete. The only request looking up this digest now is
    // the Version checking its files for the Application it has resolved.
    proxy.arm(&file.sha256());
    thread::scope(|scope| {
        let pending = scope.spawn(|| request.send());
        assert!(wait::eventually_every(
            Duration::from_secs(5),
            Duration::from_millis(5),
            || proxy.held() == 1
        ));
        assert_eq!(
            OwnDatabase::find(vm.platform(), "board").is_some(),
            !base.is_empty()
        );
        expire_board(&vm, &sql);
        api.create_application("board").expect_status(201);
        stage();
        if let Some(migrations) = replacement {
            api.send_version("board", &version("replacement", migrations))
                .expect_status(201);
            served(&vm, "replacement", 1);
        }
        let before = api.versions("board");
        let db = OwnDatabase::find(vm.platform(), "board");
        assert_eq!(db.is_some(), replacement.is_some());
        let record = || {
            db.as_ref()
                .map(|db| db.column("SELECT m::text FROM vm.migrations m ORDER BY 1"))
        };
        let applied = record();
        let provisioned = owners();
        if replacement.is_none() {
            assert!(provisioned.is_empty());
        }
        proxy.release();
        let answer = pending.join().unwrap();
        assert_eq!(
            owners(),
            provisioned,
            "deployment for expired Application {original_id} changed own_databases"
        );
        let after = OwnDatabase::find(vm.platform(), "board");
        assert_eq!(
            db.as_ref().map(|db| &db.name),
            after.as_ref().map(|db| &db.name),
            "old deployment changed provisioning (HTTP {})",
            answer.status
        );
        assert!(
            !after.as_ref().is_some_and(|db| db.has_table("stale")),
            "old deployment created stale (HTTP {})",
            answer.status
        );
        assert_eq!(record(), applied);
        assert_eq!(api.versions("board"), before);
        if replacement.is_some() {
            served(&vm, "replacement", 1);
        }
        assert_ne!(answer.status, 201);
    });
    let mut next = base.to_vec();
    next.push(Migration::new(fresh, &["CREATE TABLE fresh (id integer);"]));
    api.send_version("board", &version("fresh", &next))
        .expect_status(201);
    let db = OwnDatabase::find(vm.platform(), "board").unwrap();
    assert!(db.has_table("fresh"));
    served(&vm, "fresh", if replacement.is_some() { 2 } else { 1 });
}

#[test]
fn a_late_successful_commit_reply_cannot_publish_over_a_replacement() {
    late_commit(Replacement::Serving, Reply::Deliver);
}

#[test]
fn a_late_commit_cannot_publish_the_first_version_of_a_replacement() {
    late_commit(Replacement::Empty, Reply::Deliver);
}

#[test]
fn a_late_commit_cannot_reclaim_a_released_name() {
    late_commit(Replacement::Absent, Reply::Deliver);
}

#[test]
fn losing_the_old_commit_reply_keeps_the_replacement_serving() {
    late_commit(Replacement::Serving, Reply::Lose);
}

#[derive(Clone, Copy)]
enum Reply {
    Deliver,
    Lose,
}

#[derive(Clone, Copy)]
enum Replacement {
    Absent,
    Empty,
    Serving,
}

fn inactive(vm: &Vm) {
    let response = vm.get_as(&alice(), "board", "/");
    response.expect_status(404);
    vm.records_of(&response).assert_no_application_code_ran();
}

fn late_commit(replacement: Replacement, reply: Reply) {
    let proxy = Replies::start(reply);
    let vm = start(proxy.address);
    let api = vm.api_as(&alice());
    api.send_bundle("board", &marked_bundle("original"))
        .expect_status(201);
    let sql = platform_sql(&vm);
    sql.batch(
        "CREATE FUNCTION mark_old() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF NEW.number = 2 THEN RAISE NOTICE 'fixture-old-version-insert'; END IF;
           RETURN NEW;
         END $$;
         CREATE TRIGGER fixture_insert AFTER INSERT ON versions
         FOR EACH ROW EXECUTE FUNCTION mark_old()",
    );
    let request = api
        .request("/v1/applications/board/versions")
        .method("POST")
        .json(&version("late", &[]))
        .timeout(Duration::from_secs(40));
    thread::scope(|scope| {
        let pending = scope.spawn(|| request.send());
        proxy
            .held
            .recv_timeout(Duration::from_secs(8))
            .expect("old COMMIT reply");
        assert!(sql.value("SELECT 1 FROM versions WHERE number=2").is_some());
        sql.batch("DROP TRIGGER fixture_insert ON versions");
        expire_board(&vm, &sql);
        let before = match replacement {
            Replacement::Serving => {
                api.create_with_bundle("board", &marked_bundle("replacement"));
                served(&vm, "replacement", 1);
                api.versions("board")
            }
            Replacement::Empty => {
                api.create_application("board").expect_status(201);
                inactive(&vm);
                Vec::new()
            }
            Replacement::Absent => {
                inactive(&vm);
                Vec::new()
            }
        };
        proxy.release.notify_one();
        let answer = pending.join().unwrap();
        match replacement {
            Replacement::Serving => served(&vm, "replacement", 1),
            Replacement::Empty => inactive(&vm),
            Replacement::Absent => {
                inactive(&vm);
                api.get_application("board").expect_status(404);
                api.create_application("board").expect_status(201);
                inactive(&vm);
            }
        }
        assert_eq!(api.versions("board"), before);
        match reply {
            Reply::Deliver => {
                answer.expect_status(201);
            }
            Reply::Lose => blackbox::assert_api_error(&answer, 503, "unavailable"),
        }
    });
    api.send_bundle("board", &marked_bundle("fresh"))
        .expect_status(201);
    let number = match replacement {
        Replacement::Serving => 2,
        Replacement::Empty | Replacement::Absent => 1,
    };
    served(&vm, "fresh", number);
}

struct Replies {
    address: SocketAddr,
    held: std::sync::mpsc::Receiver<()>,
    release: Arc<Notify>,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Replies {
    fn start(reply: Reply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let target = target();
        let (stop, mut done) = oneshot::channel();
        let (signal, held) = std::sync::mpsc::sync_channel(1);
        let release = Arc::new(Notify::new());
        let resume = Arc::clone(&release);
        let worker = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let mut connections = tokio::task::JoinSet::new();
                loop {
                    tokio::select! {
                        _ = &mut done => break,
                        Some(_) = connections.join_next() => (),
                        accepted = listener.accept(), if connections.len() < 64 => {
                            let (client, _) = accepted.unwrap();
                            connections.spawn(forward(client, target, signal.clone(), Arc::clone(&resume), reply));
                        }
                    }
                }
                connections.shutdown().await;
            });
        });
        Self {
            address,
            held,
            release,
            stop: Some(stop),
            worker: Some(worker),
        }
    }
}

impl Drop for Replies {
    fn drop(&mut self) {
        drop(self.stop.take());
        self.worker.take().unwrap().join().unwrap();
    }
}

async fn forward(
    mut client: TcpStream,
    target: SocketAddr,
    signal: std::sync::mpsc::SyncSender<()>,
    resume: Arc<Notify>,
    reply: Reply,
) -> io::Result<()> {
    let mut server = TcpStream::connect(target).await?;
    server.set_nodelay(true)?;
    client.set_nodelay(true)?;
    let (mut input, mut output) = client.split();
    let (mut replies, mut requests) = server.split();
    // The fixture uses cleartext Postgres. Read complete backend frames:
    // a NOTICE and a CommandComplete can each span several TCP reads.
    let downstream = async {
        let mut marked = false;
        let mut body = Vec::new();
        loop {
            let tag = replies.read_u8().await?;
            let length = replies.read_u32().await?;
            if !(4..=1024 * 1024).contains(&length) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            body.resize(usize::try_from(length - 4).unwrap(), 0);
            replies.read_exact(&mut body).await?;
            if tag == b'N'
                && body
                    .split(|b| *b == 0)
                    .any(|field| field == b"Mfixture-old-version-insert")
            {
                marked = true;
            }
            if marked && tag == b'C' && body == b"COMMIT\0" {
                marked = false;
                signal.try_send(()).unwrap();
                tokio::time::timeout(Duration::from_secs(18), resume.notified()).await?;
                if matches!(reply, Reply::Lose) {
                    // Close only the marked connection before forwarding
                    // any byte of the successful CommandComplete.
                    return Ok(());
                }
            }
            output.write_u8(tag).await?;
            output.write_u32(length).await?;
            output.write_all(&body).await?;
        }
    };
    tokio::select! {
        result = tokio::io::copy(&mut input, &mut requests) => result.map(|_| ()),
        result = downstream => result,
    }
}

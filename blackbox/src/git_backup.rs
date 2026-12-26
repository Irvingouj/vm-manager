//! Shared hosted Git test helpers: the native Git Smart HTTP client, the
//! repository layout of an installation's Git store, and the backup/restore
//! fixtures and byte-level store snapshots used by both test files.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use serde_json::Value;

use crate::api::assert_api_error;
use crate::deploy::{
    AUTHOR, AUTHOR_EMAIL, BUILDERS, DEPLOY_TIMEOUT, commit_all, git_binary, init_repository,
    signed_in, source_flags, source_target, tool_path,
};
use crate::http::User;
use crate::people::dana;
use crate::postgres::Platform;
use crate::program::{Finished, run_to_exit};
use crate::sql::Sql;
use crate::tool::{Machine, windows_in};
use crate::vm::{Vm, VmOptions};
use crate::wait;
use crate::walks::Site;

pub const MAIN: &str = "HEAD:refs/heads/main";
const LIMIT: Duration = Duration::from_secs(15);
const COPY_TIMEOUT: Duration = Duration::from_secs(60);

/// The Git store root of an installation: `$XDG_DATA_HOME/vibe/git`.
pub fn volume_root(platform: &Platform) -> PathBuf {
    platform.data_home().join("vibe/git")
}
/// A path of the Git store moved aside, and put back when this guard is
/// dropped or [`Self::restore`]ed. Used by tests that make one repository
/// file or directory unavailable while the program stays up.
pub struct DisplacedPath {
    original: PathBuf,
    saved: PathBuf,
}

impl DisplacedPath {
    /// Moves `original` to `saved`; the caller must restore it before relying
    /// on the store again. Panics if `original` is absent or `saved` exists.
    pub fn move_aside(original: &Path, saved: &Path) -> Self {
        assert!(
            fs::symlink_metadata(original).is_ok(),
            "cannot move absent hosted Git path {}",
            original.display()
        );
        assert!(
            fs::symlink_metadata(saved).is_err(),
            "the saved path already exists: {}",
            saved.display()
        );
        if let Some(parent) = saved.parent() {
            fs::create_dir_all(parent)
                .unwrap_or_else(|e| panic!("cannot create {}: {e}", parent.display()));
        }
        fs::rename(original, saved).unwrap_or_else(|e| {
            panic!(
                "cannot move {} aside to {}: {e}",
                original.display(),
                saved.display()
            )
        });
        Self {
            original: original.to_path_buf(),
            saved: saved.to_path_buf(),
        }
    }

    /// Puts the moved path back now, removing anything a broken program may
    /// have recreated at the original path.
    pub fn restore(mut self) {
        if let Err(error) = self.put_back() {
            panic!(
                "cannot restore {} from {}: {error}",
                self.original.display(),
                self.saved.display()
            );
        }
    }

    fn put_back(&mut self) -> std::io::Result<()> {
        if fs::symlink_metadata(&self.saved).is_err() {
            return Ok(());
        }
        match fs::symlink_metadata(&self.original) {
            Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(&self.original)?,
            Ok(_) => fs::remove_file(&self.original)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        fs::rename(&self.saved, &self.original)
    }
}

impl Drop for DisplacedPath {
    fn drop(&mut self) {
        let _restored = self.put_back();
    }
}

/// One entry of a store snapshot: every directory (including empty ones),
/// every regular file's mode and exact bytes. Hidden installation markers are
/// ordinary files and are therefore part of the snapshot too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stored {
    Directory { mode: u32 },
    File { mode: u32, bytes: Vec<u8> },
}

pub type Tree = BTreeMap<PathBuf, Stored>;

fn collect(path: &Path, relative: &Path, tree: &mut Tree) {
    let metadata = fs::symlink_metadata(path)
        .unwrap_or_else(|e| panic!("cannot inspect {}: {e}", path.display()));
    assert!(
        !metadata.file_type().is_symlink(),
        "unexpected symbolic link in the Git store: {}",
        path.display()
    );
    let mode = metadata.permissions().mode() & 0o7777;
    if metadata.is_dir() {
        tree.insert(relative.to_path_buf(), Stored::Directory { mode });
        let mut entries: Vec<_> = fs::read_dir(path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
            .map(Result::unwrap)
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            collect(&entry.path(), &relative.join(entry.file_name()), tree);
        }
    } else {
        assert!(
            metadata.is_file(),
            "unexpected non-regular entry in the Git store: {}",
            path.display()
        );
        let bytes =
            fs::read(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        tree.insert(relative.to_path_buf(), Stored::File { mode, bytes });
    }
}

/// The entire bytes, file modes and directory shape under `root`.
pub fn snapshot(root: &Path) -> Tree {
    let mut tree = BTreeMap::new();
    collect(root, Path::new(""), &mut tree);
    tree
}

fn describe(node: &Stored) -> String {
    match node {
        Stored::Directory { mode } => format!("directory mode {mode:o}"),
        Stored::File { mode, bytes } => format!("file mode {mode:o}, {} bytes", bytes.len()),
    }
}

/// Asserts that the whole store is exactly as it was before.
pub fn assert_tree_unchanged(before: &Tree, after: &Tree, what: &str) {
    let mut differences = Vec::new();
    for (path, node) in before {
        match after.get(path) {
            None => differences.push(format!("removed {}", path.display())),
            Some(other) if other != node => differences.push(format!(
                "changed {} from {} to {}",
                path.display(),
                describe(node),
                describe(other)
            )),
            Some(_) => {}
        }
    }
    for (path, node) in after {
        if !before.contains_key(path) {
            differences.push(format!("added {} ({})", path.display(), describe(node)));
        }
    }
    assert!(
        differences.is_empty(),
        "{what} changed the Git store: {}",
        differences.join("; ")
    );
}

/// Asserts that the hidden installation/namespace/owner markers are present
/// as empty regular files in the store snapshot.
pub fn assert_hidden_markers(tree: &Tree) {
    for prefix in [".vibe-root-", ".vibe-namespace-", ".vibe-owner-"] {
        let found: Vec<_> = tree
            .iter()
            .filter_map(|(path, node)| {
                let name = path.file_name()?.to_str()?;
                if name.starts_with(prefix) {
                    Some((path, node))
                } else {
                    None
                }
            })
            .collect();
        assert!(
            !found.is_empty(),
            "the Git store has no {prefix} marker: {:?}",
            tree.keys().collect::<Vec<_>>()
        );
        for (path, node) in found {
            match node {
                Stored::File { bytes, .. } => assert!(
                    bytes.is_empty(),
                    "the marker {} is not empty",
                    path.display()
                ),
                Stored::Directory { .. } => {
                    panic!("the marker {} is a directory", path.display())
                }
            }
        }
    }
}

fn remove_path(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path)
            .unwrap_or_else(|e| panic!("cannot remove {}: {e}", path.display())),
        Ok(_) => fs::remove_file(path)
            .unwrap_or_else(|e| panic!("cannot remove {}: {e}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => panic!("cannot inspect {}: {error}", path.display()),
    }
}

/// Copies a directory tree byte-for-byte (including hidden files, modes and
/// empty directories) to `to`, replacing anything already at `to`.
fn copy_tree(from: &Path, to: &Path) {
    remove_path(to);
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)
            .unwrap_or_else(|e| panic!("cannot create {}: {e}", parent.display()));
    }
    let mut cp = Command::new("/usr/bin/cp");
    cp.env_clear().args(["-a", "--"]).arg(from).arg(to);
    let result = run_to_exit(cp, COPY_TIMEOUT)
        .unwrap_or_else(|problem| panic!("cannot run cp for {}: {problem}", from.display()));
    assert!(
        result.status.is_some_and(|status| status.success()),
        "cp -a {} {} failed: {}",
        from.display(),
        to.display(),
        result.stderr
    );
}

/// Saves a store root in `backup`.
pub fn save_store(platform: &Platform, backup: &Path) {
    copy_tree(&volume_root(platform), backup);
}

/// Replaces the platform's data home/store with the saved volume.
pub fn restore_store(backup: &Path, platform: &Platform) {
    copy_tree(backup, &volume_root(platform));
}

pub fn url(address: SocketAddr, path: &str) -> String {
    assert!(address.ip().is_loopback());
    format!("http://{address}{path}")
}

/// Every regular file under `dir`, recursively.
pub fn files(dir: &Path) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    for item in fs::read_dir(dir).unwrap() {
        let item = item.unwrap();
        let kind = item.file_type().unwrap();
        if kind.is_dir() {
            found.extend(files(&item.path()));
        } else {
            assert!(kind.is_file(), "unexpected link in {}", dir.display());
            found.insert(item.path());
        }
    }
    found
}

/// The installed pack/index files of a repository.
pub fn installed(repo: &Path) -> BTreeSet<PathBuf> {
    files(&repo.join("objects/pack"))
}

/// The one Application repository under the installation's Git store.
pub fn repository(platform: &Platform) -> PathBuf {
    let root = volume_root(platform)
        .canonicalize()
        .unwrap_or_else(|e| panic!("cannot resolve the Git store: {e}"));
    let mut path = root.clone();
    for _ in 0..2 {
        assert!(path.starts_with(&root));
        let dirs: Vec<_> = fs::read_dir(&path)
            .unwrap_or_else(|e| panic!("cannot list {}: {e}", path.display()))
            .map(Result::unwrap)
            .filter(|entry| entry.file_type().unwrap().is_dir())
            .map(|entry| entry.path())
            .collect();
        assert_eq!(
            dirs.len(),
            1,
            "expected one Git directory in {path:?}: {dirs:?}"
        );
        path = dirs.into_iter().next().unwrap();
    }
    assert_eq!(path.extension().and_then(|ext| ext.to_str()), Some("git"));
    path
}

/// Application id as the canonical positive decimal text.
pub fn application_id(db: &Sql, app: &str) -> String {
    db.value(&format!("SELECT id FROM applications WHERE name='{app}'"))
        .unwrap_or_else(|| panic!("no Application {app:?} in the platform database"))
}

pub fn git_path(vm: &Vm, app: &str) -> String {
    let db = Sql::connect(vm.platform().url()).unwrap();
    format!("/v1/applications/{app}/git/{}", application_id(&db, app))
}

/// A fresh installation with one Application created by dana in builders.
pub fn installation(app: &str) -> Vm {
    let vm = crate::vm::vm();
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .create_application(app)
        .expect_status(201);
    vm
}

/// Clones the platform database at its current committed contents. The
/// source program must be stopped first; any remaining sessions are ended.
pub fn clone_platform(source: &Platform) -> Platform {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let suffix = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("{}_backup_{}_{}", source.name(), std::process::id(), suffix);
    let target = Platform::named(&name);
    let base = source
        .url()
        .strip_suffix(source.name())
        .expect("platform URL ends with the database name")
        .trim_end_matches('/');
    let admin = Sql::connect(&format!("{base}/postgres")).unwrap();
    admin.batch(&format!(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
         WHERE datname = '{}' AND pid <> pg_backend_pid()",
        source.name()
    ));
    wait::until(
        "the source database has no client sessions",
        LIMIT,
        Duration::from_millis(25),
        || {
            let count = admin.value(&format!(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = '{}'",
                source.name()
            ));
            (count.as_deref() == Some("0")).then_some(())
        },
    );
    admin.batch(&format!(
        "CREATE DATABASE \"{name}\" WITH TEMPLATE \"{}\"",
        source.name()
    ));
    target
}

/// Places one valid pack/index pair in `pending/pack` (abandoned work that a
/// mismatch refusal must neither install nor delete).
pub fn add_abandoned_pending_pair(repo: &Path) {
    let packs = installed(repo);
    let pack = packs
        .iter()
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("pack"))
        .unwrap_or_else(|| panic!("no installed pack in {}", repo.display()));
    let index = pack.with_extension("idx");
    assert!(index.is_file(), "installed pack has no index: {pack:?}");
    let pending = repo.join("pending/pack");
    fs::create_dir_all(&pending).unwrap();
    for file in [pack, &index] {
        fs::copy(file, pending.join(file.file_name().unwrap()))
            .unwrap_or_else(|e| panic!("cannot copy {file:?} to pending: {e}"));
    }
}

/// Removes every loose publishable ref so that a boundary fixture can add
/// only the ref it tests.
pub fn strip_publishable_refs(repo: &Path) {
    let main = repo.join("refs/heads/main");
    if main.exists() {
        fs::remove_file(&main).unwrap();
    }
    let tips = repo.join("refs/vibe/tips");
    if tips.exists() {
        for entry in fs::read_dir(&tips).unwrap().map(Result::unwrap) {
            remove_path(&entry.path());
        }
    }
}

/// Starts the program against the platform's store and asserts that the
/// whole store is byte-for-byte unchanged after every refusal category.
pub fn assert_start_refused_and_unchanged(
    options: &VmOptions,
    platform: &Platform,
    app: &str,
    forbidden_sha: &str,
) {
    let store = volume_root(platform);
    let before = snapshot(&store);
    let vm = Vm::start(options);
    assert_hosted_refused(&vm, app, forbidden_sha);
    drop(vm);
    assert_tree_unchanged(&before, &snapshot(&store), "a refused hosted Git request");
}

/// Asserts the raw `503 unavailable` refusal on Git discovery, both RPCs and
/// the source checkout endpoint, without any ref or commit leaking.
pub fn assert_hosted_refused(vm: &Vm, app: &str, forbidden_sha: &str) {
    let builder = dana().in_groups(&[BUILDERS]);
    let base = git_path(vm, app);
    for target in [
        format!("{base}/info/refs?service=git-upload-pack"),
        format!("{base}/info/refs?service=git-receive-pack"),
        format!("/v1/applications/{app}/source"),
        format!("/v1/applications/{app}/source?commit={forbidden_sha}"),
    ] {
        let response = vm.api_request(&target).as_user(&builder).send();
        assert_api_error(&response, 503, "unavailable");
        assert!(
            !response.text().contains(forbidden_sha),
            "the refusal of {target} leaked {forbidden_sha}: {}",
            response.describe()
        );
    }
    for service in ["git-upload-pack", "git-receive-pack"] {
        let response = vm
            .api_request(&format!("{base}/{service}"))
            .as_user(&builder)
            .method("POST")
            .header("Content-Type", format!("application/x-{service}-request"))
            .header("Accept", format!("application/x-{service}-result"))
            .body(b"0000")
            .send();
        assert_api_error(&response, 503, "unavailable");
        assert!(
            !response.text().contains(forbidden_sha),
            "the refusal of {service} leaked {forbidden_sha}: {}",
            response.describe()
        );
    }
}

/// Asserts every hosted path refuses: raw discovery/RPCs/checkout, native Git
/// ls-remote/fetch/force-push, the tool's clone and the tool's publication.
pub fn assert_every_hosted_path_refused(vm: &Vm, app: &str, forbidden_sha: &str) {
    assert_hosted_refused(vm, app, forbidden_sha);
    let client = GitClient::new(vm, app, Some(&dana().in_groups(&[BUILDERS])));
    client.init();
    let _ = client.commit("refused local commit");
    let remote = client.remote(vm);
    let listed = client.denied(&["ls-remote", &remote]);
    assert!(
        !listed.stdout.contains(forbidden_sha),
        "ls-remote leaked {forbidden_sha}: {}",
        listed.stdout
    );
    let fetched = client.denied(&["fetch", &remote, forbidden_sha]);
    assert!(
        !fetched.stdout.contains(forbidden_sha),
        "fetch leaked {forbidden_sha}: {}",
        fetched.stdout
    );
    let pushed = client.denied(&["push", "--force", &remote, MAIN]);
    assert!(
        !pushed.stdout.contains(forbidden_sha),
        "push leaked {forbidden_sha}: {}",
        pushed.stdout
    );

    let machine = signed_in(vm);
    let path = tool_path(&machine);
    let destination = machine.cwd().join("blocked-clone");
    let cloned = machine.run_into_files(
        &["clone", app, destination.to_str().unwrap(), "--json"],
        &[("PATH", &path)],
        DEPLOY_TIMEOUT,
    );
    cloned.json_error(1, "unavailable");
    assert!(
        !destination.exists(),
        "vibe clone created {} after refusal",
        destination.display()
    );

    let publish = machine.root().join("publish-attempt");
    fs::create_dir(&publish).unwrap();
    init_repository(&publish);
    fs::write(publish.join("file"), "refused publication").unwrap();
    commit_all(&publish, "refused publication");
    let confirmation = source_target(&machine, &publish, Some(app), &[]);
    let mut args = vec![
        "push",
        app,
        "--project",
        publish.to_str().unwrap(),
        "--json",
    ];
    args.extend_from_slice(&source_flags(&confirmation));
    let published = machine.run_into_files(
        &args,
        &[
            ("PATH", &path),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ],
        DEPLOY_TIMEOUT,
    );
    published.json_error(1, "unavailable");
}

/// How a native Git client reaches the hosted repository.
enum Transport {
    /// Plain HTTP to the program's loopback address.
    Plain,
    /// HTTPS to `api.<domain>:<port>` through the site's TLS front.
    Https {
        port: u16,
        ca_file: String,
        resolve: String,
    },
}

/// A native Git client on a pristine machine of its own.
pub struct GitClient {
    machine: Machine,
    pub credential: Option<String>,
    host: String,
    pub path: String,
    transport: Transport,
}

impl GitClient {
    pub fn new(vm: &Vm, app: &str, who: Option<&User>) -> Self {
        let machine = Machine::new();
        fs::create_dir(machine.root().join("empty")).unwrap();
        let credential = who.map(|user| vm.api_as(user).tool_credential().0);
        Self {
            machine,
            credential,
            host: vm.api_host(),
            path: git_path(vm, app),
            transport: Transport::Plain,
        }
    }

    /// A native Git client over HTTPS to the Application's hosted
    /// repository behind `site`'s TLS front. The credential, when given, is
    /// passed only in the child process environment as a URL-scoped
    /// `http.<remote>.extraHeader`. The test CA is trusted through
    /// `GIT_SSL_CAINFO`; `api.<domain>:<port>` resolves to loopback with
    /// `http.curloptResolve`.
    pub fn https(site: &Site, app: &str, credential: Option<&str>) -> Self {
        let vm = &site.at.vm;
        let machine = Machine::new();
        fs::create_dir(machine.root().join("empty")).unwrap();
        let host = vm.api_host();
        let port = site.port();
        let (_, ca_file) = site.ca_env();
        let resolve = format!("{host}:{port}:127.0.0.1");
        Self {
            machine,
            credential: credential.map(str::to_owned),
            host,
            path: git_path(vm, app),
            transport: Transport::Https {
                port,
                ca_file,
                resolve,
            },
        }
    }

    pub fn remote(&self, vm: &Vm) -> String {
        match &self.transport {
            Transport::Plain => url(vm.address(), &self.path),
            Transport::Https { port, .. } => {
                format!("https://{}:{}{}", self.host, port, self.path)
            }
        }
    }

    pub fn repo(&self) -> PathBuf {
        self.machine.cwd().join("repo")
    }

    pub fn git(&self, args: &[&str]) -> Finished {
        let mut command = Command::new(git_binary());
        let empty = self.machine.root().join("empty");
        command
            .env_clear()
            .current_dir(self.machine.cwd())
            .env("HOME", self.machine.home())
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TEMPLATE_DIR", &empty)
            .env("GIT_CEILING_DIRECTORIES", self.machine.root())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", AUTHOR)
            .env("GIT_AUTHOR_EMAIL", AUTHOR_EMAIL)
            .env("GIT_COMMITTER_NAME", AUTHOR)
            .env("GIT_COMMITTER_EMAIL", AUTHOR_EMAIL)
            .args([
                "-c",
                "credential.helper=",
                "-c",
                "http.followRedirects=false",
            ])
            .args(["-c", "http.lowSpeedLimit=1", "-c", "http.lowSpeedTime=5"])
            .args(["-c", &format!("core.hooksPath={}", empty.display())]);
        let authenticating = matches!(
            args.first(),
            Some(&("push" | "clone" | "fetch" | "ls-remote"))
        );
        match &self.transport {
            Transport::Plain => {
                command
                    .env("GIT_ALLOW_PROTOCOL", "http")
                    .env("GIT_CONFIG_COUNT", "1")
                    .env("GIT_CONFIG_KEY_0", "http.extraHeader")
                    .env("GIT_CONFIG_VALUE_0", format!("Host: {}", self.host));
                if authenticating && let Some(secret) = &self.credential {
                    command
                        .env("GIT_CONFIG_COUNT", "2")
                        .env("GIT_CONFIG_KEY_1", "http.extraHeader")
                        .env(
                            "GIT_CONFIG_VALUE_1",
                            format!("Authorization: Bearer {secret}"),
                        );
                }
            }
            Transport::Https {
                port,
                ca_file,
                resolve,
            } => {
                command
                    .env("GIT_ALLOW_PROTOCOL", "https")
                    .env("GIT_SSL_CAINFO", ca_file)
                    .args(["-c", &format!("http.curloptResolve={resolve}")])
                    .args(["-c", "http.sslVerify=true"])
                    .args(["-c", "http.proxy="]);
                if authenticating && let Some(secret) = &self.credential {
                    let remote = format!("https://{}:{}{}", self.host, port, self.path);
                    command
                        .env("GIT_CONFIG_COUNT", "1")
                        .env("GIT_CONFIG_KEY_0", format!("http.{remote}.extraHeader"))
                        .env(
                            "GIT_CONFIG_VALUE_0",
                            format!("Authorization: Bearer {secret}"),
                        );
                } else {
                    command.env("GIT_CONFIG_COUNT", "0");
                }
            }
        }
        if self.repo().exists() {
            command.current_dir(self.repo());
        }
        command.args(args);
        let result = run_to_exit(command, LIMIT).unwrap_or_else(|_| panic!("cannot start Git"));
        assert!(result.status.is_some(), "Git timed out: {args:?}");
        if let Some(secret) = &self.credential {
            let texts = [
                ("stdout".into(), result.stdout.clone()),
                ("stderr".into(), result.stderr.clone()),
                (
                    "config".into(),
                    fs::read_to_string(self.repo().join(".git/config")).unwrap_or_default(),
                ),
            ];
            assert!(
                windows_in(&texts, secret).is_empty(),
                "Git exposed a credential"
            );
        }
        result
    }

    pub fn ok(&self, args: &[&str]) -> String {
        let result = self.git(args);
        assert!(
            result.status.unwrap().success(),
            "git {args:?}: {}",
            result.stderr
        );
        result.stdout.trim().to_owned()
    }

    pub fn denied(&self, args: &[&str]) -> Finished {
        let result = self.git(args);
        assert!(
            !result.status.unwrap().success(),
            "unexpected success: git {args:?}"
        );
        result
    }

    pub fn init(&self) {
        self.ok(&["init", "-b", "main", "repo"]);
    }

    pub fn commit(&self, text: &str) -> String {
        fs::write(self.repo().join("file"), text).unwrap();
        self.ok(&["add", "file"]);
        self.ok(&["commit", "-m", text]);
        self.ok(&["rev-parse", "HEAD"])
    }

    pub fn source_pack(&self, tip: &str) -> String {
        let name = format!("source-pack-{tip}");
        let prefix = self.machine.root().join(&name);
        let hash = self.ok(&[
            "pack-objects",
            "--all",
            "--window=0",
            "--no-reuse-object",
            "--no-reuse-delta",
            prefix.to_str().unwrap(),
        ]);
        assert_eq!(hash.len(), 40, "pack hash: {hash:?}");
        let path = self.machine.root().join(format!("{name}-{hash}.pack"));
        let bytes = fs::read(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        assert!(bytes.starts_with(b"PACK"), "{}", path.display());
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    /// Fails unless the remote URL, this client's machine files and the
    /// platform log hold none of the credential.
    pub fn assert_no_credential_kept(&self, vm: &Vm) {
        let Some(secret) = &self.credential else {
            return;
        };
        assert!(
            !self.remote(vm).contains(secret.as_str()),
            "the remote URL holds the credential"
        );
        let files = self.machine.files_holding(secret);
        assert!(
            files.is_empty(),
            "Git machine files hold the credential: {files:?}"
        );
        let texts = [("platform log".to_owned(), format!("{:?}", vm.lines()))];
        let leaks = windows_in(&texts, secret);
        assert!(
            leaks.is_empty(),
            "the platform log holds the credential: {leaks:?}"
        );
    }

    pub fn tip(&self, vm: &Vm, expected: &str) {
        let refs = self.ok(&[
            "ls-remote",
            "--symref",
            &self.remote(vm),
            "HEAD",
            "refs/heads/main",
        ]);
        assert!(
            refs.lines()
                .any(|line| line == "ref: refs/heads/main\tHEAD"),
            "{refs}"
        );
        for name in ["HEAD", "refs/heads/main"] {
            assert!(
                refs.lines()
                    .any(|line| line == format!("{expected}\t{name}")),
                "{refs}"
            );
        }
        if let Some(secret) = &self.credential {
            assert!(
                windows_in(
                    &[("platform log".into(), format!("{:?}", vm.lines()))],
                    secret
                )
                .is_empty(),
                "the platform log exposed a Git credential"
            );
        }
    }
}

/// Fetches one registered tip by full SHA-1 into a fresh repository.
pub fn fetch_from_scratch(vm: &Vm, app: &str, who: &User, sha: &str, contents: &str) {
    let fresh = GitClient::new(vm, app, Some(who));
    fresh.init();
    fresh.ok(&["fetch", &fresh.remote(vm), sha]);
    assert_eq!(fresh.ok(&["rev-parse", "FETCH_HEAD"]), sha);
    assert_eq!(fresh.ok(&["show", "FETCH_HEAD:file"]), contents);
    fresh.ok(&["fsck", "--full", sha]);
}

/// The push history of the test's Application, pinned to exact rows.
pub fn audit(vm: &Vm, app: &str, expected: &[(&str, &str)]) -> Value {
    let body = vm
        .api_as(&dana())
        .get(&format!("/v1/applications/{app}/pushes"))
        .expect_status(200)
        .json();
    assert_eq!(body["application"], app);
    let rows = body["pushes"].as_array().unwrap();
    assert_eq!(rows.len(), expected.len(), "{body}");
    for (row, (sha, person)) in rows.iter().zip(expected) {
        assert_eq!(row["git_commit"], *sha);
        assert_eq!(row["pushed_by"], *person);
        assert!(crate::own_tls::is_rfc3339(
            row["pushed_at"].as_str().unwrap()
        ));
    }
    body
}

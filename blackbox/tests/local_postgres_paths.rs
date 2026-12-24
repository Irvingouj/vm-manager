#![cfg(unix)]

use blackbox::local::{
    LOCAL_TIMEOUT, Local, OUTSIDER, local_postgres_bin, local_project, request_args,
};
use blackbox::program::{run_to_exit, vm_binary};
use blackbox::project::stand_ins;
use blackbox::wait;
use serde_json::Value;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

// Observe the file while initdb has it. Keep the test's own copy private.
fn observed(action: &str) -> Local {
    let local = Local::new();
    let script = format!(
        r#"
here=${{0%/*}}
for arg do
  case "$arg" in
    --pwfile=*)
      file=${{arg#--pwfile=}}
      (
        umask 077
        printf %s "$file" > "$here/path"
        stat -c %a "$file" "${{file%/*}}" > "$here/modes" 2>/dev/null ||
          stat -f %Lp "$file" "${{file%/*}}" > "$here/modes"
        printf '%s\n' "$(cat "$file")" >> "$here/passwords"
        touch "$here/ready"
      )
      {action}
      ;;
  esac
done
exec "$here/real/initdb" "$@""#
    );
    let bin = stand_ins(
        &local.machine.root().join("Données PG"),
        &[("initdb", &script)],
    );
    symlink(local_postgres_bin(), bin.join("real")).unwrap();
    for name in ["postgres", "pg_ctl"] {
        symlink(Path::new("real").join(name), bin.join(name)).unwrap();
    }
    local.with_bin(bin.to_str().unwrap())
}

fn check(local: &Local, dir: &Path, tmp: &Path, calls: usize, stdout: &str, stderr: &str) {
    let bin = local.machine.root().join("Données PG");
    let path = fs::read(bin.join("path")).expect("initdb received --pwfile");
    let file = Path::new(OsStr::from_bytes(&path));
    assert_eq!(
        file.parent().unwrap().parent(),
        Some(tmp),
        "initdb must receive the exact TMPDIR bytes"
    );
    assert_eq!(fs::read_to_string(bin.join("modes")).unwrap(), "600\n700\n");
    assert!(!file.parent().unwrap().try_exists().unwrap());
    let passwords = fs::read_to_string(bin.join("passwords")).unwrap();
    assert_eq!(passwords.lines().count(), calls);
    for password in passwords.lines() {
        assert!(password.len() >= 8);
        assert!(!stdout.contains(password) && !stderr.contains(password));
    }
    for name in ["postgres.log", "vibe.log"] {
        let log = match fs::read(dir.join(".vibe/local").join(name)) {
            Ok(log) => log,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => panic!("reading {name}: {e}"),
        };
        for password in passwords.lines() {
            assert!(
                !log.windows(password.len())
                    .any(|w| w == password.as_bytes()),
                "private Postgres password found in {name}"
            );
        }
    }
    assert!(local.processes_after(Duration::from_secs(3)).is_empty());
}

#[test]
fn initdb_gets_the_bytes_of_tmpdir() {
    let local = observed(r#""$here/real/initdb" "$@" && touch "$here/initialized"; exit $?"#);
    let project = local_project(&local.machine, "bytepath", &[]);
    let tmp = local.tmp().join(OsStr::from_bytes(b"tmp\xff"));
    fs::create_dir(&tmp).unwrap();
    local.watch(&project.dir);
    let mut request = Command::new(vm_binary());
    request
        .env_clear()
        .env("HOME", local.machine.home())
        .env("PATH", std::env::var_os("PATH").unwrap())
        .envs(local.env())
        .env("TMPDIR", &tmp)
        .current_dir(local.machine.cwd())
        .args(request_args(&project.dir, "/", OUTSIDER, true, &[]));
    let run = run_to_exit(request, LOCAL_TIMEOUT).unwrap();
    assert!(run.status.is_some(), "request timed out");
    check(&local, &project.dir, &tmp, 1, &run.stdout, &run.stderr);
    // Only the Postgres boundary is specified for arbitrary byte paths.
    assert!(local.machine.root().join("Données PG/initialized").exists());
}

#[test]
fn unicode_and_spaces_survive_restart_and_reset() {
    let local = observed("");
    let mut project = local_project(&local.machine, "unicodepath", &[]);
    let dir = project.dir.with_extension("équipe 東京");
    fs::rename(&project.dir, &dir).unwrap();
    project.dir = dir;
    let dir = &project.dir;
    let tmp = local.tmp().join("temporaire été");
    fs::create_dir(&tmp).unwrap();
    let env = [("TMPDIR", tmp.to_str().unwrap())];
    let request = |calls| {
        let run = local.request_with_env(dir, "/print", OUTSIDER, &[], &env);
        check(&local, dir, &tmp, calls, &run.stdout, &run.stderr);
        assert_eq!(run.code, Some(0));
        assert!(serde_json::from_str::<Value>(&run.stdout).unwrap()["status"] == 200);
    };
    request(1);
    request(1);
    let reset = local.run(
        &[
            "local",
            "reset",
            "--project",
            dir.to_str().unwrap(),
            "--json",
        ],
        &env,
    );
    check(&local, dir, &tmp, 2, &reset.stdout, &reset.stderr);
    assert_eq!(reset.code, Some(0));
    assert!(serde_json::from_str::<Value>(&reset.stdout).unwrap()["reset"] == true);
    request(2);
}

#[test]
fn a_failed_or_interrupted_initdb_leaves_no_password_file() {
    for (action, reason) in [
        ("exit 42", "postgres-failed"),
        ("exec sleep 60", "interrupted"),
    ] {
        let local = observed(action);
        let project = local_project(&local.machine, "initcleanup", &[]);
        let running = local.spawn_request(&project.dir, "/", OUTSIDER, &[]);
        if reason == "interrupted" {
            let ready = local.machine.root().join("Données PG/ready");
            wait::within(Duration::from_secs(30), Duration::from_millis(20), || {
                ready.exists().then_some(()).ok_or(())
            })
            .expect("initdb started");
            running.signal("INT");
        }
        let run = running.wait(Duration::from_secs(30));
        check(
            &local,
            &project.dir,
            &local.tmp(),
            1,
            &run.stdout,
            &run.stderr,
        );
        assert_eq!(run.code, Some(1));
        assert!(serde_json::from_str::<Value>(&run.stdout).unwrap()["error"]["reason"] == reason);
    }
}

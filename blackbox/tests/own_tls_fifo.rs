//! Worst case while red: one server blocked in open(2) on a writerless
//! FIFO. Only the child opens it. serve_once kills it on timeout; Vm's
//! guard kills it on failure, including a missed shutdown deadline.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::time::{Duration, Instant};

use blackbox::engine_process::signal;
use blackbox::memory_cap::locked;
use blackbox::natives::gone_within;
use blackbox::own_tls::{
    CERT_VAR, KEY_VAR, Pair, Place, Serving, TAKEN_WITHIN, assert_no_key_in, listened, serve_once,
    wait_until_served,
};
use blackbox::storage::mkfifo;
use blackbox::tls::{Authority, text_of};
use blackbox::{VmOptions, wait};

#[derive(Clone, Copy)]
enum File {
    Certificate,
    Key,
}

impl File {
    fn path(self, place: &Place) -> &Path {
        match self {
            Self::Certificate => &place.cert,
            Self::Key => &place.key,
        }
    }

    fn obstruct(self, place: &Place) {
        let fifo = place.dir().join("pipe");
        mkfifo(&fifo);
        let link = place.dir().join("next");
        symlink(fifo, &link).unwrap();
        fs::rename(link, self.path(place)).unwrap();
    }

    fn startup(self, variable: &str) {
        let _lock = locked();
        let pair = Pair::installation(&Authority::new("Startup with a pipe"));
        let place = Place::new();
        place.write(&pair);
        self.obstruct(&place);
        let (run, elapsed) = serve_once(
            &[],
            &[
                (CERT_VAR, &text_of(&place.cert)),
                (KEY_VAR, &text_of(&place.key)),
            ],
        );
        assert_no_key_in(
            &[("stdout", &run.stdout), ("stderr", &run.stderr)],
            &[&pair.key_pem()],
        );
        assert!(
            elapsed < Duration::from_secs(15)
                && run.status.is_some_and(|s| s.code().is_some_and(|c| c != 0)),
            "{variable}: expected a startup refusal, got {} after {elapsed:?}",
            run.status_text()
        );
        assert!(!listened(&run));
        assert!(run.stderr.contains(variable) && run.stderr.contains(&text_of(self.path(&place))));
        let reason = run.stderr.to_lowercase();
        assert!(
            ["regular", "not a file", "read", "fifo"]
                .iter()
                .any(|word| reason.contains(word))
        );
    }

    fn reload(self) {
        let _lock = locked();
        let serving = server();
        let old = serving.pair.fingerprint();
        let next = Pair::installation(&serving.authority);
        let replacement = Place::new();
        replacement.write(&next);
        self.obstruct(&serving.place);
        let refused = wait::eventually_every(TAKEN_WITHIN, Duration::from_millis(250), || {
            assert_eq!(serving.served().unwrap(), old);
            !serving.refused().is_empty()
        });
        assert_eq!(serving.served().unwrap(), old);
        // Install the unobstructed half first. Never write through the
        // link to the pipe, even after a missed refusal.
        for file in match self {
            Self::Certificate => [Self::Key, Self::Certificate],
            Self::Key => [Self::Certificate, Self::Key],
        } {
            let link = serving.place.dir().join("next");
            symlink(file.path(&replacement), &link).unwrap();
            fs::rename(link, file.path(&serving.place)).unwrap();
        }
        let changed = Instant::now();
        wait_until_served(
            serving.address(),
            &next.fingerprint(),
            changed,
            TAKEN_WITHIN,
        )
        .expect("watcher did not recover after replacing the FIFO link");
        assert!(changed.elapsed() < TAKEN_WITHIN);
        assert!(refused, "no refusal while the link pointed at the FIFO");
        assert!(wait::eventually(Duration::from_secs(2), || serving
            .loaded()
            .len()
            == 2));
        serving.assert_no_key_logged(&[&next.key_pem()]);
    }
}

fn server() -> Serving {
    Serving::start_with(
        VmOptions::new().stand_in_sign_in().memory_cap_mib(768),
        Pair::installation,
    )
}

#[test]
fn a_link_to_a_certificate_fifo_fails_startup() {
    File::Certificate.startup(CERT_VAR);
}

#[test]
fn a_link_to_a_key_fifo_fails_startup() {
    File::Key.startup(KEY_VAR);
}

#[test]
fn the_watcher_recovers_from_a_certificate_fifo() {
    File::Certificate.reload();
}

#[test]
fn the_watcher_recovers_from_a_key_fifo() {
    File::Key.reload();
}

#[test]
fn shutdown_does_not_need_a_writer_to_release_the_watcher() {
    let _lock = locked();
    let serving = server();
    File::Certificate.obstruct(&serving.place);
    // Let a five-second look start even when open never returns. A
    // missing refusal must not prevent the shutdown check from running.
    let _refused = wait::eventually(TAKEN_WITHIN, || !serving.refused().is_empty());
    assert_eq!(serving.served().unwrap(), serving.pair.fingerprint());
    let pid = serving.vm.pid();
    signal(pid, "TERM");
    assert!(
        gone_within(pid, Duration::from_secs(15)),
        "server still running after SIGTERM"
    );
}

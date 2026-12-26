//! A static file of 25 MiB is served as it is read (CONTRACT.md, "Static
//! files: A file's answer": "The body is sent as it is read, in pieces; the
//! program's memory does not grow with the file's size"; the bounds of
//! "What is carried, and what is refused" and "On the platform's API").
//!
//! One test, alone in its file: it measures the program's resident memory
//! while a file of 25 MiB is answered whole and by range, and a client that
//! goes away in the middle of it. A client that takes no byte for 30
//! seconds is ended as a host-fed body's is ("What an Application is
//! handed"); that wait is too long for a test and is read in the code at
//! review.
//!
//! Time: some seconds (25 MiB uploaded, then read four times). Worst case
//! while red: the file is read whole into the program's memory once per
//! request, 25 MiB at a time, one request at a time; the rig's cap (4 GiB)
//! is far above it.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use blackbox::api::assert_api_error;
use blackbox::people::{alice, rita};
use blackbox::static_files::{
    APP, File, ask, assert_file_headers, get, pattern, put_file, sha256_hex, static_member,
    version_with,
};
use blackbox::storage_range::{engine_rss, peak_rss_of_program_and_engines};
use blackbox::vm::vm;

const MIB: usize = 1024 * 1024;

#[test]
fn a_file_of_25_mib_is_answered_whole_and_by_range_with_memory_that_does_not_grow_with_it() {
    let vm = vm();
    let api = vm.api_as(&alice());
    api.create_application(APP).expect_status(201);
    api.share_with_everyone(APP);
    // 25 MiB is taken by the route; one byte more is refused from the length
    // it states, before any of it is read.
    let big = File::new("big.m4a", pattern(25 * MIB));
    put_file(&api, APP, &big.bytes).expect_status(201);
    let refused = api
        .request(&format!(
            "/v1/applications/{APP}/static/files/{}",
            sha256_hex(b"x")
        ))
        .method("PUT")
        .body(b"x")
        .declare_length(25 * MIB + 1)
        .timeout(Duration::from_secs(20))
        .send();
    assert_api_error(&refused, 413, "too-large");
    let page = File::new("index.html", "home");
    put_file(&api, APP, &page.bytes).expect_status(201);
    let files = [big.clone(), page];
    api.send_version_verified(
        APP,
        &version_with(
            &blackbox::api::marked_bundle("one"),
            &static_member("handler", &files),
        ),
    )
    .expect_status(201);
    // Warm up with a small file, then measure.
    assert_eq!(get(&vm, "/index.html").status, 200);
    let pid = vm.pid();
    let program_before = blackbox::body::try_memory_of(pid, "VmRSS").unwrap_or(0);
    let engines_before = engine_rss(pid);
    let ((whole, tail, middle), program_peak, engines_peak) =
        peak_rss_of_program_and_engines(pid, || {
            let whole = vm
                .request(APP, "/big.m4a")
                .as_user(&rita())
                .answer_up_to(26 * MIB)
                .timeout(Duration::from_secs(120))
                .send();
            let tail = vm
                .request(APP, "/big.m4a")
                .as_user(&rita())
                .header("range", "bytes=-1000")
                .send();
            let middle = vm
                .request(APP, "/big.m4a")
                .as_user(&rita())
                .header("range", "bytes=10485760-10485859")
                .send();
            (whole, tail, middle)
        });
    assert_eq!(
        whole.status,
        200,
        "{}",
        whole.describe().chars().take(600).collect::<String>()
    );
    assert_eq!(whole.body().len(), big.bytes.len());
    assert_eq!(
        sha256_hex(whole.body()),
        big.sha256(),
        "the whole file, byte for byte"
    );
    assert_file_headers(&whole, &big, big.bytes.len(), "25 MiB whole");
    assert_eq!(tail.status, 206);
    assert_eq!(
        tail.body(),
        big.bytes.get(big.bytes.len() - 1000..).unwrap_or_default()
    );
    assert_eq!(middle.status, 206);
    assert_eq!(
        middle.body(),
        big.bytes.get(10_485_760..10_485_860).unwrap_or_default()
    );
    let grew = program_peak.saturating_sub(program_before);
    let engines_grew = engines_peak.saturating_sub(engines_before);
    assert!(
        grew < 12 * 1024 * 1024u64 && engines_grew < 12 * 1024 * 1024u64,
        "expected the program's memory (grew {grew} bytes) and the engine processes' ({engines_grew}) not to grow with a file of 25 MiB"
    );

    // A client that reads the head and goes away in the middle of the body.
    for _ in 0..3 {
        let mut stream = TcpStream::connect(vm.address()).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(
            stream,
            "GET /big.m4a HTTP/1.1\r\nHost: {}\r\nx-vm-stand-in-user: rita\r\n\r\n",
            vm.host_of(APP)
        )
        .unwrap();
        let mut got = vec![0u8; 64 * 1024];
        let n = stream.read(&mut got).unwrap();
        assert!(n > 0);
        drop(stream);
    }
    // The program answers the next request, and its memory has not grown.
    let after = ask(&vm, "GET", "/index.html", &[]);
    assert_eq!(after.status, 200, "{}", after.describe());
    let program_after = blackbox::body::try_memory_of(pid, "VmRSS").unwrap_or(0);
    assert!(
        program_after.saturating_sub(program_before) < 24 * 1024 * 1024,
        "expected the program's memory to stay where it was after clients that went away (before {program_before}, after {program_after})"
    );
}

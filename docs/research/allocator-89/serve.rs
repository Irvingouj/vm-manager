// Standalone measurement driver linked only to the existing black-box rig.
use blackbox::storage::{MARKETING, STREAM_PUT, STREAM_READ, Storage};
use blackbox::vm::VmOptions;
use std::process::Command;

fn main() {
    let base = VmOptions::new().memory_cap_mib(768);
    let mmap = base.clone().env("MALLOC_MMAP_THRESHOLD_", "32768");
    let pair = mmap.clone().env("MALLOC_TRIM_THRESHOLD_", "131072");
    let cases = [
        ("default", base.clone()),
        ("mmap", mmap),
        ("pair", pair.clone()),
        ("arenas", pair.env("MALLOC_ARENA_MAX", "4")),
        (
            "jemalloc",
            base.env("LD_PRELOAD", "/usr/lib/libjemalloc.so.2"),
        ),
    ];
    let rounds = std::env::args().nth(1).expect("round order");
    let mut order = cases.iter().collect::<Vec<_>>();
    match rounds.as_str() {
        "forward" => (),
        "reverse" => order.reverse(),
        "both" => order.extend(cases.iter().rev()),
        _ => panic!("expected forward, reverse or both"),
    }
    for (label, options) in order {
        let s = Storage::ready_streams_with(options);
        s.install(
            "strings",
            "host-call-puts.js",
            &[(MARKETING, "storage", "write")],
        );
        let status = Command::new("python3")
            .args(["-I", "-B", "docs/research/allocator-89/client.py", label])
            .arg(s.vm.pid().to_string())
            .arg(s.vm.address().port().to_string())
            .arg(s.vm.host_of(STREAM_PUT))
            .arg(s.vm.host_of(STREAM_READ))
            .arg(s.vm.host_of("strings"))
            .status()
            .expect("start client");
        assert!(status.success(), "{label}: {status}");
    }
}

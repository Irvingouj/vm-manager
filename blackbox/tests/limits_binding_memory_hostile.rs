//! Large names: a single 32 MiB call at a time (about 160 MiB of copies
//! while red), one program under the 768 MiB watchdog.
use blackbox::body::collect;
use blackbox::engine_memory::{
    MIB, around_get, assert_binding_threw, assert_same_process_serves, assert_served,
    start_hostile, warm,
};
use blackbox::memory_cap::{held_by, locked};
use serde_json::Value;

/// One call with a binding's name of 32 MiB, and one with a command
/// of 32 MiB: each throws; the engine process within its bound, and the
/// program's own memory not 32 MiB above what it was (nothing copied to
/// it).
#[test]
fn a_name_of_32_mib_throws_and_nothing_is_copied() {
    let _lock = locked();
    let h = start_hostile(&[]);
    warm(&h);
    let mut failures = Vec::new();
    for query in [
        format!("binding=len:{}&times=1", 32 * MIB),
        format!("binding=VM&command=len:{}&times=1", 32 * MIB),
    ] {
        collect(&mut failures, &query, || {
            let program_before = held_by(h.vm().pid()).unwrap_or(0);
            let (response, held) = around_get(&h, &format!("/binding-name?{query}"));
            let program_after = held_by(h.vm().pid()).unwrap_or(0);
            assert_served(&response, &query);
            let body = response.json();
            println!(
                "{} (program {} -> {} MiB)",
                body,
                program_before / MIB,
                program_after / MIB
            );
            assert_binding_threw(
                body["distinct"].as_array().map_or(&[][..], Vec::as_slice),
                &query,
            );
            held.assert_bounded(&query);
            assert!(
                program_after <= program_before + 32 * MIB,
                "the program's own memory not 32 MiB above what it was: {} -> {} MiB",
                program_before / MIB,
                program_after / MIB
            );
            assert_same_process_serves(&h, held.process);
        });
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

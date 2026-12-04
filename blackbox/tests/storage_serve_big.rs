//! `serve` of a file of 100 MiB leaves the memory of the program and of its
//! engine process where it was (CONTRACT.md, "Storage: Reading part of a
//! file, and reading on a condition"): the whole file, `bytes=0-`, a few
//! MiB in the middle, a seek near the end and a suffix are each answered
//! with the right bytes, while the resident memory (`VmRSS`, sampled every
//! 20 ms from a warm baseline) of the program, and of its engine processes
//! together, rises by at most 40 MiB, less than half the file: a program
//! that holds the file, or a ranged part of it, whole rises by the file's
//! size or more. A range of a few MiB is answered within 5 seconds.
//!
//! Run this file alone (`scripts/test-capped.sh storage_serve_big`), one test
//! in it. Worst case while red: `serve` is not on the handle, so each request
//! is answered `500` at once and nothing is read; once `serve` reads the file
//! whole into the engine's heap (limited to 64 MiB) the engine stops at its
//! limit and answers `500`, and a program that copied it would hold three
//! requests' files one after the other at most (300 MiB), under the scope's
//! 6 GiB.

use std::time::{Duration, Instant};

use blackbox::body::{MIB, memory_of};
use blackbox::people::rita;
use blackbox::storage::{FILE_READERS, MARKETING, SparseCheck, place_sparse, sparse_pattern};
use blackbox::storage_range::{APP, engine_rss, peak_rss_of_program_and_engines, ranged};

const BIG: u64 = 100 * 1024 * 1024;
const BOUND: u64 = 40 * MIB;

#[test]
fn a_file_of_100_mib_is_answered_whole_and_by_ranges_with_memory_that_does_not_grow_with_it() {
    let s = ranged();
    place_sparse(&s.dir(MARKETING).join("media/big.m4a"), BIG);
    let pid = s.vm.pid();
    let ask = |range: Option<&str>| {
        let mut request =
            s.vm.request(APP, "/serve-it?key=media%2Fbig.m4a")
                .as_user(&rita().in_groups(&[FILE_READERS]))
                .answer_up_to(usize::try_from(BIG).unwrap_or(0) + 4096)
                .timeout(Duration::from_secs(60));
        if let Some(range) = range {
            request = request.header("range", range);
        }
        let began = Instant::now();
        let response = request.send();
        (response, began.elapsed())
    };
    // Warm: the route, the engine, the connection.
    let (warm, _) = ask(Some("bytes=0-1"));
    assert_eq!(warm.status, 206, "{}", warm.describe());
    let program_before = memory_of(pid, "VmRSS");
    let engines_before = engine_rss(pid);

    let ((whole, open, middle, near_end, suffix, middle_took), program_peak, engines_peak) =
        peak_rss_of_program_and_engines(pid, || {
            let whole = ask(None).0;
            let open = ask(Some("bytes=0-")).0;
            let (middle, middle_took) = ask(Some("bytes=50000000-54194303"));
            let near_end = ask(Some("bytes=104000000-")).0;
            let suffix = ask(Some("bytes=-3000000")).0;
            (whole, open, middle, near_end, suffix, middle_took)
        });
    let big = usize::try_from(BIG).unwrap_or(0);

    assert_eq!(
        whole.status,
        200,
        "{}",
        whole.describe().chars().take(500).collect::<String>()
    );
    let mut check = SparseCheck::new(BIG);
    check.take(whole.body());
    check.assert_whole("the 100 MiB file answered whole");

    assert_eq!(
        open.status,
        206,
        "{}",
        open.describe().chars().take(500).collect::<String>()
    );
    assert_eq!(
        open.header("content-range"),
        Some(format!("bytes 0-{}/{BIG}", BIG - 1).as_str())
    );
    let mut check = SparseCheck::new(BIG);
    check.take(open.body());
    check.assert_whole("the 100 MiB file answered by bytes=0-");

    assert_eq!(
        middle.status,
        206,
        "{}",
        middle.describe().chars().take(500).collect::<String>()
    );
    assert_eq!(middle.body().len(), 4_194_304, "4 MiB in the middle");
    assert!(
        middle.body().iter().all(|b| *b == 0),
        "the middle of the file is a hole of zeros: bytes 50000000 to 54194303 hold no pattern"
    );
    assert!(
        middle_took < Duration::from_secs(5),
        "expected a range of 4 MiB within 5 s, it took {middle_took:?}"
    );

    // The file holds a patterned block of 64 KiB every 64 MiB: block 1 starts at 64 MiB.
    assert_eq!(
        near_end.status,
        206,
        "{}",
        near_end.describe().chars().take(500).collect::<String>()
    );
    assert_eq!(near_end.body().len(), big - 104_000_000);
    assert!(
        near_end.body().iter().all(|b| *b == 0),
        "past the last patterned block: zeros"
    );

    assert_eq!(
        suffix.status,
        206,
        "{}",
        suffix.describe().chars().take(500).collect::<String>()
    );
    assert_eq!(
        suffix.header("content-range"),
        Some(format!("bytes {}-{}/{BIG}", BIG - 3_000_000, BIG - 1).as_str())
    );
    assert_eq!(suffix.body().len(), 3_000_000);

    // The patterned block at 64 MiB is where a ranged read of it finds it.
    let (block, _) = ask(Some("bytes=67108864-67174399"));
    assert_eq!(
        block.status,
        206,
        "{}",
        block.describe().chars().take(500).collect::<String>()
    );
    assert_eq!(
        block.body(),
        sparse_pattern(1, 65_536).as_slice(),
        "block 1, by its range"
    );

    let program_rose = program_peak.saturating_sub(program_before);
    assert!(
        program_rose <= BOUND,
        "expected the program's resident memory to rise by at most {} MiB serving a file of 100 MiB whole and by ranges, it rose by {} MiB (from {} to {} MiB)",
        BOUND / MIB,
        program_rose / MIB,
        program_before / MIB,
        program_peak / MIB
    );
    assert!(
        engines_peak <= engines_before + BOUND,
        "expected the engine processes' resident memory (together) to rise by at most {} MiB, it went from {} to {} MiB",
        BOUND / MIB,
        engines_before / MIB,
        engines_peak / MIB
    );
}

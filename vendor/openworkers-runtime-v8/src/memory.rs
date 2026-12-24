//! Giving the memory a process freed back to the system (vendor/VENDORED.md,
//! patch 64).
//!
//! glibc's `malloc` gives each thread that allocates an arena of its own and
//! returns freed memory to the system only from the top of an arena's heap:
//! what a request freed in the middle of its engine thread's arena stays the
//! process's, about 80 MiB a thread after a request of 16,000 calls, until
//! something asks for it back. `malloc_trim(0)` asks: it walks every arena,
//! taking each one's lock in turn, and gives back every free page it finds
//! (`madvise(MADV_DONTNEED)`), the middle of the heaps included.

/// What [`give_back_freed_memory`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GaveBack {
    /// Some memory went back to the system.
    Some,
    /// There was nothing to give back.
    Nothing,
    /// The allocator has no such call: not Linux with glibc. Nothing is done.
    NotSupported,
}

/// Gives the memory this process freed back to the system: glibc's
/// `malloc_trim(0)`, the one `unsafe` call of it, here behind a safe
/// function. It blocks while it walks the arenas, and a thread that
/// allocates meanwhile waits for the lock of the arena being walked: call
/// it on a thread that serves no request. On anything that is not Linux with
/// glibc it does nothing and says [`GaveBack::NotSupported`].
pub fn give_back_freed_memory() -> GaveBack {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: `malloc_trim` takes a size and touches only the
        // allocator's own state, under the allocator's own locks.
        let released = unsafe { libc::malloc_trim(0) };
        if released == 0 {
            GaveBack::Nothing
        } else {
            GaveBack::Some
        }
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        GaveBack::NotSupported
    }
}

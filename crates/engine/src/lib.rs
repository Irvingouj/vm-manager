//! What runs inside an Application's engine process (ADR 0024): the
//! vendored runtime's worker threads ([`local`]), the host side of the
//! natives Application code calls ([`host`]) and the glue that names them
//! ([`glue`], `prelude.js`), and the engine process's side of the protocol
//! ([`child`]). It depends on `vibe-protocol` and never on the program.
//!
//! Its one entry is [`run`]: the executable calls it when the program
//! starts it with the engine flag, and says the [`EngineProcessError`] it
//! answers on standard error. [`has_startup_snapshot`] answers `vibe
//! --version`.

mod call_bounds;
mod child;
mod glue;
mod host;
mod load;
mod local;

pub use child::{EngineProcessError, run};
pub use local::has_startup_snapshot;

// The code the program reads as "ended for its memory" is the one the
// runtime's heap bound exits with.
const _: () = assert!(
    vibe_protocol::boundary::OUT_OF_MEMORY_EXIT_CODE
        == openworkers_runtime_v8::security::OUT_OF_MEMORY_EXIT_CODE
);

// The runtime reads a printed line and an error's text out of the engine to
// the bounds the program's records keep (vendor/VENDORED.md, patch 63): the
// same numbers, held here at compile time.
const _: () = assert!(
    vibe_protocol::boundary::PRINTED_BYTES
        == openworkers_runtime_v8::v8_helpers::PRINTED_TEXT_BYTES
);
const _: () = assert!(
    vibe_protocol::boundary::UNCAUGHT_BYTES == openworkers_runtime_v8::v8_helpers::ERROR_TEXT_BYTES
);

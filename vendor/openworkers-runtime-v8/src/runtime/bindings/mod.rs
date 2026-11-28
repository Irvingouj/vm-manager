#[macro_use]
mod macros;

mod async_context;
mod compression;
mod console;
mod durable_object;
mod fetch;
mod native;
mod state;
mod streams;
mod timers;
mod url_pattern;
mod web_api;
mod websocket;

// Re-export state types
pub use state::{FetchState, LogCallback, ResponseStreamState, StreamState, WebSocketEventState};

// Re-export setup functions
pub use async_context::{clear_async_context, setup_async_context_natives};
pub use compression::setup_compression_natives;
pub use console::{log_callback_from_ops, setup_console};
pub use durable_object::{deserialize, setup_durable_object_ids};
pub use fetch::setup_fetch;
pub use native::register_op;
pub use native::seal as seal_native_namespace;
pub use streams::{setup_response_stream_ops, setup_stream_ops};
pub use timers::setup_timers;
pub use url_pattern::setup_url_pattern_natives;
pub use web_api::{
    setup_fetch_helpers, setup_global_aliases, setup_navigator_natives, setup_performance,
    setup_security_restrictions, setup_url_natives,
};
pub(crate) use websocket::outgoing;
pub use websocket::{next_socket_id, setup_websocket};

/// Which of the runtime's natives a context gets.
///
/// The runtime carries natives for several kinds of operation. An embedder
/// that serves only some of them must not leave the others within the reach
/// of Application code: they are not hidden but never put into the context,
/// so nothing the code does brings one back (blackbox/CONTRACT.md, "What
/// Application code can reach").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Natives {
    /// Only the natives whose operation kind the embedding serves: the
    /// console, the timers, the streams, the `__ow` namespace, crypto, text
    /// encoding and compression, and the `invoke` binding. The runtime's own
    /// `fetch`, its KV, storage, database, D1, worker and Durable Object
    /// bindings, and the WebSockets answer operations a host that serves HTTP
    /// events through `invoke` does not; they are never put into the context.
    ///
    /// This is what a caller gets: an embedder that serves every operation kind
    /// asks for [`Natives::All`] by name, so that no call site gets the
    /// natives it does not serve by accident.
    #[default]
    Served,
    /// Every native the runtime has, as upstream. For a host that serves the
    /// KV, storage, database, D1, worker, Durable Object and WebSocket
    /// operations too (and a Durable Object's own context, whose glue uses
    /// them).
    All,
}

impl Natives {
    /// Whether the natives of the kinds this embedding may not serve are put
    /// into the context.
    pub(crate) fn all(self) -> bool {
        matches!(self, Self::All)
    }
}

/// Evaluates the whole shared surface as one script.
///
/// Fourteen separate compiles cost more than one: every context a cold request
/// stands up pays that, and the surface is the same text every time.
pub fn setup_surface(scope: &mut v8::PinScope) {
    use std::sync::LazyLock;

    static SOURCE: LazyLock<String> = LazyLock::new(|| {
        openworkers_wintertc::SURFACE
            .iter()
            .map(|module| module.source)
            .collect::<Vec<_>>()
            .join("\n")
    });

    let code = v8::String::new(scope, &SOURCE).unwrap();
    let script = v8::Script::compile(scope, code, None).unwrap();
    script.run(scope).unwrap();
}

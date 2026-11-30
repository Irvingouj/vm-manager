//! The URL schemes the program speaks, one set (ADR 0036). It lives apart
//! from `origin`, which re-exports it, so that `config` (before `origin` in
//! the module order) reads a scheme by it too.

words! {
    /// The URL schemes this program speaks: `https` or `http`, one set for
    /// the public address (`--public-scheme`), an Application's outbound
    /// call (https only), the OIDC provider and its issuer, the local
    /// Postgres mirror, and the tool's sign-in address, downloads and
    /// redirects. Decided: the sets are and must stay the same two words
    /// (every one of those places refuses a URL of any other scheme), so
    /// there is one type; a place that takes only one of them says so beside
    /// its test (`outbound::target` takes `Https` only).
    #[derive(clap::ValueEnum)]
    Scheme {
        Https => "https",
        Http => "http",
    }
}

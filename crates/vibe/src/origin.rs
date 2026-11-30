//! How a browser reaches the installation, and the rule that refuses a
//! request from another origin (blackbox/CONTRACT.md, "Sign-in and
//! sessions: Starting with OIDC" on `--public-scheme` and `--public-port`,
//! and "Whose request it is").
//!
//! [`Public`] writes the addresses the platform puts into redirects and
//! compares an `Origin` with: `<scheme>://<name>.<domain>[:<port>]`, the
//! port left out when it is the scheme's own. [`from_another_origin`] is
//! the rule, the same whatever the sign-in: an Application's page cannot
//! call another Application as the same User, post a form to it, or show
//! it in a frame.
//!
//! The names under the domain that are the platform's own are here too
//! ([`RESERVED_NAMES`]): the one place that says them.

use hyper::header::{HeaderName, ORIGIN};
use hyper::{HeaderMap, Method};

/// The port of `https:` when none is given: the one a browser leaves out of
/// an `https` address.
pub const HTTPS_PORT: u16 = 443;

/// The name under the domain where the platform's API is.
pub const API_NAME: &str = "api";

/// The name of the sign-in address under the domain.
pub const AUTH_NAME: &str = "auth";

/// The name under the domain where the Dashboard is.
pub const DASHBOARD_NAME: &str = "dashboard";

/// Names that are the platform's own and can never be an Application's:
/// its three addresses, and three kept for what may come.
pub const RESERVED_NAMES: [&str; 6] = [API_NAME, AUTH_NAME, DASHBOARD_NAME, "git", "admin", "www"];

/// Where a request arrived, read once from its `Host` by the service that
/// routes it (crate::hosts) and left in the request's extensions for the
/// pages: the host's name in lower case without its port, the platform's own
/// or an Application's name under the domain when it names one, and the
/// port it wrote.
#[derive(Clone, Debug)]
pub struct Reached {
    pub host: String,
    pub name: Option<String>,
    pub port: Option<u16>,
}

/// [`RESERVED_NAMES`] as text, in their order, as a refusal says them:
/// `api, auth, dashboard, git, admin, www`.
pub fn reserved_names_text() -> String {
    RESERVED_NAMES.join(", ")
}

words! {
    /// The URL schemes this program speaks: `https` or `http`, one set for
    /// the public address (`--public-scheme`), an Application's outbound
    /// call (https only), the OIDC provider and its issuer, and the tool's
    /// downloads and redirects. Decided: the sets are and must stay the
    /// same two words (every one of those places refuses a URL of any other
    /// scheme), so there is one type; a place that takes only one of them
    /// says so beside its test (`outbound::target` takes `Https` only).
    #[derive(clap::ValueEnum)]
    Scheme {
        Https => "https",
        Http => "http",
    }
}

impl Scheme {
    /// The port a browser leaves out of an address of this scheme.
    fn default_port(self) -> u16 {
        match self {
            Self::Https => HTTPS_PORT,
            Self::Http => 80,
        }
    }
}

/// Where the port of the addresses comes from.
#[derive(Clone, Copy, Debug)]
enum Port {
    /// The installation's: `--public-port`, or what it stands for.
    Fixed(u16),
    /// The one the request's `Host` names (the local run's, whose own
    /// front has checked the `Host` already).
    OfTheHost,
}

/// How a browser reaches the installation.
#[derive(Clone, Copy, Debug)]
pub struct Public {
    scheme: Scheme,
    port: Port,
}

impl Public {
    /// `vibe serve`'s: the scheme, and the port (`--public-port`, else the
    /// listening port with `http`, else `443`).
    pub fn new(scheme: Scheme, port: u16) -> Self {
        Self {
            scheme,
            port: Port::Fixed(port),
        }
    }

    /// The local run's: `http`, at the port the browser used.
    pub fn local() -> Self {
        Self {
            scheme: Scheme::Http,
            port: Port::OfTheHost,
        }
    }

    pub fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// Whether cookies are `Secure` and `__Host-` prefixed.
    pub fn secure(&self) -> bool {
        self.scheme == Scheme::Https
    }

    /// `<scheme>://<host>[:<port>]`: the origin of the name `host` (an
    /// Application's `<name>.<domain>`, or `auth.<domain>`), for a request
    /// whose `Host` named `host_port` as its port.
    ///
    /// Written by hand and not through `url::Url` (AGENTS.md, rule 13, with
    /// the evidence in the test `url_writes_the_same_origin_for_a_lower_case_name`):
    /// the host is a name of the program's (a validated label under the
    /// installation's domain, in lower case as `ingress::host_name` makes it)
    /// and the scheme and the port are typed, so no operator text is in it;
    /// `Url` would write another origin for a name with a capital letter and
    /// would turn a host it refuses into no origin at all, and this answers
    /// a `String` the caller compares with an `Origin` header.
    pub fn origin(&self, host: &str, host_port: Option<u16>) -> String {
        let port = match self.port {
            Port::Fixed(port) => Some(port),
            Port::OfTheHost => host_port,
        };
        let scheme = self.scheme.word();
        match port.filter(|p| *p != self.scheme.default_port()) {
            Some(port) => format!("{scheme}://{host}:{port}"),
            None => format!("{scheme}://{host}"),
        }
    }
}

/// The one value of a header, as text; `None` when absent. A header given
/// more than once reads as a value nothing equals.
fn one<'h>(headers: &'h HeaderMap, name: &HeaderName) -> Option<&'h str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return Some("\u{0}given more than once");
    }
    Some(first.to_str().unwrap_or("\u{0}not text"))
}

const SEC_FETCH_SITE: &str = "sec-fetch-site";
const SEC_FETCH_MODE: &str = "sec-fetch-mode";
const SEC_FETCH_DEST: &str = "sec-fetch-dest";

/// Whether the request comes from another origin than `own` and is
/// refused (blackbox/CONTRACT.md, "Whose request it is"):
///
/// - a method other than `GET`, `HEAD` and `OPTIONS`: with an `Origin`, it
///   decides; without one, a `Sec-Fetch-Site` other than `same-origin` or
///   `none`;
/// - a `GET` or `HEAD`: an `Origin` that is not `own`, or a `Sec-Fetch-Site`
///   of `cross-site` or `same-site` unless it is a navigation of the whole
///   page (`Sec-Fetch-Mode: navigate`, `Sec-Fetch-Dest: document`, no
///   `Origin`);
/// - an `OPTIONS`: an `Origin` that is not `own`.
///
/// **An `Origin` of `null` together with `Sec-Fetch-Site: same-origin` is
/// `own`**, in all three: it is what a browser sends with a form posted
/// from a page of this very origin whose referrer policy is `no-referrer`.
/// So in the `GET` and `HEAD` branch it is taken as any request of the
/// own origin is (`same-origin` is no other site; the navigation exception,
/// which asks for no `Origin`, is not needed for it). `null` with any other
/// `Sec-Fetch-Site`, or with none, stays another origin. `Sec-Fetch-Site`
/// can be trusted for this, and only for this: a browser sets it itself (no
/// page can), and says `same-origin` only when the page that made the
/// request, and every redirect on the way, is of this very origin; a page
/// with no origin (a sandboxed frame, a `data:` address) is `cross-site`.
/// It tells nothing of a request that is no browser's, which may say
/// anything, and such a request has no session of a browser to borrow.
///
/// A request with neither header is no browser's, and is taken.
pub fn from_another_origin(method: &Method, headers: &HeaderMap, own: &str) -> bool {
    let origin = one(headers, &ORIGIN);
    let site = one(headers, &HeaderName::from_static(SEC_FETCH_SITE));
    let is = |value: Option<&str>, wanted: &str| {
        value.is_some_and(|v| v.trim().eq_ignore_ascii_case(wanted))
    };
    let null_of_own = is(origin, "null") && is(site, "same-origin");
    let foreign = !null_of_own && origin.is_some_and(|o| !o.trim().eq_ignore_ascii_case(own));
    if *method == Method::OPTIONS {
        return foreign;
    }
    if *method == Method::GET || *method == Method::HEAD {
        if foreign {
            return true;
        }
        let other_site = is(site, "cross-site") || is(site, "same-site");
        if !other_site {
            return false;
        }
        let navigation = origin.is_none()
            && is(
                one(headers, &HeaderName::from_static(SEC_FETCH_MODE)),
                "navigate",
            )
            && is(
                one(headers, &HeaderName::from_static(SEC_FETCH_DEST)),
                "document",
            );
        return !navigation;
    }
    if origin.is_some() {
        return foreign;
    }
    match site {
        Some(_) => !(is(site, "same-origin") || is(site, "none")),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    /// The one set of URL schemes is these two words, in this order.
    #[test]
    fn the_schemes_the_program_speaks_are_https_and_http() {
        let words: Vec<&str> = super::Scheme::ALL.iter().map(|s| s.word()).collect();
        assert_eq!(words, ["https", "http"]);
    }

    use super::*;

    #[test]
    fn url_writes_the_same_origin_for_a_lower_case_name() {
        let by_url = |scheme: &str, host: &str, port: Option<u16>| {
            let mut text = format!("{scheme}://{host}");
            if let Some(port) = port {
                text.push_str(&format!(":{port}"));
            }
            url::Url::parse(&text)
                .unwrap()
                .origin()
                .ascii_serialization()
        };
        for (public, host, port) in [
            (Public::new(Scheme::Https, 443), "app.example.test", None),
            (Public::new(Scheme::Https, 8443), "app.example.test", None),
            (Public::new(Scheme::Http, 80), "auth.example.test", None),
            (Public::new(Scheme::Http, 8080), "a-b.example.test", None),
            (Public::local(), "app.localhost", Some(3000)),
            (Public::local(), "app.localhost", Some(80)),
            (Public::local(), "app.localhost", None),
        ] {
            let ours = public.origin(host, port);
            let scheme = public.scheme().word();
            let shown = match public.port {
                Port::Fixed(fixed) => Some(fixed),
                Port::OfTheHost => port,
            };
            assert_eq!(ours, by_url(scheme, host, shown), "{ours}");
        }
        // Where `Url` differs: a capital letter is written in lower case,
        // and a host that is no host is no origin.
        assert_eq!(
            Public::new(Scheme::Https, 443).origin("App.Example.Test", None),
            "https://App.Example.Test"
        );
        assert_eq!(
            by_url("https", "App.Example.Test", None),
            "https://app.example.test"
        );
        assert!(url::Url::parse("https://a b.example").is_err());
    }

    #[test]
    fn the_reserved_names_are_said_in_their_order() {
        assert_eq!(
            reserved_names_text(),
            "api, auth, dashboard, git, admin, www"
        );
    }
}

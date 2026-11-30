//! The platform's cookies (blackbox/CONTRACT.md, "Sign-in and sessions: The
//! cookies"): their names, finding one in a request, taking them out of the
//! `Cookie` header before a request reaches Application code, and dropping
//! a `Set-Cookie` of an Application's that names one of them or has a
//! `Domain` attribute.
//!
//! Names are matched exactly, letter case included. What is taken out and
//! what is dropped is the same whatever the sign-in, so that Application
//! code never sees nor sets them.

use std::time::Duration;

use hyper::HeaderMap;
use hyper::header::{COOKIE, HeaderValue};

use crate::origin::Scheme;

/// The session cookie over `http`.
pub const SESSION: &str = "vm-session";
/// The session cookie over `https`.
pub const SESSION_SECURE: &str = "__Host-vm-session";
/// The cookie of a sign-in under way over `http`.
pub const SIGN_IN: &str = "vm-sign-in";
/// The cookie of a sign-in under way over `https`.
pub const SIGN_IN_SECURE: &str = "__Host-vm-sign-in";

/// Every name of the platform's, which Application code never sees nor sets.
pub const PLATFORM_NAMES: [&str; 4] = [SESSION, SESSION_SECURE, SIGN_IN, SIGN_IN_SECURE];

/// The session cookie's name over `scheme`.
pub fn session_name(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Https => SESSION_SECURE,
        Scheme::Http => SESSION,
    }
}

/// The sign-in cookie's name over `scheme`.
pub fn sign_in_name(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Https => SIGN_IN_SECURE,
        Scheme::Http => SIGN_IN,
    }
}

/// One `name=value` pair of a `Cookie` header.
struct Crumb<'a> {
    name: &'a [u8],
    value: &'a [u8],
}

/// The name and the value of one `name=value` pair of a `Cookie` header,
/// spaces around each trimmed; a pair without `=` is a nameless cookie.
fn pair(part: &[u8]) -> Crumb<'_> {
    let part = part.trim_ascii();
    match part.iter().position(|b| *b == b'=') {
        Some(at) => {
            let (name, value) = part.split_at(at);
            Crumb {
                name: name.trim_ascii(),
                value: value.get(1..).unwrap_or_default().trim_ascii(),
            }
        }
        None => Crumb {
            name: &[],
            value: part,
        },
    }
}

/// The value of the first cookie named exactly `name` in the request's
/// `Cookie` headers, when it is text.
pub fn find<'h>(headers: &'h HeaderMap, name: &str) -> Option<&'h str> {
    headers
        .get_all(COOKIE)
        .iter()
        .flat_map(|value| value.as_bytes().split(|b| *b == b';'))
        .map(pair)
        .find(|crumb| crumb.name == name.as_bytes())
        .and_then(|crumb| std::str::from_utf8(crumb.value).ok())
}

fn is_platform(name: &[u8]) -> bool {
    PLATFORM_NAMES.iter().any(|n| n.as_bytes() == name)
}

/// Takes the platform's cookies out of the `Cookie` header; the others stay
/// byte for byte, in their order, joined by `; `. A header left empty is
/// left out. Nothing changes when there is none of the platform's.
pub fn remove_platform_cookies(headers: &mut HeaderMap) {
    let holds = headers.get_all(COOKIE).iter().any(|value| {
        value
            .as_bytes()
            .split(|b| *b == b';')
            .any(|part| is_platform(pair(part).name))
    });
    if !holds {
        return;
    }
    // Rebuilt only when there is one to take out: the other pairs, copied
    // once into one header.
    let mut kept: Vec<u8> = Vec::new();
    for value in headers.get_all(COOKIE) {
        for part in value.as_bytes().split(|b| *b == b';') {
            let trimmed = part.trim_ascii();
            if trimmed.is_empty() || is_platform(pair(part).name) {
                continue;
            }
            if !kept.is_empty() {
                kept.extend_from_slice(b"; ");
            }
            kept.extend_from_slice(trimmed);
        }
    }
    headers.remove(COOKIE);
    if kept.is_empty() {
        return;
    }
    if let Ok(value) = HeaderValue::from_bytes(&kept) {
        headers.insert(COOKIE, value);
    }
}

words! {
    /// Why a `Set-Cookie` of an Application's is dropped.
    Dropped {
        /// It names one of the platform's cookies.
        PlatformName => "platform-name",
        /// It has a `Domain` attribute: it would be sent to the other
        /// Applications.
        Domain => "domain",
    }
}

/// Whether an Application's `Set-Cookie` value is dropped, and why. A
/// nameless cookie (no `=` before the first `;`, or an empty name) is sent
/// back by browsers as its bare value, so it is read as the pair its value
/// would make.
pub fn judge_set_cookie(value: &[u8]) -> Option<Dropped> {
    let mut parts = value.split(|b| *b == b';');
    let first = parts.next().unwrap_or_default();
    let Crumb { name, value: rest } = pair(first);
    let named = if name.is_empty() {
        pair(rest).name
    } else {
        name
    };
    if is_platform(named) {
        return Some(Dropped::PlatformName);
    }
    let domain = parts.any(|attribute| {
        let name = pair(attribute).name;
        let name = if name.is_empty() {
            attribute.trim_ascii()
        } else {
            name
        };
        name.eq_ignore_ascii_case(b"domain")
    });
    domain.then_some(Dropped::Domain)
}

/// A `Set-Cookie` value of the platform's: `HttpOnly; SameSite=Lax; Path=/`,
/// no `Domain`, `Secure` over [`Scheme::Https`], living `max_age`, in whole
/// seconds (zero clears it).
pub fn set_cookie(
    name: &str,
    value: &str,
    max_age: Duration,
    scheme: Scheme,
) -> Option<HeaderValue> {
    let secure = match scheme {
        Scheme::Https => "; Secure",
        Scheme::Http => "",
    };
    let text = format!(
        "{name}={value}; Max-Age={}; Path=/; HttpOnly; SameSite=Lax{secure}",
        max_age.as_secs()
    );
    let mut header = HeaderValue::from_str(&text).ok()?;
    header.set_sensitive(true);
    Some(header)
}

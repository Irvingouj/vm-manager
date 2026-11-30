//! What the API's routes ([`crate::api`]) and the pages' ([`crate::page_routes`])
//! are built of, written once (ADR 0030): the methods a route takes
//! ([`Taking`]), what a route answers for the others, the `Allow` that says
//! them, the registration of a path in a [`Router`] ([`register`]), and the
//! one rule for a path with an empty segment.
//!
//! **A surface supplies only what differs:** whether `HEAD` is the `GET`
//! route's too ([`Head`]: the pages answer it as `GET` without the body, the
//! API refuses it), its refusals' form (the handler it gives
//! [`Taking::refuse_others`]), and what gates a request (the API's gate is a
//! layer of each route, with a level a method; a page's is one layer outside
//! its router, `page_routes::gated`).
//!
//! **An empty segment** (`/v1/applications//disable`, `/applications/`, where
//! the pattern has `{name}`) is a path the route stands for with that
//! capture empty: [`register`] registers each such form beside the route
//! itself, carrying [`Emptied`], and [`segment`] reads a capture as sent, the
//! empty one included, on every surface. What each surface answers for an
//! empty name is its route's (the API: the lookup's `404`, after who may; a
//! page: its `404` page), and a path with an empty segment where the pattern
//! has no capture (`//`, a trailing `/` after a static segment) is no route
//! of either, and is the surface's own fallback.

use std::sync::Arc;

use axum::extract::MatchedPath;
use axum::handler::Handler;
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method};
use axum::routing::{MethodFilter, MethodRouter};
use axum::{Extension, Router};

/// A segment of the path the route's pattern has `{capture}` for, written
/// empty: a route that stands for the path with that segment empty. `pattern`
/// is the route's own, whose positions the segments are read at.
#[derive(Clone)]
pub(crate) struct Emptied {
    pub(crate) pattern: Arc<str>,
    pub(crate) captures: Arc<[String]>,
}

/// A segment of the path as it was sent: the part of the path where the
/// route's pattern has `{capture}`, nothing decoded. On a route that stands
/// for the path with a segment empty ([`Emptied`]) that segment is `""`, and
/// the positions are those of the pattern it stands for. `None` when the
/// route has no such capture.
pub(crate) fn segment<'p>(parts: &'p Parts, capture: &str) -> Option<&'p str> {
    let twin = parts.extensions.get::<Emptied>();
    if let Some(twin) = twin
        && twin.captures.iter().any(|empty| empty == capture)
    {
        return Some("");
    }
    let pattern = match twin {
        Some(twin) => twin.pattern.as_ref(),
        None => parts.extensions.get::<MatchedPath>()?.as_str(),
    };
    let at = pattern.split('/').position(|written| {
        written
            .strip_prefix('{')
            .and_then(|rest| rest.strip_suffix('}'))
            == Some(capture)
    })?;
    parts.uri.path().split('/').nth(at)
}

/// Registers `route` at `pattern`, and at every form of it with some of its
/// captures empty ([`Emptied`]): the router would otherwise call a path such
/// as `/v1/applications//disable` a path the surface has not, where the
/// contract answers it as it answers a name nobody has (and who may comes
/// first, as everywhere).
pub(crate) fn register<S: Clone + Send + Sync + 'static>(
    router: Router<S>,
    pattern: &'static str,
    route: &MethodRouter<S>,
) -> Router<S> {
    let original: Arc<str> = Arc::from(pattern);
    let mut router = router.route(pattern, route.clone());
    // A pattern with more captures than a path of ours has is a mistake of
    // the program's own, found by its unit test, not at a request: it is
    // registered as it stands, with no twin.
    for (twin, empty) in twins(pattern).unwrap_or_default() {
        let emptied = Emptied {
            pattern: Arc::clone(&original),
            captures: Arc::from(empty),
        };
        router = router.route(&twin, route.clone().layer(Extension(emptied)));
    }
    router
}

/// A pattern has more captures than [`MAX_CAPTURES`]: each would double the
/// forms registered.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("a pattern has more than {MAX_CAPTURES} captures")]
pub(crate) struct TooManyCaptures;

/// The most captures a pattern has: its forms with some of them empty are
/// `2^n - 1`.
pub(crate) const MAX_CAPTURES: usize = 6;

/// Each form of `pattern` with some of its captures empty, with the names of
/// the captures it empties.
fn twins(pattern: &str) -> Result<Vec<(String, Vec<String>)>, TooManyCaptures> {
    let captures: Vec<&str> = pattern
        .split('/')
        .filter_map(|segment| segment.strip_prefix('{')?.strip_suffix('}'))
        .collect();
    if captures.len() > MAX_CAPTURES {
        return Err(TooManyCaptures);
    }
    // At most `MAX_CAPTURES`, so the shift cannot overflow; checked all the same.
    let forms = 1u32
        .checked_shl(u32::try_from(captures.len()).map_err(|_| TooManyCaptures)?)
        .ok_or(TooManyCaptures)?;
    let mut made = Vec::new();
    for mask in 1u32..forms {
        let mut empty = Vec::new();
        let mut twin = pattern.to_owned();
        for (at, capture) in captures.iter().enumerate() {
            if mask & (1 << at) != 0 {
                twin = twin.replace(&format!("{{{capture}}}"), "");
                empty.push((*capture).to_owned());
            }
        }
        made.push((twin, empty));
    }
    Ok(made)
}

/// The `Allow` header for `methods`, in the order given: the one writer.
pub(crate) fn allow_header(methods: &[Method]) -> HeaderValue {
    let listed: Vec<&str> = methods.iter().map(Method::as_str).collect();
    // Methods are tokens and the list joins them with `, `: always a value.
    HeaderValue::from_str(&listed.join(", ")).unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// How a surface answers `HEAD` where a route takes none of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Head {
    /// As `GET`, without the body (axum's own, and the pages').
    WithGet,
    /// As any method the route does not take: refused (the API's).
    Refused,
}

/// What a route does about the methods it does not take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Others {
    /// Nothing was said yet.
    Open,
    /// [`Taking::refuse_others`] was given.
    Refused,
}

/// A route under construction: the methods it takes and what answers each,
/// and the refusal of every other. The methods are the few a route names
/// (never more than the nine HTTP has), so the list is bounded by the code.
pub(crate) struct Taking<S> {
    router: MethodRouter<S>,
    methods: Vec<Method>,
    head: Head,
    others: Others,
}

impl<S: Clone + Send + Sync + 'static> Taking<S> {
    /// A route that takes no method yet.
    pub(crate) fn new(head: Head) -> Self {
        Self {
            router: MethodRouter::new(),
            methods: Vec::new(),
            head,
            others: Others::Open,
        }
    }

    /// `handler` answers the methods of `filter`, which are `methods`.
    pub(crate) fn take<T: 'static>(
        mut self,
        filter: MethodFilter,
        methods: &[Method],
        handler: impl Handler<T, S>,
    ) -> Self {
        self.router = self.router.on(filter, handler);
        self.methods.extend_from_slice(methods);
        self
    }

    /// The methods the route takes, in the order it took them.
    pub(crate) fn methods(&self) -> &[Method] {
        &self.methods
    }

    /// Whether [`Taking::refuse_others`] was given.
    pub(crate) fn refuses_others(&self) -> bool {
        self.others == Others::Refused
    }

    /// Every method the route does not take is answered by `handler`; where
    /// the surface's [`Head`] is `Refused`, `HEAD` is one of them (axum would
    /// answer it with the `GET` handler when none is given for it).
    pub(crate) fn refuse_others<T: 'static>(mut self, handler: impl Handler<T, S>) -> Self {
        if self.head == Head::Refused {
            self.router = self.router.on(MethodFilter::HEAD, handler.clone());
        }
        self.router = self.router.fallback(handler);
        self.others = Others::Refused;
        self
    }

    /// The route as a method router, for a layer or a [`register`].
    pub(crate) fn into_router(self) -> MethodRouter<S> {
        self.router
    }
}

/// A router that takes a route at a pattern with the forms of it that have an
/// empty capture ([`register`]): what a surface calls where it would call
/// `route`.
pub(crate) trait Routed<S>: Sized {
    fn routed(self, pattern: &'static str, route: MethodRouter<S>) -> Self;
}

impl<S: Clone + Send + Sync + 'static> Routed<S> for Router<S> {
    fn routed(self, pattern: &'static str, route: MethodRouter<S>) -> Self {
        register(self, pattern, &route)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_has_the_forms_of_its_captures_emptied() {
        let made = twins("/a/{x}/b/{y}").expect("two captures");
        assert_eq!(made.len(), 3);
        assert!(made.iter().any(|(twin, _)| twin == "/a//b/"));
        assert_eq!(twins("/a/b").expect("none"), Vec::new());
    }

    #[test]
    fn a_pattern_with_too_many_captures_is_refused_and_one_at_the_bound_is_not() {
        let at = "/{a}/{b}/{c}/{d}/{e}/{f}";
        assert_eq!(
            twins(at).expect("at the bound").len(),
            (1 << MAX_CAPTURES) - 1
        );
        assert_eq!(twins("/{a}/{b}/{c}/{d}/{e}/{f}/{g}"), Err(TooManyCaptures));
        let many = format!("/{}", vec!["{x}"; 40].join("/"));
        assert_eq!(twins(&many), Err(TooManyCaptures));
    }

    #[test]
    fn no_pattern_of_the_program_has_more_captures_than_the_bound() {
        for source in [
            include_str!("api/mod.rs"),
            include_str!("dashboard/routes.rs"),
            include_str!("oidc/routes.rs"),
        ] {
            for literal in source.split('"').skip(1).step_by(2) {
                if literal.starts_with('/') {
                    assert!(twins(literal).is_ok(), "{literal}");
                }
            }
        }
    }
}

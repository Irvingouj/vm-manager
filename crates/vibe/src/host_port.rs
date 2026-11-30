//! `host[:port]` split in two, the one splitter of the program
//! (AGENTS.md, rule 21; docs/adr/0033): an entry of the outbound list, a
//! Postgres address's authority, a `Host` header.
//!
//! The rule is the one URLs have: a host that starts with `[` is an IPv6
//! address and ends at the next `]`, and only a `:` after that starts the
//! port; any other host ends at the last `:`. Splitting at the last colon
//! of `[::1]` would cut the address; that is the mistake this module is
//! for.
//!
//! This only splits. What a host may be (a name, an address, a wildcard),
//! what a port may be (digits, 1 to 65535, or none) and what is said when it
//! is not are the caller's: the callers differ in them on purpose. Neither
//! `http::uri::Authority` nor `SocketAddr` is used because neither refuses
//! what these callers refuse (`Authority` takes `a:b` as the host `a` and no
//! port, `[::1]x` as `[::1]`, a `+1` port and a user before an `@`;
//! `SocketAddr` takes no name), so each caller would check it again by hand
//! on top of them (checked by running them, 2026-11-29).

/// Why `host[:port]` is not one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SplitProblem<'a> {
    /// It starts with `[` and has no `]`.
    #[error("an address in brackets has no closing bracket")]
    NoClosingBracket,
    /// Something but a `:` and a port follows the `]`; `host` is what was in
    /// the brackets, for a caller that judges it first.
    #[error("what follows the bracket is not a port")]
    AfterBracket { host: &'a str },
}

/// `host[:port]` taken apart; neither part is checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostPort<'a> {
    /// Without its brackets when it had them.
    pub host: &'a str,
    /// Whether the host was in brackets (an IPv6 address).
    pub bracketed: bool,
    /// The text after the `:`, as it is (it may be empty or not a number).
    pub port: Option<&'a str>,
}

/// `text` as a host and a port, by the rule of the module.
pub fn split(text: &str) -> Result<HostPort<'_>, SplitProblem<'_>> {
    if let Some(inside) = text.strip_prefix('[') {
        let (host, after) = inside
            .split_once(']')
            .ok_or(SplitProblem::NoClosingBracket)?;
        let port = match after {
            "" => None,
            _ => Some(
                after
                    .strip_prefix(':')
                    .ok_or(SplitProblem::AfterBracket { host })?,
            ),
        };
        return Ok(HostPort {
            host,
            bracketed: true,
            port,
        });
    }
    Ok(match text.rsplit_once(':') {
        Some((host, port)) => HostPort {
            host,
            bracketed: false,
            port: Some(port),
        },
        None => HostPort {
            host: text,
            bracketed: false,
            port: None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(text: &str) -> Result<(String, bool, Option<String>), SplitProblem<'_>> {
        split(text).map(|s| (s.host.to_owned(), s.bracketed, s.port.map(str::to_owned)))
    }

    #[test]
    fn a_host_and_its_port_are_split_at_the_last_colon() {
        assert_eq!(of("db.example"), Ok(("db.example".into(), false, None)));
        assert_eq!(
            of("db.example:6543"),
            Ok(("db.example".into(), false, Some("6543".into())))
        );
        assert_eq!(of("a:"), Ok(("a".into(), false, Some(String::new()))));
        assert_eq!(of(":80"), Ok((String::new(), false, Some("80".into()))));
        assert_eq!(of("a:b:c"), Ok(("a:b".into(), false, Some("c".into()))));
        assert_eq!(of(""), Ok((String::new(), false, None)));
    }

    #[test]
    fn an_address_in_brackets_is_whole_and_only_a_colon_after_it_starts_a_port() {
        assert_eq!(of("[::1]"), Ok(("::1".into(), true, None)));
        assert_eq!(of("[::1]:7"), Ok(("::1".into(), true, Some("7".into()))));
        assert_eq!(of("[::1]:"), Ok(("::1".into(), true, Some(String::new()))));
        assert_eq!(
            of("[2001:db8::7]:8443"),
            Ok(("2001:db8::7".into(), true, Some("8443".into())))
        );
        assert_eq!(of("[::1"), Err(SplitProblem::NoClosingBracket));
        assert_eq!(
            of("[::1]x"),
            Err(SplitProblem::AfterBracket { host: "::1" })
        );
        assert_eq!(
            of("[::1]]"),
            Err(SplitProblem::AfterBracket { host: "::1" })
        );
    }

    #[test]
    fn an_address_without_brackets_is_cut_at_its_last_colon_for_the_caller_to_refuse() {
        // The split does not know an address when it sees one: the caller
        // that takes addresses asks for the brackets.
        assert_eq!(of("::1"), Ok((":".into(), false, Some("1".into()))));
    }
}

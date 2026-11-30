//! The settings of the OIDC connection (blackbox/CONTRACT.md, "Connecting
//! OIDC"; crate::oidc::connection), checked.

use std::net::IpAddr;

use url::{Host, Url};

use crate::credentials::secret::ClientSecret;
use crate::origin::Scheme;

/// The scopes asked for when the connection names none.
pub const DEFAULT_SCOPES: &str = "openid profile email offline_access";

/// The claim the Groups are read from when the connection names none.
pub const DEFAULT_GROUPS_CLAIM: &str = "groups";

/// The platform's registration at the identity provider.
pub struct Settings {
    /// As given: what `iss` and the configuration's `issuer` must equal.
    pub issuer: String,
    pub client_id: String,
    pub client_secret: ClientSecret,
    pub groups_claim: String,
    /// `openid` first, then the others given, each once.
    pub scopes: Vec<String>,
}

impl Settings {
    /// The scopes as the authorization request sends them.
    pub fn scope(&self) -> String {
        self.scopes.join(" ")
    }

    /// The address of the provider's configuration.
    pub fn configuration_address(&self) -> Option<Url> {
        let base = self.issuer.trim_end_matches('/');
        Url::parse(&format!("{base}/.well-known/openid-configuration")).ok()
    }

    /// Whether the issuer is a loopback `http` one, whose endpoints may be
    /// `http` too.
    pub fn plain_http_allowed(&self) -> bool {
        Url::parse(&self.issuer).is_ok_and(|u| u.scheme() == Scheme::Http.word())
    }
}

/// The scopes asked for: `openid` always, then the given ones in order,
/// each once.
pub fn scopes(given: Option<&str>) -> Vec<String> {
    let mut scopes = vec!["openid".to_owned()];
    for scope in given.unwrap_or(DEFAULT_SCOPES).split_ascii_whitespace() {
        if !scopes.iter().any(|s| s == scope) {
            scopes.push(scope.to_owned());
        }
    }
    scopes
}

/// Why an issuer is not one the program takes: the words that complete
/// "the issuer cannot be used (...)".
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IssuerProblem {
    #[error("it is not a URL")]
    NotAUrl,
    #[error("it holds a user or a password")]
    UserOrPassword,
    #[error("it has a query or a fragment")]
    QueryOrFragment,
    #[error("it names no host")]
    NoHost,
    #[error(
        "http:// is taken only for a loopback host (127.0.0.1, [::1], localhost); use https://"
    )]
    HttpNotLoopback,
    #[error("it is neither https:// nor http:// on a loopback host")]
    OtherScheme,
}

/// Whether `issuer` is an issuer the program takes: `https://<host>...`, or
/// `http://` on a loopback host (`127.0.0.1`, `[::1]`, `localhost`); no
/// user, no query, no fragment. The reason when it is not.
pub fn check_issuer(issuer: &str) -> Result<(), IssuerProblem> {
    let url = Url::parse(issuer).map_err(|_| IssuerProblem::NotAUrl)?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(IssuerProblem::UserOrPassword);
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(IssuerProblem::QueryOrFragment);
    }
    let host = url.host().ok_or(IssuerProblem::NoHost)?;
    if matches!(&host, Host::Domain(d) if d.is_empty()) {
        return Err(IssuerProblem::NoHost);
    }
    match Scheme::of(url.scheme()) {
        Some(Scheme::Https) => Ok(()),
        Some(Scheme::Http) => {
            let loopback = match host {
                Host::Domain(name) => name.eq_ignore_ascii_case("localhost"),
                Host::Ipv4(ip) => ip == std::net::Ipv4Addr::LOCALHOST,
                Host::Ipv6(ip) => IpAddr::V6(ip) == IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
            };
            if loopback {
                Ok(())
            } else {
                Err(IssuerProblem::HttpNotLoopback)
            }
        }
        None => Err(IssuerProblem::OtherScheme),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The sentences are the literals of the code before `IssuerProblem`
    // existed.
    #[test]
    fn each_sentence_is_the_old_one() {
        let cases = [
            ("not a url", "it is not a URL"),
            (
                "https://user:pw@idp.example",
                "it holds a user or a password",
            ),
            ("https://idp.example/?a=1", "it has a query or a fragment"),
            ("https://idp.example/#x", "it has a query or a fragment"),
            ("https://", "it is not a URL"),
            ("file:///x", "it names no host"),
            (
                "http://idp.example",
                "http:// is taken only for a loopback host (127.0.0.1, [::1], localhost); use https://",
            ),
            (
                "ftp://idp.example",
                "it is neither https:// nor http:// on a loopback host",
            ),
        ];
        for (issuer, sentence) in cases {
            let said = check_issuer(issuer).err().map(|e| e.to_string());
            assert_eq!(said.as_deref(), Some(sentence), "{issuer}");
        }
        assert!(check_issuer("https://idp.example").is_ok());
        assert!(check_issuer("http://localhost:8080").is_ok());
    }
}

//! `VIBE_DATABASE_URL`: where the platform database is, and as whom to log
//! in. It holds a password, so it is a type that does not print it: its
//! `Debug` hides the password (it is a [`Password`]), and no error made while reading it repeats
//! what was given.

use std::time::Duration;

use crate::hidden::HiddenText;
use crate::host_port::{self, HostPort, SplitProblem};
use crate::percent::Refused;

/// The environment variable that names the platform database.
pub const VARIABLE: &str = crate::config::Variable::DatabaseUrl.name();

/// The form `VIBE_DATABASE_URL` takes, for messages.
pub const FORM: &str = "postgres://<role>:<password>@<host>:<port>/<platform database>";

/// What is wrong with an address, in words of its own: never any part of the
/// text read, which may hold the password. `part` is the name of a part of
/// the address (a constant of this file), never its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AddressProblem {
    #[error("it does not start with postgres://")]
    NotPostgres,
    #[error("it names no database: add /<platform database> after the host")]
    NoDatabase,
    #[error("it has parameters after the database name, which the program does not read")]
    Parameters,
    #[error("it names no role: add <role>:<password>@ before the host")]
    NoRole,
    #[error("its IPv6 host has no closing ]")]
    NoClosingBracket,
    #[error("something other than :<port> follows its IPv6 host")]
    AfterIpv6Host,
    #[error("it names no host")]
    NoHost,
    #[error("its host is not a host name or address")]
    BadHost,
    #[error("its port is not a number from 1 to 65535")]
    BadPort,
    #[error("{part} holds a % that is not followed by two hex digits")]
    BadPercent { part: &'static str },
    #[error("{part} is not UTF-8 once decoded")]
    NotUtf8 { part: &'static str },
}

/// A password of a Postgres role: a [`HiddenText`] of its own meaning. It is
/// read as the text it is, where a Resource's login is stored (sealed whole
/// in the platform database); it is written by [`Password::sealed_form`] and
/// compared by [`Password::same`] and in no other way.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(transparent)]
pub struct Password(HiddenText);

impl Password {
    pub fn new(password: String) -> Self {
        Self(HiddenText::new(password))
    }

    /// A password already held as a secret (read from a body).
    pub fn from_hidden(password: HiddenText) -> Self {
        Self(password)
    }

    /// The text, where a connection logs in with it.
    pub fn expose(&self) -> &str {
        self.0.as_str()
    }

    /// The text as it is stored: see [`crate::hidden::Stored`].
    pub fn sealed_form(&self) -> crate::hidden::Stored<'_, String> {
        self.0.sealed_form()
    }

    /// Whether the two are the same password, in constant time.
    pub fn same(&self, other: &Self) -> bool {
        self.0.same(&other.0)
    }
}

/// A Postgres connection address: `postgres://<role>[:<password>]@<host>[:<port>]/<database>`.
#[derive(Debug)]
pub struct DatabaseAddress {
    host: String,
    port: u16,
    role: String,
    password: Option<Password>,
    database: String,
}

impl DatabaseAddress {
    /// Reads an address. The error says what is wrong in words of its own
    /// and never repeats any part of `text`, which may hold the password.
    pub fn parse(text: &str) -> Result<Self, AddressProblem> {
        let rest = text
            .strip_prefix("postgres://")
            .or_else(|| text.strip_prefix("postgresql://"))
            .ok_or(AddressProblem::NotPostgres)?;
        let (authority, path) = rest.split_once('/').ok_or(AddressProblem::NoDatabase)?;
        if path.contains(['?', '#']) {
            return Err(AddressProblem::Parameters);
        }
        let database = decode(path, "the database name")?;
        if database.is_empty() {
            return Err(AddressProblem::NoDatabase);
        }
        // The password may hold an `@`, so the host is after the last one.
        let (userinfo, hostport) = authority.rsplit_once('@').ok_or(AddressProblem::NoRole)?;
        let (role, password) = match userinfo.split_once(':') {
            Some((role, password)) => (role, Some(password)),
            None => (userinfo, None),
        };
        let role = decode(role, "the role")?;
        if role.is_empty() {
            return Err(AddressProblem::NoRole);
        }
        let password = password
            .map(|p| decode(p, "the password").map(Password::new))
            .transpose()?;
        let (host, port) = split_host_port(hostport)?;
        Ok(Self {
            host,
            port,
            role,
            password,
            database,
        })
    }

    /// An address made of its parts (the local run's, which makes its own
    /// Postgres and role): the password moves in and is never printed.
    pub fn new(host: &str, port: u16, role: &str, password: String, database: &str) -> Self {
        Self {
            host: host.to_owned(),
            port,
            role: role.to_owned(),
            password: Some(Password::new(password)),
            database: database.to_owned(),
        }
    }

    /// The same Postgres and role, another database.
    pub fn with_database(&self, database: &str) -> Self {
        Self {
            host: self.host.clone(),
            port: self.port,
            role: self.role.clone(),
            password: self.password.clone(),
            database: database.to_owned(),
        }
    }

    pub fn database(&self) -> &str {
        &self.database
    }

    pub fn role(&self) -> &str {
        &self.role
    }

    /// The server's host name or address. Holds no secret.
    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// `host:port`, with brackets around an IPv6 address. Holds no secret.
    pub fn server(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// The client's configuration. It holds the password; it is never
    /// printed.
    pub(crate) fn config(&self, connect_timeout: Duration) -> tokio_postgres::Config {
        let mut config = tokio_postgres::Config::new();
        config
            .host(&self.host)
            .port(self.port)
            .user(&self.role)
            .dbname(&self.database)
            .application_name("vibe")
            .options(super::CONFORMING_STRINGS)
            .connect_timeout(connect_timeout);
        if let Some(password) = &self.password {
            config.password(password.expose());
        }
        super::detect_dead_peers(&mut config);
        config
    }
}

fn split_host_port(hostport: &str) -> Result<(String, u16), AddressProblem> {
    let HostPort { host, port, .. } =
        host_port::split(hostport).map_err(|problem| match problem {
            SplitProblem::NoClosingBracket => AddressProblem::NoClosingBracket,
            SplitProblem::AfterBracket { .. } => AddressProblem::AfterIpv6Host,
        })?;
    if host.is_empty() {
        return Err(AddressProblem::NoHost);
    }
    if host.contains(['/', '@', '[', ']', ' ']) {
        return Err(AddressProblem::BadHost);
    }
    let port = match port {
        None => 5432,
        Some(port) => port
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0 && port.bytes().all(|b| b.is_ascii_digit()))
            .ok_or(AddressProblem::BadPort)?,
    };
    Ok((host.to_owned(), port))
}

/// Percent-decodes one part of the address into UTF-8. A refusal names the
/// part and never repeats it (it may hold the password).
fn decode(part: &str, what: &'static str) -> Result<String, AddressProblem> {
    crate::percent::decode_checked(part, crate::percent::Plus::Kept).map_err(
        |refused| match refused {
            Refused::BrokenEscape => AddressProblem::BadPercent { part: what },
            Refused::NotUtf8 => AddressProblem::NotUtf8 { part: what },
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "s3cr%40t-Pw";

    /// What `decode` was before it called `percent`.
    fn old_decode(part: &str, what: &str) -> Result<String, String> {
        let hex_value = |byte: u8| {
            char::from(byte)
                .to_digit(16)
                .and_then(|d| u8::try_from(d).ok())
        };
        let mut bytes = Vec::with_capacity(part.len());
        let mut rest = part.bytes();
        while let Some(byte) = rest.next() {
            if byte == b'%' {
                let high = rest.next().and_then(hex_value);
                let low = rest.next().and_then(hex_value);
                let (Some(high), Some(low)) = (high, low) else {
                    return Err(format!(
                        "{what} holds a % that is not followed by two hex digits"
                    ));
                };
                bytes.push(high * 16 + low);
            } else {
                bytes.push(byte);
            }
        }
        String::from_utf8(bytes).map_err(|_| format!("{what} is not UTF-8 once decoded"))
    }

    #[test]
    fn decode_accepts_and_refuses_what_the_private_decoder_did_in_the_same_words() {
        let mut parts: Vec<String> = [
            "",
            "%",
            "%4",
            "%40",
            "%4G",
            "%+1",
            "%-1",
            "%FF",
            "%C3%A9",
            "%c3%a9",
            "a%2",
            "%%41",
            "100%25",
            "+",
            "a+b",
            "é",
            "日本語%E6%97%A5",
            "%E6%97",
            "%80",
            "%00",
            "ünï%",
            "p%40ss%",
        ]
        .iter()
        .map(|part| (*part).to_owned())
        .collect();
        for byte in 0..=u8::MAX {
            let c = char::from(byte);
            parts.push(format!("%{byte:02X}"));
            parts.push(format!("%{byte:02x}"));
            parts.push(format!("%{c}"));
            parts.push(format!("%1{c}"));
            parts.push(format!("%{c}1"));
        }
        for part in &parts {
            assert_eq!(
                decode(part, "the password").map_err(|problem| problem.to_string()),
                old_decode(part, "the password"),
                "{part:?}"
            );
        }
    }

    #[test]
    fn a_full_address_is_read_and_decoded() {
        let address = DatabaseAddress::parse(&format!(
            "postgres://vm%5Fadmin:{SECRET}@db.example:6543/Vm-Platform"
        ))
        .unwrap();
        assert_eq!(address.role(), "vm_admin");
        assert_eq!(address.database(), "Vm-Platform");
        assert_eq!(address.server(), "db.example:6543");
        assert_eq!(address.password.as_ref().unwrap().expose(), "s3cr@t-Pw");
    }

    #[test]
    fn the_port_defaults_and_ipv6_keeps_its_brackets_in_messages() {
        let address = DatabaseAddress::parse("postgresql://r:p@[::1]/db").unwrap();
        assert_eq!(address.server(), "[::1]:5432");
        let address = DatabaseAddress::parse("postgres://r@[::1]:7/db").unwrap();
        assert_eq!(address.server(), "[::1]:7");
        assert!(address.password.is_none());
    }

    #[test]
    fn a_password_with_an_at_sign_is_kept_whole() {
        let address = DatabaseAddress::parse("postgres://r:a@b@127.0.0.1/db").unwrap();
        assert_eq!(address.password.as_ref().unwrap().expose(), "a@b");
        assert_eq!(address.server(), "127.0.0.1:5432");
    }

    #[test]
    fn what_cannot_be_read_is_refused_without_repeating_it() {
        for text in [
            String::new(),
            format!("this is not a url {SECRET}"),
            format!("postgres://vm:{SECRET}@127.0.0.1:not-a-port/db"),
            format!("postgres://vm:{SECRET}@127.0.0.1:99999999/db"),
            format!("postgres://vm:{SECRET}@127.0.0.1:0/db"),
            format!("postgres://vm:{SECRET}@[::1/db"),
            format!("postgres://vm:{SECRET}@127.0.0.1"),
            format!("postgres://vm:{SECRET}@127.0.0.1/"),
            format!("postgres://:{SECRET}@127.0.0.1/db"),
            format!("postgres://vm:{SECRET}@/db"),
            format!("postgres://vm:{SECRET}%zz@127.0.0.1/db"),
            format!("postgres://vm:{SECRET}@127.0.0.1/db?sslmode=require"),
            format!("mysql://vm:{SECRET}@127.0.0.1/db"),
        ] {
            let error = DatabaseAddress::parse(&text).expect_err(&text).to_string();
            assert!(
                !error.contains(SECRET) && !error.contains("s3cr"),
                "{error}"
            );
            assert!(!error.is_empty());
        }
    }

    #[test]
    fn debug_hides_the_password() {
        let address = DatabaseAddress::parse(&format!("postgres://vm:{SECRET}@h/db")).unwrap();
        let shown = format!("{address:?} {:?}", address.with_database("other"));
        assert!(!shown.contains("s3cr"), "{shown}");
        assert!(shown.contains("<hidden>"), "{shown}");
    }

    // The sentences are the literals of the code before `AddressProblem`
    // existed; the first column is a text that reaches each of them.
    #[test]
    fn each_sentence_is_the_old_one() {
        let says = |text: &str| DatabaseAddress::parse(text).err().map(|e| e.to_string());
        let cases = [
            ("mysql://r:p@h/db", "it does not start with postgres://"),
            (
                "postgres://r:p@h",
                "it names no database: add /<platform database> after the host",
            ),
            (
                "postgres://r:p@h/",
                "it names no database: add /<platform database> after the host",
            ),
            (
                "postgres://r:p@h/db?x=1",
                "it has parameters after the database name, which the program does not read",
            ),
            (
                "postgres://h/db",
                "it names no role: add <role>:<password>@ before the host",
            ),
            (
                "postgres://:p@h/db",
                "it names no role: add <role>:<password>@ before the host",
            ),
            ("postgres://r:p@[::1/db", "its IPv6 host has no closing ]"),
            (
                "postgres://r:p@[::1]x/db",
                "something other than :<port> follows its IPv6 host",
            ),
            ("postgres://r:p@/db", "it names no host"),
            (
                "postgres://r:p@a b/db",
                "its host is not a host name or address",
            ),
            (
                "postgres://r:p@h:0/db",
                "its port is not a number from 1 to 65535",
            ),
            (
                "postgres://r:p@h:x/db",
                "its port is not a number from 1 to 65535",
            ),
            (
                "postgres://r:p@h/d%zz",
                "the database name holds a % that is not followed by two hex digits",
            ),
            (
                "postgres://r%zz:p@h/db",
                "the role holds a % that is not followed by two hex digits",
            ),
            (
                "postgres://r:p%zz@h/db",
                "the password holds a % that is not followed by two hex digits",
            ),
            (
                "postgres://r:p@h/d%ff",
                "the database name is not UTF-8 once decoded",
            ),
            (
                "postgres://r%ff:p@h/db",
                "the role is not UTF-8 once decoded",
            ),
            (
                "postgres://r:p%ff@h/db",
                "the password is not UTF-8 once decoded",
            ),
        ];
        for (text, sentence) in cases {
            assert_eq!(says(text).as_deref(), Some(sentence), "{text}");
        }
    }

    /// The evidence for keeping the parser by hand (rule 13; ADR 0033):
    /// `url::Url` reads these inputs otherwise than the operator wrote them.
    /// It silently drops a tab or a line feed anywhere in the text (so a
    /// password is changed without a word), accepts port 0, and reads a
    /// second slash as a path of its own. This parser keeps every byte it is
    /// given or refuses it.
    #[test]
    fn url_url_reads_these_addresses_otherwise_than_the_parser_that_is_kept() {
        let password_of = |text: &str| {
            url::Url::parse(text)
                .ok()
                .and_then(|u| u.password().map(str::to_owned))
        };
        // A tab inside the password: `Url` drops it, the parser keeps it.
        let tabbed = "postgres://r:pa\tss@h/d";
        assert_eq!(password_of(tabbed).as_deref(), Some("pass"));
        let ours = DatabaseAddress::parse(tabbed).unwrap();
        assert_eq!(ours.password.as_ref().unwrap().expose(), "pa\tss");
        // A line feed at the end of the database name.
        let ended = "postgres://r:p@h/d\n";
        assert_eq!(url::Url::parse(ended).unwrap().path(), "/d");
        assert_eq!(DatabaseAddress::parse(ended).unwrap().database(), "d\n");
        // Port 0 is a valid port of a URL and is refused here.
        assert_eq!(
            url::Url::parse("postgres://r:p@h:0/d").unwrap().port(),
            Some(0)
        );
        assert_eq!(
            DatabaseAddress::parse("postgres://r:p@h:0/d").err(),
            Some(AddressProblem::BadPort)
        );
        // A second slash: the database is "/d" here, the path "//d" there.
        assert_eq!(
            url::Url::parse("postgres://r:p@h//d").unwrap().path(),
            "//d"
        );
        assert_eq!(
            DatabaseAddress::parse("postgres://r:p@h//d")
                .unwrap()
                .database(),
            "/d"
        );
    }
}

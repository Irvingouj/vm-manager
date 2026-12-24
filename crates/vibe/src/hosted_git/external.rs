//! Only installer-supplied endpoints can receive a verified history. Git
//! itself runs offline; neither credential enters a child process.
use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::{Request, header};
use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use url::Url;
use zeroize::Zeroizing;

use super::Problem;
use crate::application_name::ApplicationName;
use crate::hidden::HiddenText;
use crate::{client, trust};

words! {
    /// A transaction rollback cannot undo a receive-pack request.
    RefUpdate {
        NotSent => "not-sent",
        MayRemain => "may-remain",
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    revision: i64,
    bindings: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    application: ApplicationName,
    application_id: i64,
    repository: String,
    credential_file: PathBuf,
}

#[derive(Clone, Copy)]
pub(crate) enum Network {
    Installation,
    StandIn,
}

pub(crate) struct Remote {
    pub application: ApplicationName,
    url: Url,
    credential_file: PathBuf,
    credential: HiddenText,
    network: Network,
}

pub(crate) struct Bindings {
    pub revision: i64,
    pub remotes: BTreeMap<i64, Remote>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Publication {
    Disabled,
    External(Destination),
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Destination {
    pub repository: String,
    pub application_id: i64,
    pub generation: String,
    pub actor: String,
}

impl Destination {
    pub(crate) fn confirmation(
        &self,
        installation: &str,
        domain: &str,
        application: &ApplicationName,
        tip: &str,
    ) -> String {
        crate::hex::sha256(
            format!(
                "external-v2\0{installation}\0{domain}\0{application}\0{}\0{}\0{}\0{}\0{tip}",
                self.application_id, self.repository, self.generation, self.actor
            )
            .as_bytes(),
        )
    }
}

async fn private(path: &Path, limit: u64) -> Result<Zeroizing<String>, Problem> {
    if !path.is_absolute() {
        return Err(Problem::Invalid);
    }
    let file = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed())
        .open(path)
        .await?;
    let meta = file.metadata().await?;
    if !meta.is_file()
        || meta.len() > limit
        || Mode::from_raw_mode(meta.mode()).intersects(Mode::RWXG | Mode::RWXO)
    {
        return Err(Problem::Invalid);
    }
    let mut data = Zeroizing::new(String::new());
    let size = file.take(limit + 1).read_to_string(&mut data).await?;
    if u64::try_from(size).map_err(|_| Problem::Invalid)? > limit {
        return Err(Problem::Invalid);
    }
    Ok(data)
}

pub(crate) async fn load(network: Network) -> Result<Option<Bindings>, Problem> {
    let mut remotes = BTreeMap::new();
    let Some(path) = &crate::config::settings().git_bindings else {
        return Ok(None);
    };
    let data = private(path, 1024 * 1024).await?;
    let file: File = crate::open::read_str(&data).map_err(|_| Problem::Invalid)?;
    let mut names = HashSet::new();
    let mut urls = HashSet::new();
    if file.revision <= 0 || file.bindings.len() > 256 {
        return Err(Problem::Invalid);
    }
    for entry in file.bindings {
        let url = endpoint(&entry.repository, network)?;
        if entry.application_id <= 0
            || remotes.contains_key(&entry.application_id)
            || !names.insert(entry.application.as_str().to_owned())
            || !urls.insert(url.as_str().to_owned())
        {
            return Err(Problem::Invalid);
        }
        let data = private(&entry.credential_file, 8192).await?;
        let text = data.strip_suffix('\n').unwrap_or(&data);
        let value = text.trim_end_matches('=');
        if value.is_empty()
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
        {
            return Err(Problem::Invalid);
        }
        remotes.insert(
            entry.application_id,
            Remote {
                application: entry.application,
                credential_file: entry.credential_file,
                url,
                credential: HiddenText::new(text.to_owned()),
                network,
            },
        );
    }
    Ok(Some(Bindings {
        revision: file.revision,
        remotes,
    }))
}

fn endpoint(text: &str, network: Network) -> Result<Url, Problem> {
    let url = Url::parse(text).map_err(|_| Problem::Invalid)?;
    let host = url.host_str().ok_or(Problem::Invalid)?;
    if text.len() > 2048
        || url.as_str() != text
        || url.scheme() != crate::scheme::Scheme::Https.word()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port() == Some(0)
        || !url.path().split('/').skip(1).all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        })
    {
        return Err(Problem::Invalid);
    }
    let local = host.trim_end_matches('.') == "localhost"
        || host.trim_end_matches('.').ends_with(".localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback());
    if local != matches!(network, Network::StandIn) {
        return Err(Problem::Invalid);
    }
    Ok(url)
}

pub(crate) fn reference(tip: &str) -> String {
    format!("refs/heads/vibe/{tip}")
}

impl Remote {
    /// Private, stored only inside the Vault's sealed snapshot. No field
    /// permits NUL (the path has already been opened by the OS).
    pub(crate) fn comparison(&self, id: i64) -> HiddenText {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(id.to_be_bytes());
        for field in [
            self.application.as_str().as_bytes(),
            self.repository().as_bytes(),
            self.credential_file.as_os_str().as_encoded_bytes(),
            self.credential.as_str().as_bytes(),
        ] {
            hash.update(field);
            hash.update([0]);
        }
        HiddenText::new(crate::hex::encode(&hash.finalize()))
    }

    pub(crate) fn repository(&self) -> &str {
        self.url.as_str()
    }

    pub(crate) async fn create(
        &self,
        tip: &str,
        pack: Bytes,
        update: &mut RefUpdate,
    ) -> Result<(), Problem> {
        let target = reference(tip);
        // The null old id is Git's atomic create-only condition. Even a
        // concurrent writer between discovery and receive cannot be replaced.
        let command = format!("{:040} {tip} {target}\0report-status\n", 0);
        let mut body = format!("{:04x}{command}0000", command.len() + 4).into_bytes();
        body.extend_from_slice(&pack);
        let reply = self
            .exchange(Some(Bytes::from(body)), || *update = RefUpdate::MayRemain)
            .await;
        let present = self.advertised(tip).await?;
        if !present {
            return Err(Problem::External);
        }
        match reply {
            Err(Problem::Lost) => Ok(()),
            Err(error) => Err(error),
            Ok(bytes) => {
                let mut status = bytes.as_ref();
                if packet(&mut status)? != b"unpack ok\n"
                    || packet(&mut status)? != format!("ok {target}\n").as_bytes()
                    || status != b"0000"
                {
                    return Err(Problem::External);
                }
                Ok(())
            }
        }
    }

    pub(crate) async fn advertised(&self, tip: &str) -> Result<bool, Problem> {
        let target = reference(tip);
        let bytes = self.exchange(None, || {}).await?;
        let mut input = bytes.as_ref();
        if packet(&mut input)? != b"# service=git-receive-pack\n" {
            return Err(Problem::External);
        }
        input = input.strip_prefix(b"0000").ok_or(Problem::External)?;
        let mut first = true;
        let mut found = false;
        while input != b"0000" {
            let line = packet(&mut input)?;
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            let mut fields = line.split(|b| *b == 0);
            let record = fields.next().ok_or(Problem::External)?;
            if first {
                let capabilities = fields.next().ok_or(Problem::External)?;
                if !capabilities
                    .split(|b| *b == b' ')
                    .any(|item| item == b"report-status")
                {
                    return Err(Problem::External);
                }
                first = false;
            }
            if fields.next().is_some() || record.get(40) != Some(&b' ') {
                return Err(Problem::External);
            }
            if record.get(41..) == Some(target.as_bytes()) {
                if found || record.get(..40) != Some(tip.as_bytes()) {
                    return Err(Problem::External);
                }
                found = true;
            }
        }
        if first {
            return Err(Problem::External);
        }
        Ok(found)
    }

    async fn exchange(
        &self,
        body: Option<Bytes>,
        sending: impl FnOnce(),
    ) -> Result<Bytes, Problem> {
        tokio::time::timeout(Duration::from_secs(3), self.send(body, sending))
            .await
            .map_err(|_| Problem::Lost)?
    }

    async fn send(&self, body: Option<Bytes>, sending: impl FnOnce()) -> Result<Bytes, Problem> {
        let host = self
            .url
            .host_str()
            .ok_or(Problem::External)?
            .trim_matches(['[', ']']);
        let port = self.url.port().unwrap_or(443);
        let stream = self.connect(host, port).await?;
        let name = rustls::pki_types::ServerName::try_from(host)
            .map_err(|_| Problem::External)?
            .to_owned();
        let tls = client::tls(
            &trust::client_config().map_err(|_| Problem::External)?,
            name,
            stream,
        )
        .await
        .map_err(|_| Problem::External)?;
        let client::Handshaken {
            mut sender,
            connection,
        } = client::handshake(tls, None)
            .await
            .map_err(|_| Problem::External)?;
        let request = self.request(body)?;
        let expected = if request.method() == hyper::Method::GET {
            "application/x-git-receive-pack-advertisement"
        } else {
            "application/x-git-receive-pack-result"
        };
        crate::http_drive::until_answered(connection, async {
            sending();
            let reply = sender
                .send_request(request)
                .await
                .map_err(|_| Problem::Lost)?;
            // Refusals are final even if the peer hangs up during the body.
            // Never read or display a diagnostic supplied by the Git server.
            if reply.status() != hyper::StatusCode::OK
                || !reply
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .is_some_and(|value| value == expected)
            {
                return Err(Problem::External);
            }
            client::read_bounded(reply.into_body(), 1024 * 1024)
                .await
                .map_err(|why| match why {
                    client::Whole::Failed => Problem::Lost,
                    client::Whole::TooLarge => Problem::External,
                })
        })
        .await
    }

    async fn connect(&self, host: &str, port: u16) -> Result<TcpStream, Problem> {
        let addresses = tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| Problem::External)?;
        for address in addresses.take(16) {
            if address.ip().to_canonical().is_loopback() != matches!(self.network, Network::StandIn)
                || address.ip().to_canonical().is_unspecified()
            {
                continue;
            }
            if let Ok(stream) = TcpStream::connect(address).await {
                return Ok(stream);
            }
        }
        Err(Problem::External)
    }

    fn request(&self, body: Option<Bytes>) -> Result<Request<Full<Bytes>>, Problem> {
        let path = self.url.path();
        match &body {
            Some(_) => Request::post(format!("{path}/git-receive-pack")).header(
                header::CONTENT_TYPE,
                "application/x-git-receive-pack-request",
            ),
            None => Request::get(format!("{path}/info/refs?service=git-receive-pack")),
        }
        .header(
            header::HOST,
            &self.url[url::Position::BeforeHost..url::Position::AfterPort],
        )
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::USER_AGENT, "vibe-git")
        .header(
            header::AUTHORIZATION,
            self.credential.bearer().ok_or(Problem::External)?,
        )
        .body(Full::new(body.unwrap_or_default()))
        .map_err(|_| Problem::External)
    }
}

fn packet<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], Problem> {
    super::packet(input).ok_or(Problem::External)
}

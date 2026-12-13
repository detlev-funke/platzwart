//! GET over HTTPS, the way an update needs it and no further: one request
//! per connection, redirects followed only to the hosts the [`Endpoint`]
//! allows and only over HTTPS, a time limit on every step. rustls checks
//! the certificates against the system's own root certificates.
//!
//! The requests carry nothing of the user: `User-Agent: Platzwart/<version>`,
//! what is accepted, and for resuming a download where it broke off.

use std::cell::OnceCell;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Empty};
use hyper::body::Incoming;
use hyper::client::conn::http1::SendRequest;
use hyper::header::{ACCEPT, HOST, LOCATION, RANGE, USER_AGENT};
use hyper::{Request, Response, Uri};
use hyper_util::rt::TokioIo;
use tokio::time::timeout;

use crate::{Endpoint, Error};

/// To connect, TLS included.
const CONNECT: Duration = Duration::from_secs(10);
/// From the request to the head of the answer.
const ANSWER: Duration = Duration::from_secs(15);
/// The most time between two pieces of an answer's body.
pub(crate) const IDLE: Duration = Duration::from_secs(30);
/// GitHub sends a download on once (to its storage).
const REDIRECTS: usize = 5;

/// GitHub's API, in the version this was written for.
pub(crate) const GITHUB_JSON: &str = "application/vnd.github+json";
/// A file of a release.
pub(crate) const OCTETS: &str = "application/octet-stream";

trait Stream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Stream for T {}

/// Makes the requests, on the thread it is used on (a runtime of its own,
/// one thread – the caller's).
pub(crate) struct Client<'a> {
    endpoint: &'a Endpoint,
    runtime: tokio::runtime::Runtime,
    /// Made at the first HTTPS request: the root certificates are read
    /// then.
    tls: OnceCell<tokio_rustls::TlsConnector>,
}

/// An answer, and the connection's other end, which must live until its
/// body is read.
pub(crate) struct Answer {
    pub response: Response<Incoming>,
    _sender: SendRequest<Empty<Bytes>>,
}

impl<'a> Client<'a> {
    pub fn new(endpoint: &'a Endpoint) -> Result<Self, Error> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build()?;
        Ok(Client { endpoint, runtime, tls: OnceCell::new() })
    }

    /// Runs `work` to its end on this thread.
    pub fn run<T>(&self, work: impl Future<Output = T>) -> T {
        self.runtime.block_on(work)
    }

    fn tls(&self) -> Result<&tokio_rustls::TlsConnector, Error> {
        if let Some(tls) = self.tls.get() {
            return Ok(tls);
        }
        let roots = match &self.endpoint.roots {
            Some(roots) => roots.clone(),
            None => Arc::new(system_roots()?),
        };
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| Error::Network(e.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(self.tls.get_or_init(|| tokio_rustls::TlsConnector::from(Arc::new(config))))
    }

    /// GET `url`, following redirects; `from`: the bytes before this one
    /// are there already (a `Range` request).
    pub async fn get(&self, url: &str, accept: &'static str, from: u64) -> Result<Answer, Error> {
        let mut uri: Uri = url.parse().map_err(|_| Error::Invalid(format!("not a URL: {url}")))?;
        for _ in 0..=REDIRECTS {
            let answer = self.get_once(&uri, accept, from).await?;
            if answer.response.status().is_redirection()
                && let Some(location) = answer.response.headers().get(LOCATION)
            {
                let location = location.to_str().map_err(|_| Error::Invalid("a redirect to no URL".into()))?;
                uri = resolve(&uri, location)?;
                continue;
            }
            return Ok(answer);
        }
        Err(Error::Invalid("redirected too often".into()))
    }

    async fn get_once(&self, uri: &Uri, accept: &'static str, from: u64) -> Result<Answer, Error> {
        let (secure, host, port) = self.endpoint.allows(uri)?;
        let connect = async {
            let tcp = tokio::net::TcpStream::connect((host, port)).await.map_err(network)?;
            let stream: Box<dyn Stream> = if secure {
                let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|_| Error::Invalid(format!("not a host: {host}")))?;
                Box::new(self.tls()?.connect(name, tcp).await.map_err(network)?)
            } else {
                Box::new(tcp)
            };
            Ok::<_, Error>(stream)
        };
        let stream = timeout(CONNECT, connect).await.map_err(|_| Error::Network(format!("{host} does not answer")))??;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.map_err(network)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let authority = uri.authority().map_or(host, |a| a.as_str());
        let mut request = Request::get(uri.path_and_query().map_or("/", |p| p.as_str()))
            .header(HOST, authority)
            .header(USER_AGENT, concat!("Platzwart/", env!("CARGO_PKG_VERSION")))
            .header(ACCEPT, accept);
        if accept == GITHUB_JSON {
            request = request.header("X-GitHub-Api-Version", "2022-11-28");
        }
        if from > 0 {
            request = request.header(RANGE, format!("bytes={from}-"));
        }
        let request = request.body(Empty::<Bytes>::new()).map_err(|e| Error::Invalid(e.to_string()))?;
        let response = timeout(ANSWER, sender.send_request(request)).await.map_err(|_| Error::Network(format!("{host} does not answer")))?.map_err(network)?;
        Ok(Answer { response, _sender: sender })
    }
}

/// An answer's whole body – no more than `limit` bytes.
pub(crate) async fn read_all(body: &mut Incoming, limit: usize) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    while let Some(frame) = next_data(body).await? {
        if out.len() + frame.len() > limit {
            return Err(Error::Invalid("the answer is too long".into()));
        }
        out.extend_from_slice(&frame);
    }
    Ok(out)
}

/// The body's next piece of data; `None` at its end.
pub(crate) async fn next_data(body: &mut Incoming) -> Result<Option<Bytes>, Error> {
    loop {
        let frame = timeout(IDLE, body.frame()).await.map_err(|_| Error::Network("the answer stalled".into()))?;
        match frame {
            None => return Ok(None),
            Some(Err(err)) => return Err(network(err)),
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    return Ok(Some(data));
                }
            }
        }
    }
}

/// A redirect's target: a whole URL, or a path on the same host.
fn resolve(base: &Uri, location: &str) -> Result<Uri, Error> {
    let whole = if location.starts_with('/') && !location.starts_with("//") {
        let (scheme, authority) = (base.scheme_str().unwrap_or("https"), base.authority().map_or("", |a| a.as_str()));
        format!("{scheme}://{authority}{location}")
    } else {
        location.to_string()
    };
    whole.parse().map_err(|_| Error::Invalid(format!("a redirect to no URL: {location}")))
}

fn network(err: impl std::fmt::Display) -> Error {
    Error::Network(err.to_string())
}

/// The root certificates the system trusts (Windows' certificate store,
/// the macOS keychains, the bundle of the Linux distribution).
fn system_roots() -> Result<rustls::RootCertStore, Error> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if roots.is_empty() {
        return Err(Error::Network("the system has no root certificates".into()));
    }
    Ok(roots)
}

#[cfg(test)]
mod tests {
    use super::resolve;

    #[test]
    fn redirect_targets() {
        let base: hyper::Uri = "https://github.com/detlev-funke/platzwart/releases/download/v1/a.zip".parse().unwrap();
        assert_eq!(resolve(&base, "https://release-assets.githubusercontent.com/x?sig=1").unwrap().to_string(), "https://release-assets.githubusercontent.com/x?sig=1");
        assert_eq!(resolve(&base, "/other/b.zip").unwrap().to_string(), "https://github.com/other/b.zip");
        assert!(resolve(&base, "not a url at all").is_err());
    }
}

//! Updates from Platzwart's releases on GitHub.
//!
//! * [`check`]: whether a newer release is out – asked of GitHub's API
//!   (`/releases/latest`, which gives published releases only, no drafts
//!   and no pre-releases).
//! * [`plan`]: what updating this Platzwart takes, decided by where it runs
//!   from: its program replaced, a package fetched for the system to
//!   install, or only the release page (a build of one's own, a folder
//!   without write access …).
//! * [`download`]: the package for this system, checked against the size
//!   and the SHA-256 the release gives for it before it is used.
//! * [`install`]: the program put in place of the one running.
//! * [`clean_up`]: what an update left behind, at the next start.
//!
//! Everything here blocks: it belongs on a thread of its own.

mod fetch;
mod http;
mod place;
mod release;
mod version;

#[cfg(test)]
mod test_server;

use std::sync::Arc;

use hyper::Uri;

pub use fetch::download;
pub use place::{Plan, Why, clean_up, folder, install, plan};
pub use release::{Asset, Package, Release};
pub use version::Version;

/// Platzwart's repository on GitHub.
const REPOSITORY: &str = "detlev-funke/platzwart";

/// Where releases are asked for and fetched from.
#[derive(Clone)]
pub struct Endpoint {
    /// The latest published release, as JSON.
    latest: String,
    /// The hosts that may be reached, also on redirects; `.example.com`
    /// stands for every host below example.com.
    hosts: Vec<String>,
    /// Plain HTTP too (the tests' server).
    plain: bool,
    /// The certificates trusted instead of the system's (the tests').
    roots: Option<Arc<rustls::RootCertStore>>,
}

impl Endpoint {
    /// GitHub: its API, its downloads and the storage it sends them on to.
    pub fn github() -> Endpoint {
        Endpoint {
            latest: format!("https://api.github.com/repos/{REPOSITORY}/releases/latest"),
            hosts: ["api.github.com", "github.com", ".githubusercontent.com"].map(String::from).to_vec(),
            plain: false,
            roots: None,
        }
    }

    /// The page of the release of `version`, with what it brings.
    pub fn page(version: Version) -> String {
        format!("https://github.com/{REPOSITORY}/releases/tag/v{version}")
    }

    /// Whether `uri` may be reached: over HTTPS (or plain HTTP for the
    /// tests), on a host allowed. Its host and port if so.
    fn allows<'u>(&self, uri: &'u Uri) -> Result<(bool, &'u str, u16), Error> {
        let secure = match uri.scheme_str() {
            Some("https") => true,
            Some("http") if self.plain => false,
            _ => return Err(Error::Invalid(format!("not over HTTPS: {uri}"))),
        };
        let host = uri.host().ok_or_else(|| Error::Invalid(format!("no host: {uri}")))?;
        let lower = host.to_ascii_lowercase();
        let allowed = self.hosts.iter().any(|allowed| match allowed.strip_prefix('.') {
            Some(domain) => lower.strip_suffix(domain).is_some_and(|below| below.len() > 1 && below.ends_with('.')),
            None => lower == *allowed,
        });
        if !allowed {
            return Err(Error::Invalid(format!("not a host of the releases: {host}")));
        }
        Ok((secure, host, uri.port_u16().unwrap_or(if secure { 443 } else { 80 })))
    }
}

/// Why an update could not be had.
#[derive(Debug)]
pub enum Error {
    /// No connection, a time limit passed, a connection broken, TLS.
    Network(String),
    /// GitHub's limit for requests without an account (60 an hour from
    /// one address) is used up.
    RateLimited,
    /// Another answer than expected.
    Status(u16),
    /// An answer that is not what was asked for.
    Invalid(String),
    /// The release lacks something this needs: the package for this
    /// system, a checksum of it, the program in it.
    Missing(String),
    /// The package is not what the release says it is (size, SHA-256).
    Mismatch(String),
    /// Cancelled while it ran.
    Cancelled,
    /// Reading or writing a file.
    Io(std::io::Error),
    /// A program installing needs failed (hdiutil, ditto, codesign).
    Tool(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Network(why) => write!(f, "no connection: {why}"),
            Error::RateLimited => write!(f, "GitHub allows no more requests for now"),
            Error::Status(code) => write!(f, "HTTP {code}"),
            Error::Invalid(why) | Error::Missing(why) | Error::Mismatch(why) | Error::Tool(why) => f.write_str(why),
            Error::Cancelled => write!(f, "cancelled"),
            Error::Io(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Error::Io(err)
    }
}

/// How long a check may take in all.
const CHECK: std::time::Duration = std::time::Duration::from_secs(20);

/// The release after `current`, if one is out. Offline, a time limit
/// passed, GitHub's limit used up: an error, for the caller to pass over.
pub fn check(endpoint: &Endpoint, current: Version) -> Result<Option<Release>, Error> {
    let client = http::Client::new(endpoint)?;
    client.run(async {
        let asked = async {
            let mut answer = client.get(&endpoint.latest, http::GITHUB_JSON, 0).await?;
            let response = &mut answer.response;
            let used_up = response.headers().get("x-ratelimit-remaining").is_some_and(|left| left.as_bytes() == b"0");
            match response.status().as_u16() {
                200 => {}
                // Nothing published yet.
                404 => return Ok(None),
                403 | 429 if used_up || response.status().as_u16() == 429 => return Err(Error::RateLimited),
                code => return Err(Error::Status(code)),
            }
            let json = http::read_all(response.body_mut(), 4 << 20).await?;
            Ok(Release::parse(&json)?.filter(|release| release.version > current))
        };
        tokio::time::timeout(CHECK, asked).await.unwrap_or_else(|_| Err(Error::Network("GitHub does not answer".into())))
    })
}

#[cfg(test)]
impl Endpoint {
    /// The tests' server on 127.0.0.1: plain HTTP, or HTTPS with a
    /// certificate of the tests' own authority.
    fn local(base: &str, roots: Option<Arc<rustls::RootCertStore>>) -> Endpoint {
        Endpoint { latest: format!("{base}/repos/{REPOSITORY}/releases/latest"), hosts: vec!["127.0.0.1".into()], plain: roots.is_none(), roots }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::tests::json;
    use crate::test_server::{Reply, Server};

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn hosts_allowed() {
        let github = Endpoint::github();
        let allows = |url: &str| github.allows(&url.parse().unwrap()).map(|(secure, host, port)| (secure, host.to_string(), port));
        assert_eq!(allows("https://api.github.com/repos/x").unwrap(), (true, "api.github.com".into(), 443));
        assert!(allows("https://release-assets.githubusercontent.com/a?b").is_ok());
        assert!(allows("https://objects.githubusercontent.com/a").is_ok());
        assert!(allows("http://api.github.com/repos/x").is_err(), "not over plain HTTP");
        assert!(allows("https://githubusercontent.com.evil.example/a").is_err());
        assert!(allows("https://evilgithubusercontent.com/a").is_err(), "a name that only ends the same");
        assert!(allows("https://example.com/a").is_err());
        assert!(allows("https://github.com.evil.example/a").is_err());
        assert!(allows("ftp://github.com/a").is_err());
    }

    /// A newer release is found; the same, an older one, a draft, none at
    /// all are not. Offered: only what is newer.
    #[test]
    fn newer_or_not() {
        let server = Server::start(None);
        let endpoint = Endpoint::local(&server.base(), None);
        let latest = format!("/repos/{REPOSITORY}/releases/latest");
        server.set(&latest, Reply::ok(json("v2026.1213.1030", &[])));
        let found = check(&endpoint, v("2026.1211.2325")).unwrap().expect("a newer release");
        assert_eq!(found.version, v("2026.1213.1030"));
        assert!(check(&endpoint, v("2026.1213.1030")).unwrap().is_none(), "the same");
        assert!(check(&endpoint, v("2026.1213.1031")).unwrap().is_none(), "an older one");
        // As numbers: 2026.105.930 (5 January) is older than 2026.1213.1030.
        assert!(check(&endpoint, v("2026.105.930")).unwrap().is_some());
        server.set(&latest, Reply::ok(json("v2026.1213.1030", &[]).replace("\"draft\":false", "\"draft\":true")));
        assert!(check(&endpoint, v("2026.1211.2325")).unwrap().is_none(), "a draft");
        server.set(&latest, Reply::status(404, "{\"message\":\"Not Found\"}"));
        assert!(check(&endpoint, v("2026.1211.2325")).unwrap().is_none(), "nothing published");
        // What the requests carried.
        let request = server.requests().pop().unwrap();
        assert_eq!(request.header("user-agent").as_deref(), Some(concat!("Platzwart/", env!("CARGO_PKG_VERSION"))));
        assert_eq!(request.header("accept").as_deref(), Some("application/vnd.github+json"));
        assert_eq!(request.header("cookie"), None);
        assert_eq!(request.header("authorization"), None);
    }

    /// GitHub's limit, other answers, nonsense, no server: errors – which
    /// the app passes over.
    #[test]
    fn failures() {
        let server = Server::start(None);
        let endpoint = Endpoint::local(&server.base(), None);
        let latest = format!("/repos/{REPOSITORY}/releases/latest");
        let current = v("2026.1211.2325");
        server.set(&latest, Reply::status(403, "{\"message\":\"API rate limit exceeded\"}").header("x-ratelimit-remaining", "0"));
        assert!(matches!(check(&endpoint, current), Err(Error::RateLimited)));
        server.set(&latest, Reply::status(429, ""));
        assert!(matches!(check(&endpoint, current), Err(Error::RateLimited)));
        server.set(&latest, Reply::status(403, "forbidden"));
        assert!(matches!(check(&endpoint, current), Err(Error::Status(403))), "403 without the limit used up");
        server.set(&latest, Reply::status(500, ""));
        assert!(matches!(check(&endpoint, current), Err(Error::Status(500))));
        server.set(&latest, Reply::ok("<html>a captive portal</html>".into()));
        assert!(matches!(check(&endpoint, current), Err(Error::Invalid(_))));
        server.set(&latest, Reply::ok(format!("{}{}", json("v2026.1213.1030", &[]), " ".repeat(5 << 20))));
        assert!(matches!(check(&endpoint, current), Err(Error::Invalid(_))), "no answer of any length is read whole");
        let base = server.base();
        drop(server);
        assert!(matches!(check(&Endpoint::local(&base, None), current), Err(Error::Network(_))), "no server");
    }

    /// Redirected elsewhere than to the hosts allowed: not followed.
    #[test]
    fn redirects_only_where_allowed() {
        let server = Server::start(None);
        let endpoint = Endpoint::local(&server.base(), None);
        let latest = format!("/repos/{REPOSITORY}/releases/latest");
        server.set(&latest, Reply::status(302, "").header("location", "/moved"));
        server.set("/moved", Reply::ok(json("v2026.1213.1030", &[])));
        assert!(check(&endpoint, v("2026.1211.2325")).unwrap().is_some(), "on the same host");
        server.set(&latest, Reply::status(302, "").header("location", "http://localhost:1/elsewhere"));
        assert!(matches!(check(&endpoint, v("2026.1211.2325")), Err(Error::Invalid(_))), "another host");
        server.set(&latest, Reply::status(302, "").header("location", &latest));
        assert!(matches!(check(&endpoint, v("2026.1211.2325")), Err(Error::Invalid(_))), "in a circle");
    }

    /// Over TLS: with the tests' authority trusted the check goes through;
    /// trusting the system's certificates instead, the server's is refused.
    #[test]
    fn over_tls() {
        let server = Server::start_tls();
        let latest = format!("/repos/{REPOSITORY}/releases/latest");
        server.set(&latest, Reply::ok(json("v2026.1213.1030", &[])));
        let endpoint = Endpoint::local(&server.base(), server.roots());
        assert!(server.base().starts_with("https://"));
        assert_eq!(check(&endpoint, v("2026.1211.2325")).unwrap().unwrap().version, v("2026.1213.1030"));
        let mut untrusted = endpoint.clone();
        untrusted.roots = Some(Arc::new(rustls::RootCertStore::empty()));
        assert!(matches!(check(&untrusted, v("2026.1211.2325")), Err(Error::Network(_))), "a certificate not trusted");
        let mut plain = Endpoint::local(&server.base().replace("https://", "http://"), None);
        plain.plain = false;
        assert!(matches!(check(&plain, v("2026.1211.2325")), Err(Error::Invalid(_))), "plain HTTP where HTTPS is wanted");
    }
}

//! A web server on 127.0.0.1 for the tests, standing in for GitHub:
//! answers set per path, the requests kept. Plain HTTP, or HTTPS with a
//! certificate of an authority made for the tests. Never a real host.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// An answer.
#[derive(Clone)]
pub struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// Only so many bytes of the body, then the connection breaks off.
    cut: Option<usize>,
    /// Answers `Range: bytes=N-` with the rest (206).
    ranges: bool,
    /// Sends so many bytes of the body, then waits for the gate to open
    /// before the rest (see [`Gate`]).
    gate: Option<(usize, Arc<Gate>)>,
}

impl Reply {
    pub fn ok(body: String) -> Reply {
        Reply::bytes(body.into_bytes())
    }

    pub fn bytes(body: Vec<u8>) -> Reply {
        Reply { status: 200, headers: Vec::new(), body, cut: None, ranges: false, gate: None }
    }

    pub fn status(status: u16, body: &str) -> Reply {
        Reply { status, ..Reply::ok(body.into()) }
    }

    pub fn header(mut self, name: &str, value: &str) -> Reply {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn cut_after(mut self, bytes: usize) -> Reply {
        self.cut = Some(bytes);
        self
    }

    pub fn ranges(mut self) -> Reply {
        self.ranges = true;
        self
    }

    pub fn gated(mut self, at: usize, gate: &Arc<Gate>) -> Reply {
        self.gate = Some((at, gate.clone()));
        self
    }
}

/// Holds the rest of an answer back until opened, and tells when the
/// answer is out (the connection closes right after).
#[derive(Default)]
pub struct Gate {
    /// Opened; the answer out.
    state: Mutex<(bool, bool)>,
    wake: std::sync::Condvar,
}

impl Gate {
    pub fn open(&self) {
        self.state.lock().unwrap().0 = true;
        self.wake.notify_all();
    }

    /// Waits until the answer is out.
    pub fn wait_sent(&self) {
        let mut state = self.state.lock().unwrap();
        while !state.1 {
            state = self.wake.wait(state).unwrap();
        }
    }

    fn wait_open(&self) {
        let mut state = self.state.lock().unwrap();
        while !state.0 {
            state = self.wake.wait(state).unwrap();
        }
    }

    fn sent(&self) {
        self.state.lock().unwrap().1 = true;
        self.wake.notify_all();
    }
}

/// A request as it came.
#[derive(Clone, Debug)]
pub struct Request {
    pub path: String,
    headers: Vec<(String, String)>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone())
    }
}

type Routes = Arc<Mutex<HashMap<String, Vec<Reply>>>>;

pub struct Server {
    base: String,
    routes: Routes,
    requests: Arc<Mutex<Vec<Request>>>,
    stop: Arc<AtomicBool>,
    accepting: Option<JoinHandle<()>>,
    roots: Option<Arc<rustls::RootCertStore>>,
}

impl Server {
    /// Plain HTTP; `tls`: HTTPS with this server configuration.
    pub fn start(tls: Option<Arc<rustls::ServerConfig>>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let scheme = if tls.is_some() { "https" } else { "http" };
        let routes: Routes = Arc::default();
        let requests: Arc<Mutex<Vec<Request>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let accepting = std::thread::spawn({
            let (routes, requests, stop) = (routes.clone(), requests.clone(), stop.clone());
            move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let (routes, requests, tls) = (routes.clone(), requests.clone(), tls.clone());
                    std::thread::spawn(move || match tls {
                        Some(config) => {
                            let Ok(connection) = rustls::ServerConnection::new(config) else { return };
                            let mut stream = rustls::StreamOwned::new(connection, stream);
                            if serve(&mut stream, &routes, &requests) {
                                stream.conn.send_close_notify();
                                let _ = stream.flush();
                            }
                        }
                        None => {
                            let mut stream = stream;
                            serve(&mut stream, &routes, &requests);
                        }
                    });
                }
            }
        });
        Server { base: format!("{scheme}://{address}"), routes, requests, stop, accepting: Some(accepting), roots: None }
    }

    /// HTTPS, its certificate (for 127.0.0.1) issued by an authority made
    /// for this server; [`Server::roots`] trusts that authority.
    pub fn start_tls() -> Server {
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca.distinguished_name.push(rcgen::DnType::CommonName, "Platzwart test authority");
        let ca = ca.self_signed(&ca_key).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let mut leaf = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
        leaf.distinguished_name.push(rcgen::DnType::CommonName, "127.0.0.1");
        let leaf = leaf.signed_by(&key, &ca, &ca_key).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![leaf.der().clone()], rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into())
            .unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca.der().clone()).unwrap();
        let mut server = Server::start(Some(Arc::new(config)));
        server.roots = Some(Arc::new(roots));
        server
    }

    pub fn base(&self) -> String {
        self.base.clone()
    }

    pub fn roots(&self) -> Option<Arc<rustls::RootCertStore>> {
        self.roots.clone()
    }

    /// `path` answers with `reply` from now on.
    pub fn set(&self, path: &str, reply: Reply) {
        self.routes.lock().unwrap().insert(path.into(), vec![reply]);
    }

    /// `path` answers with these in turn, the last one from then on.
    pub fn set_turns(&self, path: &str, replies: Vec<Reply>) {
        self.routes.lock().unwrap().insert(path.into(), replies);
    }

    /// The requests so far.
    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Server {
    /// The port closes: a request after this finds no server.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.base.rsplit('/').next().unwrap());
        if let Some(accepting) = self.accepting.take() {
            let _ = accepting.join();
        }
    }
}

/// One request, one answer, then the connection closes; `true` if the
/// answer went out whole.
fn serve(stream: &mut (impl Read + Write), routes: &Routes, requests: &Mutex<Vec<Request>>) -> bool {
    let mut reader = BufReader::new(&mut *stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return false;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return false;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    drop(reader);
    let request = Request { path: path.clone(), headers };
    let from = request.header("range").and_then(|r| r.strip_prefix("bytes=")?.strip_suffix('-')?.parse::<usize>().ok());
    requests.lock().unwrap().push(request);
    let reply = {
        let mut routes = routes.lock().unwrap();
        match routes.get_mut(&path) {
            Some(turns) if turns.len() > 1 => Some(turns.remove(0)),
            Some(turns) => turns.first().cloned(),
            None => None,
        }
    };
    let reply = reply.unwrap_or_else(|| Reply::status(404, "{\"message\":\"Not Found\"}"));
    let (status, body, mut headers) = match from {
        Some(from) if reply.ranges && reply.status == 200 && from < reply.body.len() => {
            let range = format!("bytes {from}-{}/{}", reply.body.len() - 1, reply.body.len());
            (206, &reply.body[from..], vec![("Content-Range".to_string(), range)])
        }
        _ => (reply.status, &reply.body[..], Vec::new()),
    };
    headers.extend(reply.headers.iter().cloned());
    let mut head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    for (name, value) in &headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    if stream.write_all(head.as_bytes()).is_err() {
        return false;
    }
    let _ = stream.flush();
    let sent = reply.cut.map_or(body.len(), |cut| cut.min(body.len()));
    let at = reply.gate.as_ref().map_or(sent, |(at, _)| (*at).min(sent));
    let mut whole = stream.write_all(&body[..at]).is_ok() && stream.flush().is_ok();
    if let Some((_, gate)) = &reply.gate {
        gate.wait_open();
        whole = whole && stream.write_all(&body[at..sent]).is_ok() && stream.flush().is_ok();
        gate.sent();
    }
    whole && sent == body.len()
}

//! Finding Windows PCs the way Windows finds them: WS-Discovery (a SOAP
//! "Probe" sent to 239.255.255.250:3702, answered by "ProbeMatches"), then
//! each computer's name from its metadata (a WS-Transfer "Get" over HTTP,
//! answered with `<pub:Computer>NAME/Workgroup:…</pub:Computer>`). Samba
//! servers announce themselves so too (wsdd). Only `std`: the Linux
//! backend uses it (Windows asks its own Function Discovery), and it is
//! tested everywhere against a computer of its own on 127.0.0.1.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

/// Where probes go.
pub(crate) const MULTICAST: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 3702);
/// The most an answer of a computer is read of.
const MOST: u64 = 1 << 20;

/// A computer found: its name, and where it is (its IPv4 address, if it
/// gave one: a name like `BUERO-PC` is not always resolved).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Computer {
    pub name: String,
    pub host: Option<String>,
}

/// Sends the probe to `to` (twice, as UDP may lose it) from a socket on
/// `bind`, gathers the computers that answer within `wait` and asks them
/// for their names, all at once, each for at most `wait`.
pub(crate) fn computers(bind: Ipv4Addr, to: SocketAddrV4, wait: Duration) -> io::Result<Vec<Computer>> {
    let socket = UdpSocket::bind((bind, 0))?;
    let id = message_id(random());
    let probe = probe(&id);
    socket.send_to(probe.as_bytes(), to)?;
    socket.send_to(probe.as_bytes(), to)?;
    let mut found: Vec<Match> = Vec::new();
    let mut buffer = vec![0; 65536];
    let until = Instant::now() + wait;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        socket.set_read_timeout(Some(left))?;
        match socket.recv_from(&mut buffer) {
            Ok((size, _)) => {
                for answer in matches(&String::from_utf8_lossy(&buffer[..size]), &id) {
                    if !found.iter().any(|f| f.endpoint == answer.endpoint) {
                        found.push(answer);
                    }
                }
            }
            // The time is up – or nearly: timers may end early.
            Err(err) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            // Windows says so of an ICMP "unreachable" from an earlier send.
            Err(err) if err.kind() == io::ErrorKind::ConnectionReset => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(std::thread::scope(|scope| {
        let asked: Vec<_> = found
            .iter()
            .map(|answer| scope.spawn(move || Some(Computer { name: name_of(answer, wait)?, host: host_of(&answer.address) })))
            .collect();
        asked.into_iter().filter_map(|asked| asked.join().ok().flatten()).collect()
    }))
}

/// The name of the computer that answered `answer`, asked over HTTP.
fn name_of(answer: &Match, wait: Duration) -> Option<String> {
    let (host, request) = get(answer, &message_id(random()))?;
    let address = with_port(&host).to_socket_addrs().ok()?.next()?;
    let mut stream = TcpStream::connect_timeout(&address, wait).ok()?;
    stream.set_read_timeout(Some(wait)).ok()?;
    stream.set_write_timeout(Some(wait)).ok()?;
    stream.write_all(&request).ok()?;
    // Up to the end ("Connection: close"), or as far as it came.
    let mut response = Vec::new();
    let _ = stream.take(MOST).read_to_end(&mut response);
    computer_name(&String::from_utf8_lossy(&http_body(&response)?))
}

/// 16 bytes no other probe has: from the keys the standard library seeds
/// its hash maps with at random.
fn random() -> [u8; 16] {
    use std::hash::{BuildHasher, Hasher};
    let half = || {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(Instant::now().elapsed().as_nanos());
        hasher.finish().to_le_bytes()
    };
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&half());
    bytes[8..].copy_from_slice(&half());
    bytes
}

/// `host` with port 80 where it names none (`192.168.1.20`, `[fe80::1]`).
fn with_port(host: &str) -> String {
    let after_address = host.rsplit(']').next().unwrap_or(host);
    if after_address.contains(':') { host.to_string() } else { format!("{host}:80") }
}

/// The IPv4 address or name in an `http://` address, without the port;
/// not an IPv6 one.
fn host_of(address: &str) -> Option<String> {
    let rest = address.strip_prefix("http://")?;
    let host = rest.split('/').next()?;
    let host = host.split(':').next()?;
    (!host.is_empty() && !host.starts_with('[')).then(|| host.to_string())
}

/// A message id: `urn:uuid:` and 16 random bytes in the usual groups.
pub(crate) fn message_id(random: [u8; 16]) -> String {
    let hex: String = random.iter().map(|b| format!("{b:02x}")).collect();
    format!("urn:uuid:{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// The probe for computers.
pub(crate) fn probe(id: &str) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope" "#,
            r#"xmlns:wsa="http://schemas.xmlsoap.org/ws/2004/08/addressing" "#,
            r#"xmlns:wsd="http://schemas.xmlsoap.org/ws/2005/04/discovery" "#,
            r#"xmlns:wsdp="http://schemas.xmlsoap.org/ws/2006/02/devprof" "#,
            r#"xmlns:pub="http://schemas.microsoft.com/windows/pub/2005/07">"#,
            "<soap:Header>",
            "<wsa:To>urn:schemas-xmlsoap-org:ws:2005:04:discovery</wsa:To>",
            "<wsa:Action>http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</wsa:Action>",
            "<wsa:MessageID>{id}</wsa:MessageID>",
            "</soap:Header>",
            "<soap:Body><wsd:Probe><wsd:Types>wsdp:Device pub:Computer</wsd:Types></wsd:Probe></soap:Body>",
            "</soap:Envelope>"
        ),
        id = id
    )
}

/// A computer that answered a probe: its endpoint (`urn:uuid:…`) and where
/// its metadata is (`http://192.168.1.20:5357/…`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Match {
    pub endpoint: String,
    pub address: String,
}

/// The computers in an answer to the probe `id` (`ProbeMatches` naming it
/// in `RelatesTo`, with `pub:Computer` among the types and an HTTP
/// address – IPv4 rather than IPv6, whose link-local ones carry a zone).
pub(crate) fn matches(xml: &str, id: &str) -> Vec<Match> {
    if !elements(xml, "RelatesTo").iter().any(|r| r.trim() == id) {
        return Vec::new();
    }
    elements(xml, "ProbeMatch")
        .into_iter()
        .filter(|m| elements(m, "Types").iter().any(|t| t.split_whitespace().any(|kind| kind.ends_with(":Computer"))))
        .filter_map(|m| {
            let endpoint = elements(m, "Address").first()?.trim().to_string();
            let http: Vec<&str> = elements(m, "XAddrs").first()?.split_whitespace().filter(|a| a.starts_with("http://")).collect();
            let address = http.iter().find(|a| !a.starts_with("http://[")).or(http.first())?.to_string();
            Some(Match { endpoint, address })
        })
        .collect()
}

/// The HTTP request for a computer's metadata: host and path taken from
/// its address. `None` for an address that is no `http://host[:port]/…`.
pub(crate) fn get(found: &Match, id: &str) -> Option<(String, Vec<u8>)> {
    let rest = found.address.strip_prefix("http://")?;
    let (host, path) = rest.split_once('/').map_or((rest, "/".to_string()), |(host, path)| (host, format!("/{path}")));
    if host.is_empty() {
        return None;
    }
    let body = format!(
        concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope" "#,
            r#"xmlns:wsa="http://schemas.xmlsoap.org/ws/2004/08/addressing">"#,
            "<soap:Header>",
            "<wsa:To>{to}</wsa:To>",
            "<wsa:Action>http://schemas.xmlsoap.org/ws/2004/09/transfer/Get</wsa:Action>",
            "<wsa:MessageID>{id}</wsa:MessageID>",
            "<wsa:ReplyTo><wsa:Address>http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</wsa:Address></wsa:ReplyTo>",
            "</soap:Header>",
            "<soap:Body/>",
            "</soap:Envelope>"
        ),
        to = found.endpoint,
        id = id
    );
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\nUser-Agent: wsd\r\n\r\n",
        body.len()
    );
    Some((host.to_string(), [head.into_bytes(), body.into_bytes()].concat()))
}

/// The body of an HTTP response (`Content-Length`, chunked, or up to the
/// end), if it says 200.
pub(crate) fn http_body(response: &[u8]) -> Option<Vec<u8>> {
    let split = response.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&response[..split]).ok()?;
    let body = &response[split + 4..];
    let mut lines = head.lines();
    if lines.next()?.split_whitespace().nth(1)? != "200" {
        return None;
    }
    let header = |name: &str| {
        head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim().eq_ignore_ascii_case(name).then(|| value.trim().to_string())
        })
    };
    if header("Transfer-Encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        let mut out = Vec::new();
        let mut rest = body;
        loop {
            let end = rest.windows(2).position(|w| w == b"\r\n")?;
            let size = usize::from_str_radix(std::str::from_utf8(&rest[..end]).ok()?.split(';').next()?.trim(), 16).ok()?;
            rest = &rest[end + 2..];
            if size == 0 {
                return Some(out);
            }
            out.extend_from_slice(rest.get(..size)?);
            rest = rest.get(size + 2..)?;
        }
    }
    match header("Content-Length").and_then(|v| v.parse::<usize>().ok()) {
        Some(length) => body.get(..length).map(<[u8]>::to_vec),
        None => Some(body.to_vec()),
    }
}

/// The computer's name in its metadata: `NAME` of `NAME/Workgroup:…`.
pub(crate) fn computer_name(xml: &str) -> Option<String> {
    let text = elements(xml, "Computer").into_iter().next()?;
    let name = unescape_xml(text.split('/').next()?.trim());
    (!name.is_empty()).then_some(name)
}

/// The insides of the elements named `local` (with any prefix, or none), in
/// order; nested ones of the same name are not looked into.
fn elements<'a>(xml: &'a str, local: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('>') else { break };
        let tag = &rest[..close];
        let name = tag.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        let is_it = name.rsplit(':').next() == Some(local) && !tag.starts_with(['/', '?', '!']);
        rest = &rest[close + 1..];
        if !is_it || tag.ends_with('/') {
            continue;
        }
        let end = format!("</{name}>");
        let Some(at) = rest.find(&end) else { break };
        found.push(&rest[..at]);
        rest = &rest[at + end.len()..];
    }
    found
}

fn unescape_xml(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "urn:uuid:01234567-89ab-cdef-0123-456789abcdef";

    #[test]
    fn the_probe() {
        assert_eq!(message_id([0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]), ID);
        let probe = probe(ID);
        assert!(probe.contains("<wsa:MessageID>urn:uuid:01234567-89ab-cdef-0123-456789abcdef</wsa:MessageID>"));
        assert!(probe.contains("<wsd:Types>wsdp:Device pub:Computer</wsd:Types>"));
        assert_eq!(elements(&probe, "Action"), ["http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe"]);
        assert_eq!(MULTICAST.to_string(), "239.255.255.250:3702");
    }

    /// As a Windows PC answers (shortened), and a printer that is no computer.
    #[test]
    fn answers_to_the_probe() {
        let answer = format!(
            r#"<?xml version="1.0" encoding="utf-8" ?><soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope" xmlns:wsa="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:wsd="http://schemas.xmlsoap.org/ws/2005/04/discovery"><soap:Header><wsa:To>http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</wsa:To><wsa:Action>http://schemas.xmlsoap.org/ws/2005/04/discovery/ProbeMatches</wsa:Action><wsa:MessageID>urn:uuid:aaaa</wsa:MessageID><wsa:RelatesTo>{ID}</wsa:RelatesTo><wsd:AppSequence InstanceId="17" MessageNumber="3"/></soap:Header><soap:Body><wsd:ProbeMatches><wsd:ProbeMatch><wsa:EndpointReference><wsa:Address>urn:uuid:6b9d1f8e-0000-1111-2222-333344445555</wsa:Address></wsa:EndpointReference><wsd:Types>wsdp:Device pub:Computer</wsd:Types><wsd:XAddrs>http://[fe80::1%eth0]:5357/6b9d1f8e http://192.168.1.20:5357/6b9d1f8e-0000-1111-2222-333344445555/</wsd:XAddrs><wsd:MetadataVersion>2</wsd:MetadataVersion></wsd:ProbeMatch><wsd:ProbeMatch><wsa:EndpointReference><wsa:Address>urn:uuid:printer</wsa:Address></wsa:EndpointReference><wsd:Types>wsdp:Device wprt:PrintDeviceType</wsd:Types><wsd:XAddrs>http://192.168.1.30:80/wsd</wsd:XAddrs></wsd:ProbeMatch></wsd:ProbeMatches></soap:Body></soap:Envelope>"#
        );
        let found = matches(&answer, ID);
        assert_eq!(
            found,
            [Match {
                endpoint: "urn:uuid:6b9d1f8e-0000-1111-2222-333344445555".into(),
                address: "http://192.168.1.20:5357/6b9d1f8e-0000-1111-2222-333344445555/".into()
            }]
        );
        // An answer to another probe is not ours.
        assert!(matches(&answer, "urn:uuid:other").is_empty());
        let (host, request) = get(&found[0], "urn:uuid:bbbb").unwrap();
        assert_eq!(host, "192.168.1.20:5357");
        let request = String::from_utf8(request).unwrap();
        assert!(
            request.starts_with("POST /6b9d1f8e-0000-1111-2222-333344445555/ HTTP/1.1\r\nHost: 192.168.1.20:5357\r\n"),
            "{request}"
        );
        let (head, body) = request.split_once("\r\n\r\n").unwrap();
        assert!(head.contains(&format!("Content-Length: {}\r\n", body.len())));
        assert_eq!(elements(body, "To"), ["urn:uuid:6b9d1f8e-0000-1111-2222-333344445555"]);
        assert_eq!(get(&Match { endpoint: "x".into(), address: "http:///x".into() }, "y"), None);
    }

    #[test]
    fn the_name_in_the_metadata() {
        let metadata = r#"<soap:Envelope><soap:Body><wsx:Metadata><wsx:MetadataSection Dialect="http://schemas.xmlsoap.org/ws/2006/02/devprof/Relationship"><wsdp:Relationship><wsdp:Host><wsdp:Types>pub:Computer</wsdp:Types><pub:Computer>BUERO-PC/Workgroup:WORKGROUP</pub:Computer></wsdp:Host></wsdp:Relationship></wsx:MetadataSection></wsx:Metadata></soap:Body></soap:Envelope>"#;
        assert_eq!(computer_name(metadata), Some("BUERO-PC".into()));
        assert_eq!(computer_name("<a:Computer>R&amp;D/Domain:firma</a:Computer>"), Some("R&D".into()));
        assert_eq!(computer_name("<pub:Computer>/Workgroup:X</pub:Computer>"), None);
        assert_eq!(computer_name("<Types>pub:Computer</Types>"), None);
    }

    #[test]
    fn addresses() {
        assert_eq!(with_port("192.168.1.20:5357"), "192.168.1.20:5357");
        assert_eq!(with_port("192.168.1.20"), "192.168.1.20:80");
        assert_eq!(with_port("[fe80::1]"), "[fe80::1]:80");
        assert_eq!(with_port("[fe80::1]:5357"), "[fe80::1]:5357");
        assert_eq!(host_of("http://192.168.1.20:5357/x/"), Some("192.168.1.20".into()));
        assert_eq!(host_of("http://nas/x"), Some("nas".into()));
        assert_eq!(host_of("http://[fe80::1%eth0]:5357/x"), None);
        assert_eq!(host_of("https://192.168.1.20/"), None);
        assert_ne!(random(), random());
    }

    /// A computer of its own on 127.0.0.1: answers the probe (and once to
    /// another), and tells its name over HTTP – chunked, as Windows does.
    #[test]
    fn a_computer_is_found_and_named() {
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let http = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (udp_port, http_port) = (udp.local_addr().unwrap().port(), http.local_addr().unwrap().port());
        let computer = std::thread::spawn(move || {
            let mut buffer = vec![0; 65536];
            let mut probes = Vec::new();
            udp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            for _ in 0..2 {
                let (size, from) = udp.recv_from(&mut buffer).unwrap();
                let probe = String::from_utf8_lossy(&buffer[..size]).into_owned();
                let id = elements(&probe, "MessageID")[0].to_string();
                let answer = |relates: &str| {
                    format!(
                        "<s:Envelope><s:Header><a:RelatesTo>{relates}</a:RelatesTo></s:Header><s:Body><d:ProbeMatches><d:ProbeMatch><a:EndpointReference><a:Address>urn:uuid:buero</a:Address></a:EndpointReference><d:Types>wsdp:Device pub:Computer</d:Types><d:XAddrs>http://127.0.0.1:{http_port}/buero</d:XAddrs></d:ProbeMatch></d:ProbeMatches></s:Body></s:Envelope>"
                    )
                };
                udp.send_to(answer("urn:uuid:another").as_bytes(), from).unwrap();
                udp.send_to(answer(&id).as_bytes(), from).unwrap();
                probes.push(id);
            }
            let (mut stream, _) = http.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            while !String::from_utf8_lossy(&request).contains("</soap:Envelope>") {
                let size = stream.read(&mut chunk).unwrap();
                assert_ne!(size, 0, "request cut short");
                request.extend_from_slice(&chunk[..size]);
            }
            let metadata = "<s:Envelope><s:Body><wsx:Metadata><wsdp:Host><pub:Computer>BUERO-PC/Workgroup:WORKGROUP</pub:Computer></wsdp:Host></wsx:Metadata></s:Body></s:Envelope>";
            let (first, second) = metadata.split_at(40);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{first}\r\n{:x}\r\n{second}\r\n0\r\n\r\n",
                first.len(),
                second.len()
            )
            .unwrap();
            (probes, String::from_utf8(request).unwrap())
        });
        let found = computers(Ipv4Addr::LOCALHOST, SocketAddrV4::new(Ipv4Addr::LOCALHOST, udp_port), Duration::from_secs(2)).unwrap();
        assert_eq!(found, [Computer { name: "BUERO-PC".into(), host: Some("127.0.0.1".into()) }]);
        let (probes, request) = computer.join().unwrap();
        assert_eq!(probes[0], probes[1], "the same probe twice");
        assert!(request.starts_with(&format!("POST /buero HTTP/1.1\r\nHost: 127.0.0.1:{http_port}\r\n")), "{request}");
        assert_eq!(elements(&request, "To"), ["urn:uuid:buero"]);
        assert_ne!(elements(&request, "MessageID"), [probes[0].as_str()]);
    }

    /// Nobody answers: nothing, after the wait.
    #[test]
    fn nobody_answers() {
        let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = silent.local_addr().unwrap().port();
        let started = Instant::now();
        let found = computers(Ipv4Addr::LOCALHOST, SocketAddrV4::new(Ipv4Addr::LOCALHOST, port), Duration::from_millis(300)).unwrap();
        assert!(found.is_empty());
        assert!(started.elapsed() >= Duration::from_millis(300));
        drop(silent);
    }

    #[test]
    fn http_answers() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml\r\nContent-Length: 5\r\n\r\nhello and more";
        assert_eq!(http_body(plain), Some(b"hello".to_vec()));
        let chunked = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n5\r\nhello\r\n6;x=y\r\n world\r\n0\r\n\r\n";
        assert_eq!(http_body(chunked), Some(b"hello world".to_vec()));
        assert_eq!(http_body(b"HTTP/1.1 200 OK\r\n\r\nto the end"), Some(b"to the end".to_vec()));
        assert_eq!(http_body(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"), None);
        assert_eq!(http_body(b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\nshort"), None);
        assert_eq!(http_body(b"no http"), None);
    }
}

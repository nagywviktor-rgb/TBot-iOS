use super::adapters::{allowed, physical_adapters, Adapter};
use super::tunnel::find;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};

const MAX_CLIENTS: usize = 96;
const REQUEST_LIMIT: Duration = Duration::from_secs(120);
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(7);
const DNS_IO_TIMEOUT: Duration = Duration::from_secs(7);
pub(crate) static LAN_AUTH: Lazy<String> =
    Lazy::new(|| format!("TBot-Lan {}", hex::encode(rand::random::<[u8; 16]>())));
const SLOW_ANSWER_HOSTS: [&str; 1] = ["www.filmparser.xyz"];
const SLOW_ANSWER_IDLE: Duration = Duration::from_secs(50);
static ADDED_SLOW_HOSTS: Lazy<Mutex<std::collections::HashSet<String>>> =
    Lazy::new(Default::default);
const MAX_ADDED_SLOW_HOSTS: usize = 32;

pub fn allow_slow_answers(host: &str) {
    add_slow_host(&mut ADDED_SLOW_HOSTS.lock(), host);
}

fn add_slow_host(added: &mut std::collections::HashSet<String>, host: &str) {
    let host = host.to_ascii_lowercase();
    if !host.is_empty()
        && !SLOW_ANSWER_HOSTS.contains(&host.as_str())
        && added.len() < MAX_ADDED_SLOW_HOSTS
    {
        added.insert(host);
    }
}

fn idle_limit(host: &str) -> Duration {
    let host = host.to_ascii_lowercase();
    if SLOW_ANSWER_HOSTS.contains(&host.as_str()) || ADDED_SLOW_HOSTS.lock().contains(&host) {
        SLOW_ANSWER_IDLE
    } else {
        IO_TIMEOUT
    }
}

pub struct RelayHandle {
    pub port: u16,
    pub interface: Adapter,
    alive: Arc<AtomicBool>,
    stop: watch::Sender<bool>,
}

impl RelayHandle {
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn close(&self) {
        self.alive.store(false, Ordering::SeqCst);
        let _ = self.stop.send_replace(true);
    }
}

impl Drop for RelayHandle {
    fn drop(&mut self) {
        self.close();
    }
}

struct Shared {
    adapter: Adapter,
    slots: Arc<Semaphore>,
    cache: Mutex<HashMap<String, (Vec<Ipv4Addr>, Instant)>>,
    lookups: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    preferred: AtomicUsize,
}

impl Shared {
    fn new(adapter: Adapter) -> Self {
        Shared {
            adapter,
            slots: Arc::new(Semaphore::new(MAX_CLIENTS)),
            cache: Mutex::new(HashMap::new()),
            lookups: Mutex::new(HashMap::new()),
            preferred: AtomicUsize::new(0),
        }
    }
}

pub fn validate_interface_id(id: &str) -> Result<(), String> {
    if id.len() > 128 || id.contains(['\r', '\n', '\0']) {
        return Err("Invalid physical adapter selection".into());
    }
    Ok(())
}

fn same_id(a: &str, b: &str) -> bool {
    a.trim_matches(['{', '}'])
        .eq_ignore_ascii_case(b.trim_matches(['{', '}']))
}

pub async fn start(
    interface_id: &str,
    on_exit: impl FnOnce() + Send + 'static,
) -> Result<RelayHandle, String> {
    validate_interface_id(interface_id)?;
    let all = tokio::task::spawn_blocking(physical_adapters)
        .await
        .map_err(|e| e.to_string())??;
    let selected = if interface_id.is_empty() {
        all.into_iter().next()
    } else {
        all.into_iter().find(|a| same_id(&a.id, interface_id))
    }
    .ok_or_else(|| "No active physical IPv4 adapter with a gateway".to_string())?;
    let socket = tokio::net::TcpSocket::new_v4().map_err(|e| e.to_string())?;
    socket
        .bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .map_err(|e| e.to_string())?;
    let listener = socket.listen(32).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let alive = Arc::new(AtomicBool::new(true));
    let (stop, stopped) = watch::channel(false);
    let shared = Arc::new(Shared::new(selected.clone()));
    tokio::spawn(accept_loop(
        listener,
        shared,
        stopped,
        alive.clone(),
        on_exit,
    ));
    Ok(RelayHandle {
        port,
        interface: selected,
        alive,
        stop,
    })
}

async fn accept_loop(
    listener: TcpListener,
    shared: Arc<Shared>,
    mut stopped: watch::Receiver<bool>,
    alive: Arc<AtomicBool>,
    on_exit: impl FnOnce(),
) {
    loop {
        let accepted = tokio::select! {
            _ = stopped.wait_for(|stop| *stop) => return,
            accepted = listener.accept() => accepted,
        };
        let client = match accepted {
            Ok((client, _)) => client,

            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                ) =>
            {
                continue
            }
            Err(_) => break,
        };
        let Ok(permit) = shared.slots.clone().try_acquire_owned() else {
            drop(client);
            continue;
        };
        let shared = shared.clone();
        let mut stop = stopped.clone();
        tokio::spawn(async move {
            let _permit = permit;
            tokio::select! {
                _ = stop.wait_for(|stop| *stop) => {}
                _ = handle(client, shared) => {}
            }
        });
    }
    if alive.swap(false, Ordering::SeqCst) {
        on_exit();
    }
}

fn io_error(message: &str) -> io::Error {
    io::Error::other(message.to_string())
}

async fn read_head<S: AsyncRead + Unpin>(
    stream: &mut S,
    timeout: Duration,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = find(&buffer, b"\r\n\r\n") {
            let rest = buffer.split_off(end + 4);
            return Ok((buffer, rest));
        }
        if buffer.len() >= 16384 {
            return Err(io_error("Header too large"));
        }
        let n = tokio::time::timeout(timeout, stream.read(&mut chunk))
            .await
            .map_err(|_| io_error("Timed out"))??;
        if n == 0 {
            return Err(io_error("Incomplete header"));
        }
        buffer.extend_from_slice(&chunk[..n]);
    }
}

fn pin_to_interface(_socket: &socket2::Socket, _index: u32) -> io::Result<()> {
    Err(io_error("Direct tunnel bypass requires Windows"))
}

fn destination_allowed(ip: Ipv4Addr, allow_lan: bool) -> bool {
    allowed(ip) && (allow_lan || !super::dns_guard::is_private(std::net::IpAddr::V4(ip)))
}

async fn connect_pinned(
    adapter: &Adapter,
    ip: Ipv4Addr,
    port: u16,
    allow_lan: bool,
    deadline: Instant,
) -> io::Result<TcpStream> {
    if Instant::now() >= deadline {
        return Err(io_error("Direct connection deadline expired"));
    }
    if !destination_allowed(ip, allow_lan) {
        return Err(io_error("Unsupported or synthetic destination address"));
    }
    let local: Ipv4Addr = adapter
        .address
        .parse()
        .map_err(|_| io_error("Invalid adapter address"))?;
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::STREAM,
        Some(socket2::Protocol::TCP),
    )?;
    pin_to_interface(&socket, adapter.index)?;
    socket.bind(&SocketAddrV4::new(local, 0).into())?;
    socket.set_nonblocking(true)?;
    let std_stream: std::net::TcpStream = socket.into();
    let socket = tokio::net::TcpSocket::from_std_stream(std_stream);
    let stream = tokio::time::timeout(
        CONNECT_TIMEOUT,
        socket.connect(SocketAddr::from((ip, port))),
    )
    .await
    .map_err(|_| io_error("Physical connection timed out"))??;
    match stream.local_addr()? {
        SocketAddr::V4(address) if *address.ip() == local => {}
        _ => return Err(io_error("Outgoing address verification failed")),
    }
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

pub fn dns_query(host: &str, id: [u8; 2]) -> io::Result<Vec<u8>> {
    let mut query = id.to_vec();
    query.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for part in host.split('.') {
        let label = part.as_bytes();
        if label.is_empty() || label.len() > 63 {
            return Err(io_error("Invalid hostname"));
        }
        query.push(label.len() as u8);
        query.extend_from_slice(label);
    }
    query.extend_from_slice(&[0, 0, 1, 0, 1]);
    Ok(query)
}

fn u16_at(b: &[u8], p: usize) -> io::Result<usize> {
    if p + 2 > b.len() {
        return Err(io_error("Invalid DNS response"));
    }
    Ok(((b[p] as usize) << 8) | b[p + 1] as usize)
}

fn name_end(b: &[u8], mut p: usize) -> io::Result<usize> {
    let mut count = 0;
    while p < b.len() && count < 128 {
        count += 1;
        let n = b[p] as usize;
        p += 1;
        if n == 0 {
            return Ok(p);
        }
        if n & 192 == 192 {
            if p >= b.len() {
                break;
            }
            return Ok(p + 1);
        }
        if n > 63 || p + n > b.len() {
            break;
        }
        p += n;
    }
    Err(io_error("Invalid DNS name"))
}

fn parse_dns_all(answer: &[u8], query: &[u8]) -> io::Result<Vec<Ipv4Addr>> {
    if query.len() < 12
        || answer.len() < 12
        || answer[0] != query[0]
        || answer[1] != query[1]
        || answer[2] & 128 == 0
        || answer[2] & 2 != 0
        || answer[3] & 15 != 0
    {
        return Err(io_error("DNS query failed"));
    }
    let questions = u16_at(answer, 4)?;
    let answers = u16_at(answer, 6)?;
    if questions != 1 {
        return Err(io_error("Invalid DNS question"));
    }
    let mut pos = name_end(answer, 12)? + 4;
    let query_end = name_end(query, 12)? + 4;
    if pos > answer.len()
        || query_end > query.len()
        || !answer[12..pos].eq_ignore_ascii_case(&query[12..query_end])
    {
        return Err(io_error("DNS question does not match request"));
    }
    let mut ips = Vec::new();
    for _ in 0..answers {
        pos = name_end(answer, pos)?;
        let kind = u16_at(answer, pos)?;
        let class = u16_at(answer, pos + 2)?;
        let length = u16_at(answer, pos + 8)?;
        pos += 10;
        if pos + length > answer.len() {
            return Err(io_error("Invalid DNS answer"));
        }
        if kind == 1 && class == 1 && length == 4 {
            let ip = Ipv4Addr::new(
                answer[pos],
                answer[pos + 1],
                answer[pos + 2],
                answer[pos + 3],
            );
            if allowed(ip) && !ips.contains(&ip) {
                ips.push(ip);
            }
        }
        pos += length;
    }
    if ips.is_empty() {
        return Err(io_error("No usable real IPv4 address returned"));
    }
    Ok(ips)
}

pub fn parse_dns(answer: &[u8], query: &[u8]) -> io::Result<Ipv4Addr> {
    parse_dns_all(answer, query).map(|ips| ips[0])
}

pub fn http_body(header: &str, mut data: Vec<u8>, complete: bool) -> io::Result<Option<Vec<u8>>> {
    let mut length: Option<usize> = None;
    let mut codings = Vec::new();
    for line in header
        .split('\n')
        .skip(1)
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.is_empty())
    {
        let (key, value) = line
            .split_once(':')
            .ok_or_else(|| io_error("Invalid response header"))?;
        if !valid_header_name(key) {
            return Err(io_error("Invalid response header"));
        }
        if key.eq_ignore_ascii_case("Transfer-Encoding") {
            codings.extend(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|value| !value.is_empty()),
            );
        } else if key.eq_ignore_ascii_case("Content-Length") {
            for part in value.split(',').map(str::trim) {
                if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(io_error("Invalid length"));
                }
                let parsed = part
                    .parse::<usize>()
                    .map_err(|_| io_error("Invalid length"))?;
                if length.is_some_and(|previous| previous != parsed) {
                    return Err(io_error("Conflicting response lengths"));
                }
                length = Some(parsed);
            }
        }
    }
    let chunked = codings.len() == 1 && codings[0].eq_ignore_ascii_case("chunked");
    if !codings.is_empty() && !chunked {
        return Err(io_error("Unsupported transfer encoding"));
    }
    if chunked {
        let mut out = Vec::new();
        let mut pos = 0;
        loop {
            let Some(line_end) = data[pos..].iter().position(|b| *b == b'\n') else {
                if data.len() - pos > 82 {
                    return Err(io_error("Invalid chunk"));
                }
                return if complete {
                    Err(io_error("Incomplete chunk"))
                } else {
                    Ok(None)
                };
            };
            let line: String =
                String::from_utf8_lossy(&data[pos..pos + line_end]).replace('\r', "");
            if line.len() > 81 {
                return Err(io_error("Invalid chunk"));
            }
            let length = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
                .map_err(|_| io_error("Invalid chunk"))?;
            let start = pos + line_end + 1;
            if length == 0 {
                return Ok(Some(out));
            }
            if length > 65536 - out.len() {
                return Err(io_error("DNS response too large"));
            }
            let end = start
                .checked_add(length)
                .and_then(|end| end.checked_add(2))
                .ok_or_else(|| io_error("Invalid chunk length"))?;
            if data.len() < end {
                return if complete {
                    Err(io_error("Incomplete body"))
                } else {
                    Ok(None)
                };
            }
            out.extend_from_slice(&data[start..start + length]);
            if &data[start + length..start + length + 2] != b"\r\n" {
                return Err(io_error("Invalid chunk terminator"));
            }
            pos = start + length + 2;
        }
    }
    let Some(length) = length.filter(|l| *l <= 65536) else {
        return Err(io_error("Unbounded DNS response"));
    };
    if data.len() >= length {
        data.truncate(length);
        return Ok(Some(data));
    }
    if complete {
        Err(io_error("Incomplete body"))
    } else {
        Ok(None)
    }
}

static TLS: Lazy<Option<Arc<rustls::ClientConfig>>> = Lazy::new(|| {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(windows_roots());
    if roots.is_empty() {
        return None;
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Some(Arc::new(config))
});

fn windows_roots() -> Vec<rustls::pki_types::CertificateDer<'static>> {
    Vec::new()
}

const RESOLVERS: [(Ipv4Addr, &str); 2] = [
    (Ipv4Addr::new(223, 5, 5, 5), "dns.alidns.com"),
    (Ipv4Addr::new(1, 1, 1, 1), "cloudflare-dns.com"),
];

async fn doh(
    adapter: &Adapter,
    resolver: Ipv4Addr,
    name: &str,
    query: &[u8],
    deadline: Instant,
) -> io::Result<Vec<Ipv4Addr>> {
    let config = TLS.clone().ok_or_else(|| io_error("No trusted roots"))?;
    let socket = connect_pinned(adapter, resolver, 443, false, deadline).await?;
    let server = rustls::pki_types::ServerName::try_from(name.to_string())
        .map_err(|_| io_error("Invalid resolver"))?;
    let mut tls = tokio::time::timeout(
        DNS_IO_TIMEOUT,
        tokio_rustls::TlsConnector::from(config).connect(server, socket),
    )
    .await
    .map_err(|_| io_error("DNS timed out"))??;
    let mut request = format!(
        "POST /dns-query HTTP/1.1\r\nHost: {name}\r\nContent-Type: application/dns-message\r\nAccept: application/dns-message\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        query.len()
    )
    .into_bytes();
    request.extend_from_slice(query);
    tokio::time::timeout(DNS_IO_TIMEOUT, async {
        tls.write_all(&request).await?;
        tls.flush().await
    })
    .await
    .map_err(|_| io_error("DNS timed out"))??;
    let (head, mut body) = read_head(&mut tls, DNS_IO_TIMEOUT).await?;
    let header = String::from_utf8_lossy(&head).to_string();
    if !header.starts_with("HTTP/1.1 200 ") && !header.starts_with("HTTP/1.0 200 ") {
        return Err(io_error("DNS resolver rejected request"));
    }
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(answer) = http_body(&header, body.clone(), false)? {
            return parse_dns_all(&answer, query);
        }
        let n = match tokio::time::timeout(DNS_IO_TIMEOUT, tls.read(&mut chunk)).await {
            Ok(Ok(n)) => n,
            Ok(Err(_)) => 0,
            Err(_) => return Err(io_error("DNS timed out")),
        };
        if n == 0 {
            return http_body(&header, body, true)?
                .map(|answer| parse_dns_all(&answer, query))
                .unwrap_or_else(|| Err(io_error("Incomplete body")));
        }
        body.extend_from_slice(&chunk[..n]);
        if body.len() > 70000 {
            return Err(io_error("DNS response too large"));
        }
    }
}

async fn resolve(
    shared: &Shared,
    host: &str,
    allow_lan: bool,
    deadline: Instant,
) -> io::Result<Ipv4Addr> {
    if let Ok(literal) = host.parse::<Ipv4Addr>() {
        if !destination_allowed(literal, allow_lan) {
            return Err(io_error("Unsupported destination address"));
        }
        return Ok(literal);
    }
    if host.starts_with('[') || host.parse::<std::net::IpAddr>().is_ok() {
        return Err(io_error("Unsupported destination address"));
    }

    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.len() > 253 || host == "localhost" || host.ends_with(".localhost") {
        return Err(io_error("Invalid destination hostname"));
    }
    let ips = lookup(shared, host, deadline, |index, query| async move {
        let (resolver, name) = RESOLVERS[index];
        doh(&shared.adapter, resolver, name, &query, deadline).await
    })
    .await?;
    ips.into_iter()
        .find(|ip| destination_allowed(*ip, allow_lan))
        .ok_or_else(|| io_error("Public destination resolved to a private or local address"))
}

fn cached(shared: &Shared, host: &str) -> Option<Vec<Ipv4Addr>> {
    shared
        .cache
        .lock()
        .get(host)
        .filter(|(_, until)| *until > Instant::now())
        .map(|(ips, _)| ips.clone())
}

struct LookupGuard<'a> {
    shared: &'a Shared,
    host: String,
    gate: Arc<tokio::sync::Mutex<()>>,
}

impl Drop for LookupGuard<'_> {
    fn drop(&mut self) {
        let mut lookups = self.shared.lookups.lock();

        if Arc::strong_count(&self.gate) == 2
            && lookups
                .get(&self.host)
                .is_some_and(|current| Arc::ptr_eq(current, &self.gate))
        {
            lookups.remove(&self.host);
        }
    }
}

async fn lookup<F, Fut>(
    shared: &Shared,
    host: String,
    deadline: Instant,
    ask: F,
) -> io::Result<Vec<Ipv4Addr>>
where
    F: Fn(usize, Vec<u8>) -> Fut,
    Fut: std::future::Future<Output = io::Result<Vec<Ipv4Addr>>>,
{
    if let Some(ips) = cached(shared, &host) {
        return Ok(ips);
    }
    let gate = shared
        .lookups
        .lock()
        .entry(host.clone())
        .or_default()
        .clone();
    let guard = LookupGuard {
        shared,
        host: host.clone(),
        gate,
    };
    let _turn =
        tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), guard.gate.lock())
            .await
            .map_err(|_| io_error("DNS timed out"))?;
    if let Some(ips) = cached(shared, &host) {
        return Ok(ips);
    }
    let query = dns_query(&host, rand::random())?;
    let first = shared.preferred.load(Ordering::Relaxed) % RESOLVERS.len();
    for index in (0..RESOLVERS.len()).map(|step| (first + step) % RESOLVERS.len()) {
        if let Ok(ips) = ask(index, query.clone()).await {
            shared.preferred.store(index, Ordering::Relaxed);
            let mut cache = shared.cache.lock();
            if cache.len() >= 256 {
                cache.clear();
            }
            cache.insert(
                host.clone(),
                (ips.clone(), Instant::now() + Duration::from_secs(30)),
            );
            return Ok(ips);
        }
    }
    Err(io_error(
        "Independent DNS unavailable on selected physical interface",
    ))
}

struct Target {
    tunnel: bool,
    method: String,
    url: url::Url,
}

fn valid_header_name(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c))
}

fn parse_request_line(header: &str) -> io::Result<Target> {
    let line = header
        .split_once("\r\n")
        .map(|(line, _)| line)
        .unwrap_or(header);
    if line.contains('\r') || line.contains('\n') {
        return Err(io_error("Invalid proxy request"));
    }
    let first: Vec<&str> = line.split(' ').collect();
    if first.len() != 3
        || !first[2].starts_with("HTTP/1.")
        || first[0].is_empty()
        || first[0].bytes().any(|c| !c.is_ascii_uppercase())
    {
        return Err(io_error("Invalid proxy request"));
    }
    let tunnel = first[0] == "CONNECT";
    let text = if tunnel {
        format!("http://{}", first[1])
    } else {
        first[1].to_string()
    };
    let url = url::Url::parse(&text).map_err(|_| io_error("Invalid proxy destination"))?;
    if url.scheme() != "http"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none()
        || (tunnel && (url.path() != "/" || url.query().is_some()))
    {
        return Err(io_error("Invalid proxy destination"));
    }
    if url.port_or_known_default().unwrap_or(0) == 0 {
        return Err(io_error("Invalid proxy destination"));
    }
    Ok(Target {
        tunnel,
        method: first[0].to_string(),
        url,
    })
}

fn request_allows_lan(head: &[u8]) -> bool {
    let mut rest = head;
    let mut first = true;
    loop {
        let (line, more) = match find(rest, b"\r\n") {
            Some(end) => (&rest[..end], Some(&rest[end + 2..])),
            None => (rest, None),
        };
        if !first {
            if line.is_empty() {
                break;
            }
            if !line.contains(&b'\r') && !line.contains(&b'\n') {
                if let Some(colon) = line.iter().position(|&b| b == b':') {
                    if line[..colon].eq_ignore_ascii_case(b"proxy-authorization") {
                        if let Ok(value) = std::str::from_utf8(&line[colon + 1..]).map(str::trim) {
                            use subtle::ConstantTimeEq;
                            let expected = LAN_AUTH.as_bytes();
                            if value.len() == expected.len()
                                && bool::from(value.as_bytes().ct_eq(expected))
                            {
                                return true;
                            }
                        }
                    }
                }
            }
        }
        first = false;
        match more {
            Some(next) => rest = next,
            None => break,
        }
    }
    false
}

fn forwarded_request(head: &[u8], target: &Target) -> io::Result<Vec<u8>> {
    let url = &target.url;
    let authority = match url.port() {
        Some(port) => format!("{}:{port}", url.host_str().unwrap_or("")),
        None => url.host_str().unwrap_or("").to_string(),
    };
    let path = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_string(),
    };
    let mut out = format!(
        "{} {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n",
        target.method
    )
    .into_bytes();
    let mut lines = Vec::new();
    let mut rest = head;
    while let Some(end) = rest.windows(2).position(|pair| pair == b"\r\n") {
        lines.push(&rest[..end]);
        rest = &rest[end + 2..];
    }
    lines.push(rest);
    if lines
        .iter()
        .any(|line| line.contains(&b'\r') || line.contains(&b'\n'))
    {
        return Err(io_error("Invalid request header"));
    }
    for line in lines.into_iter().skip(1) {
        if line.is_empty() {
            continue;
        }
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            return Err(io_error("Invalid request header"));
        };
        let key = std::str::from_utf8(&line[..colon]).unwrap_or("");
        if !valid_header_name(key) {
            return Err(io_error("Invalid request header"));
        }
        if key.eq_ignore_ascii_case("Host")
            || key.eq_ignore_ascii_case("Connection")
            || key.len() >= 6 && key[..6].eq_ignore_ascii_case("Proxy-")
        {
            continue;
        }
        out.extend_from_slice(line);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    Ok(out)
}

async fn finish_connect<C, O>(
    client: &mut C,
    outgoing: &mut O,
    early: &[u8],
    established: &mut bool,
) -> io::Result<()>
where
    C: tokio::io::AsyncWrite + Unpin,
    O: tokio::io::AsyncWrite + Unpin,
{
    *established = true;
    client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;
    if !early.is_empty() {
        outgoing.write_all(early).await?;
    }
    Ok(())
}

async fn handle(mut client: TcpStream, shared: Arc<Shared>) {
    let deadline = Instant::now() + REQUEST_LIMIT;
    let mut established = false;

    let setup = async {
        let (head, early) = read_head(&mut client, IO_TIMEOUT).await?;
        let header = String::from_utf8_lossy(&head).to_string();
        let target = parse_request_line(&header)?;
        let allow_lan = request_allows_lan(&head);
        let host = target.url.host_str().unwrap_or("").to_string();
        let port = target.url.port_or_known_default().unwrap_or(80);
        let ip = resolve(&shared, &host, allow_lan, deadline).await?;
        let mut outgoing = connect_pinned(&shared.adapter, ip, port, allow_lan, deadline).await?;
        if target.tunnel {
            finish_connect(&mut client, &mut outgoing, &early, &mut established).await?;
        } else {
            let request = forwarded_request(&head, &target)?;
            outgoing.write_all(&request).await?;
            if !early.is_empty() {
                outgoing.write_all(&early).await?;
            }
        }
        Ok::<(TcpStream, Duration), io::Error>((outgoing, idle_limit(&host)))
    };
    let setup = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), setup).await;
    let Ok(Ok((mut outgoing, idle))) = setup else {
        if !established {
            let _ = client.write_all(b"HTTP/1.1 502 Direct connection unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
        }
        return;
    };

    let (client_read, client_write) = client.split();
    let (out_read, out_write) = outgoing.split();
    let activity = super::relay_idle::Activity::new(idle);
    tokio::join!(
        super::relay_idle::pump(client_read, out_write, activity.clone()),
        super::relay_idle::pump(out_read, client_write, activity),
    );
}

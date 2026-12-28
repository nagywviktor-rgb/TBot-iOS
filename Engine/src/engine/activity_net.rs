use super::Engine;
use futures::future::BoxFuture;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug)]
pub struct Tracker {
    pub host: String,
    pub port: u16,
}

pub fn trackers() -> Vec<Tracker> {
    [
        ("tracker.opentrackr.org", 1337),
        ("tracker.torrent.eu.org", 451),
        ("open.stealth.si", 80),
    ]
    .iter()
    .map(|(host, port)| Tracker {
        host: host.to_string(),
        port: *port,
    })
    .collect()
}

pub fn bootstrap() -> Vec<Tracker> {
    [
        ("router.bittorrent.com", 6881),
        ("router.utorrent.com", 6881),
        ("dht.transmissionbt.com", 6881),
    ]
    .iter()
    .map(|(host, port)| Tracker {
        host: host.to_string(),
        port: *port,
    })
    .collect()
}

pub const ABORTED: &str = "This operation was aborted";

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn hex40(hash: &str) -> bool {
    hash.len() == 40
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn public_ipv4(ip: &str) -> bool {
    let parts: Vec<&str> = ip.split('.').collect();
    if parts.len() != 4
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    let n: Vec<u64> = parts
        .iter()
        .map(|p| p.parse::<u64>().unwrap_or(u64::MAX))
        .collect();
    let (a, b, c) = (n[0], n[1], n[2]);
    n.iter().all(|v| *v <= 255)
        && a > 0
        && a < 224
        && a != 10
        && a != 127
        && !(a == 100 && (64..=127).contains(&b))
        && !(a == 169 && b == 254)
        && !(a == 172 && (16..=31).contains(&b))
        && !(a == 192 && (b == 168 || (b == 0 && (c == 0 || c == 2))))
        && !(a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
        && !(a == 203 && b == 0 && c == 113)
}

pub type Resolver = Arc<
    dyn Fn(String, u64, CancellationToken) -> BoxFuture<'static, Result<String, String>>
        + Send
        + Sync,
>;
pub type Accept = Arc<dyn Fn(&[u8]) -> Result<bool, String> + Send + Sync>;
pub type Exchanger = Arc<
    dyn Fn(
            String,
            u16,
            Vec<u8>,
            Accept,
            CancellationToken,
            u64,
        ) -> BoxFuture<'static, Result<Vec<u8>, String>>
        + Send
        + Sync,
>;

type DnsAnswers = HashMap<String, (Result<String, String>, Instant)>;
static DNS_CACHE: Lazy<Mutex<DnsAnswers>> = Lazy::new(Default::default);
static SYSTEM_LOOKUPS: Lazy<Arc<tokio::sync::Semaphore>> =
    Lazy::new(|| Arc::new(tokio::sync::Semaphore::new(2)));
const CLOSING: &str = "TBot is closing.";

fn cache_for(answer: &Result<String, String>, cancelled: bool) -> Option<Duration> {
    match answer {
        Ok(_) => Some(Duration::from_secs(300)),
        Err(error) if cancelled || error == ABORTED || error == CLOSING => None,
        Err(_) => Some(Duration::from_secs(30)),
    }
}

pub async fn resolve_public(
    engine: Weak<Engine>,
    host: String,
    ms: u64,
    token: CancellationToken,
) -> Result<String, String> {
    if token.is_cancelled() {
        return Err(ABORTED.into());
    }
    if let Some((answer, until)) = DNS_CACHE.lock().get(&host).cloned() {
        if until > Instant::now() {
            return answer;
        }
    }
    let answer = resolve_uncached(engine, &host, ms, &token).await;
    if let Some(keep) = cache_for(&answer, token.is_cancelled()) {
        DNS_CACHE
            .lock()
            .insert(host, (answer.clone(), Instant::now() + keep));
    }
    answer
}

async fn resolve_uncached(
    engine: Weak<Engine>,
    host: &str,
    ms: u64,
    token: &CancellationToken,
) -> Result<String, String> {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut address = None;
    let name = format!("{host}:0");
    let lookup = async {
        let permit = SYSTEM_LOOKUPS.clone().acquire_owned().await.ok()?;
        let addrs = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            std::net::ToSocketAddrs::to_socket_addrs(&name).map(Iterator::collect::<Vec<_>>)
        });
        addrs.await.ok()?.ok()
    };
    tokio::select! {
        _ = token.cancelled() => {}
        found = tokio::time::timeout(Duration::from_millis(ms.clamp(1, 500)), lookup) => {
            if let Ok(Some(addrs)) = found {
                let first = addrs.into_iter().find_map(|a| match a { SocketAddr::V4(v4) => Some(v4.ip().to_string()), _ => None });
                address = first.filter(|ip| public_ipv4(ip));
            }
        }
    }

    if address.is_none() {
        if token.is_cancelled() {
            return Err(ABORTED.into());
        }
        let engine = engine.upgrade().ok_or(CLOSING)?;
        let mut url =
            url::Url::parse("https://dns.google/resolve?type=A").map_err(|e| e.to_string())?;
        url.query_pairs_mut().append_pair("name", host);
        let remaining = end
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        let request = async {
            let client = engine
                .net
                .client_via(crate::engine::net::Route::Plain, &url)
                .await?;
            let reply = client
                .get(url.clone())
                .timeout(remaining)
                .send()
                .await
                .map_err(|e| e.to_string())?;

            if !reply.status().is_success() {
                return Err("Public DNS unavailable".to_string());
            }
            reply.json::<Value>().await.map_err(|e| e.to_string())
        };
        let body = tokio::select! {
            _ = token.cancelled() => return Err(ABORTED.into()),
            result = tokio::time::timeout(remaining, request) => result.map_err(|_| "The operation was aborted due to timeout".to_string())??,
        };
        address = google_public_a(&body);
    }
    address.ok_or_else(|| "No public tracker address".to_string())
}

fn google_public_a(body: &Value) -> Option<String> {
    if body.get("Status") != Some(&json!(0)) {
        return None;
    }
    body.get("Answer")?
        .as_array()?
        .iter()
        .find(|a| {
            a.get("type") == Some(&json!(1))
                && a.get("data")
                    .and_then(Value::as_str)
                    .is_some_and(public_ipv4)
        })
        .and_then(|a| a.get("data").and_then(Value::as_str).map(str::to_string))
}

pub async fn udp_exchange(
    address: String,
    port: u16,
    packet: Vec<u8>,
    accept: Accept,
    token: CancellationToken,
    timeout_ms: u64,
    allow_local: bool,
) -> Result<Vec<u8>, String> {
    if (!allow_local && !public_ipv4(&address)) || port == 0 {
        return Err("Invalid UDP endpoint".into());
    }
    let ip: std::net::Ipv4Addr = address
        .parse()
        .map_err(|_| "Invalid UDP endpoint".to_string())?;
    let remote = SocketAddr::from((ip, port));
    if token.is_cancelled() {
        return Err("Cancelled".into());
    }
    let work = async {
        let socket = tokio::net::UdpSocket::bind("0.0.0.0:0")
            .await
            .map_err(|e| e.to_string())?;
        socket
            .send_to(&packet, remote)
            .await
            .map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 65536];
        loop {
            let (len, from) = match socket.recv_from(&mut buf).await {
                Ok(v) => v,

                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                Err(e) => return Err(e.to_string()),
            };
            if from != remote || len > 16384 {
                continue;
            }
            let data = &buf[..len];
            if accept(data)? {
                return Ok(data.to_vec());
            }
        }
    };
    tokio::select! {
        _ = token.cancelled() => Err("Cancelled".into()),
        result = tokio::time::timeout(Duration::from_millis(timeout_ms.max(1)), work) => result.map_err(|_| "Lookup timed out".to_string())?,
    }
}

fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

fn scrape_accept(action: u32, transaction: [u8; 4], min: usize) -> Accept {
    Arc::new(move |data: &[u8]| {
        if data.len() < 8 || data[4..8] != transaction {
            return Ok(false);
        }
        if u32_at(data, 0) == 3 {
            return Err("Tracker rejected scrape".into());
        }
        Ok(u32_at(data, 0) == action && data.len() >= min)
    })
}

fn remaining_ms(end: Instant) -> u64 {
    (end.saturating_duration_since(Instant::now()).as_millis() as u64).max(1)
}

pub async fn scrape(
    tracker: &Tracker,
    hashes: &[String],
    token: CancellationToken,
    timeout_ms: u64,
    resolve: &Resolver,
    exchange: &Exchanger,
) -> Result<Vec<Value>, String> {
    if hashes.is_empty() || hashes.len() > 50 || hashes.iter().any(|h| !hex40(h)) {
        return Err("Invalid scrape batch".into());
    }
    let end = Instant::now() + Duration::from_millis(timeout_ms);
    let address = resolve(tracker.host.clone(), timeout_ms.min(1500), token.clone()).await?;
    let tx: [u8; 4] = rand::random();
    let mut connect = vec![0u8; 16];
    connect[..8].copy_from_slice(&0x41727101980u64.to_be_bytes());
    connect[12..16].copy_from_slice(&tx);
    let connected = exchange(
        address.clone(),
        tracker.port,
        connect,
        scrape_accept(0, tx, 16),
        token.clone(),
        remaining_ms(end),
    )
    .await?;
    if token.is_cancelled() {
        return Err(ABORTED.into());
    }
    let tx2: [u8; 4] = rand::random();
    let mut request = vec![0u8; 16 + 20 * hashes.len()];
    request[..8].copy_from_slice(&connected[8..16]);
    request[8..12].copy_from_slice(&2u32.to_be_bytes());
    request[12..16].copy_from_slice(&tx2);
    for (i, hash) in hashes.iter().enumerate() {
        let bytes = hex::decode(hash).map_err(|_| "Invalid scrape batch".to_string())?;
        request[16 + i * 20..36 + i * 20].copy_from_slice(&bytes);
    }
    let response = exchange(
        address,
        tracker.port,
        request,
        scrape_accept(2, tx2, 8 + 12 * hashes.len()),
        token,
        remaining_ms(end),
    )
    .await?;
    let checked_at = now_ms();
    Ok(hashes
        .iter()
        .enumerate()
        .map(|(i, hash)| {
            let seeders = u32_at(&response, 8 + i * 12) as u64;
            let leechers = u32_at(&response, 16 + i * 12) as u64;
            json!({ "hash": hash, "method": "tracker", "source": tracker.host, "seeders": seeders, "leechers": leechers, "total": seeders + leechers, "checkedAt": checked_at })
        })
        .collect())
}

#[derive(Clone, Debug, PartialEq)]
pub enum Bencode {
    Bytes(Vec<u8>),
    Int(i64),
    List(Vec<Bencode>),
    Dict(BTreeMap<Vec<u8>, Bencode>),
}

impl Bencode {
    pub fn str(s: &str) -> Self {
        Bencode::Bytes(s.as_bytes().to_vec())
    }
    pub fn get(&self, key: &str) -> Option<&Bencode> {
        match self {
            Bencode::Dict(map) => map.get(key.as_bytes()),
            _ => None,
        }
    }
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Bencode::Bytes(b) => Some(b),
            _ => None,
        }
    }
}

pub fn encode(value: &Bencode) -> Vec<u8> {
    let mut out = Vec::new();
    fn write(value: &Bencode, out: &mut Vec<u8>) {
        match value {
            Bencode::Bytes(b) => {
                out.extend_from_slice(b.len().to_string().as_bytes());
                out.push(b':');
                out.extend_from_slice(b);
            }
            Bencode::Int(n) => out.extend_from_slice(format!("i{n}e").as_bytes()),
            Bencode::List(items) => {
                out.push(b'l');
                items.iter().for_each(|i| write(i, out));
                out.push(b'e');
            }
            Bencode::Dict(map) => {
                out.push(b'd');
                for (k, v) in map {
                    write(&Bencode::Bytes(k.clone()), out);
                    write(v, out);
                }
                out.push(b'e');
            }
        }
    }
    write(value, &mut out);
    out
}

pub fn decode(data: &[u8]) -> Result<Bencode, String> {
    if data.len() > 16384 {
        return Err("Invalid DHT packet".into());
    }
    struct Reader<'a> {
        data: &'a [u8],
        pos: usize,
        nodes: usize,
    }
    fn find(data: &[u8], byte: u8, from: usize) -> Option<usize> {
        data.get(from..)?
            .iter()
            .position(|b| *b == byte)
            .map(|i| i + from)
    }
    impl Reader<'_> {
        fn read(&mut self, depth: usize) -> Result<Bencode, String> {
            self.nodes += 1;
            if depth > 12 || self.nodes > 2048 || self.pos >= self.data.len() {
                return Err("Invalid bencode".into());
            }
            let c = self.data[self.pos];
            self.pos += 1;
            if c == b'd' || c == b'l' {
                let mut list = Vec::new();
                let mut dict = BTreeMap::new();
                while self.data.get(self.pos) != Some(&b'e') {
                    if c == b'd' {
                        let key = match self.read(depth + 1)? {
                            Bencode::Bytes(k) if k.len() <= 100 => k,
                            _ => return Err("Invalid key".into()),
                        };
                        let value = self.read(depth + 1)?;
                        dict.insert(key, value);
                    } else {
                        list.push(self.read(depth + 1)?);
                    }
                }
                self.pos += 1;
                return Ok(if c == b'd' {
                    Bencode::Dict(dict)
                } else {
                    Bencode::List(list)
                });
            }
            if c == b'i' {
                let end = find(self.data, b'e', self.pos)
                    .filter(|end| end - self.pos <= 16)
                    .ok_or("Invalid integer")?;
                let text = std::str::from_utf8(&self.data[self.pos..end])
                    .map_err(|_| "Invalid integer")?;
                let digits = text.strip_prefix('-').unwrap_or(text);
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Err("Invalid integer".into());
                }
                self.pos = end + 1;
                return text
                    .parse::<i64>()
                    .map(Bencode::Int)
                    .map_err(|_| "Invalid integer".into());
            }
            self.pos -= 1;
            let end = find(self.data, b':', self.pos)
                .filter(|end| end - self.pos <= 5)
                .ok_or("Invalid string")?;
            let text = &self.data[self.pos..end];
            if text.is_empty() || !text.iter().all(|b| b.is_ascii_digit()) {
                return Err("Invalid length".into());
            }
            let len: usize = std::str::from_utf8(text)
                .unwrap_or("0")
                .parse()
                .map_err(|_| "Invalid length")?;
            self.pos = end + 1;
            if self.pos + len > self.data.len() {
                return Err("Truncated string".into());
            }
            let value = self.data[self.pos..self.pos + len].to_vec();
            self.pos += len;
            Ok(Bencode::Bytes(value))
        }
    }
    let mut reader = Reader {
        data,
        pos: 0,
        nodes: 0,
    };
    let result = reader.read(0)?;
    if reader.pos != data.len() {
        return Err("Trailing packet bytes".into());
    }
    Ok(result)
}

pub fn compact_peers(value: &[u8]) -> Option<(String, u16)> {
    if value.len() != 6 {
        return None;
    }
    let address = format!("{}.{}.{}.{}", value[0], value[1], value[2], value[3]);
    let port = u16::from_be_bytes([value[4], value[5]]);
    (public_ipv4(&address) && port != 0).then_some((address, port))
}

struct Node {
    address: String,
    port: u16,
    id: Option<Vec<u8>>,
}

pub struct DiscoverOptions {
    pub timeout_ms: u64,
    pub max_queries: usize,
    pub bootstrap: Vec<Tracker>,
}

pub async fn discover(
    hash: &str,
    token: CancellationToken,
    options: DiscoverOptions,
    resolve: &Resolver,
    exchange: &Exchanger,
) -> Result<Option<Value>, String> {
    if !hex40(hash) {
        return Err("Invalid torrent hash".into());
    }
    let end = Instant::now() + Duration::from_millis(options.timeout_ms);
    let target = hex::decode(hash).map_err(|_| "Invalid torrent hash".to_string())?;
    let id: [u8; 20] = rand::random();
    let mut seen: HashSet<String> = HashSet::new();
    let mut peers: HashSet<String> = HashSet::new();
    let mut queue: Vec<Node> = Vec::new();
    let mut queries = 0usize;
    let mut enqueue = |node: Node, queue: &mut Vec<Node>| {
        let key = format!("{}:{}", node.address, node.port);
        if !seen.contains(&key) && seen.len() < 256 {
            seen.insert(key);
            queue.push(node);
        }
    };
    let resolved = futures::future::join_all(options.bootstrap.iter().map(|node| {
        resolve(
            node.host.clone(),
            options.timeout_ms.min(1500),
            token.clone(),
        )
    }))
    .await;
    for (node, address) in options.bootstrap.iter().zip(resolved) {
        if let Ok(address) = address {
            enqueue(
                Node {
                    address,
                    port: node.port,
                    id: None,
                },
                &mut queue,
            );
        }
    }
    while !queue.is_empty()
        && Instant::now() < end
        && queries < options.max_queries
        && !token.is_cancelled()
    {
        queue.sort_by(|a, b| match (&a.id, &b.id) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, _) => std::cmp::Ordering::Less,
            (_, None) => std::cmp::Ordering::Greater,
            (Some(x), Some(y)) => x
                .iter()
                .zip(&target)
                .map(|(a, b)| a ^ b)
                .cmp(y.iter().zip(&target).map(|(a, b)| a ^ b)),
        });

        let take = 3.min(options.max_queries - queries).min(queue.len());
        let batch: Vec<Node> = queue.drain(..take).collect();
        queries += batch.len();
        let replies = futures::future::join_all(batch.iter().map(|node| {
            let tx: [u8; 4] = rand::random();
            let mut args = BTreeMap::new();
            args.insert(b"id".to_vec(), Bencode::Bytes(id.to_vec()));
            args.insert(b"info_hash".to_vec(), Bencode::Bytes(target.clone()));
            let mut query = BTreeMap::new();
            query.insert(b"t".to_vec(), Bencode::Bytes(tx.to_vec()));
            query.insert(b"y".to_vec(), Bencode::str("q"));
            query.insert(b"q".to_vec(), Bencode::str("get_peers"));
            query.insert(b"a".to_vec(), Bencode::Dict(args));
            let packet = encode(&Bencode::Dict(query));
            let accept: Accept = Arc::new(move |data: &[u8]| {
                Ok(decode(data).is_ok_and(|r| {
                    r.get("y").and_then(Bencode::bytes) == Some(b"r")
                        && r.get("t").and_then(Bencode::bytes) == Some(&tx[..])
                }))
            });
            exchange(
                node.address.clone(),
                node.port,
                packet,
                accept,
                token.clone(),
                remaining_ms(end).min(1200),
            )
        }))
        .await;
        for raw in replies.into_iter().flatten() {
            let Ok(reply) = decode(&raw) else { continue };
            let Some(r) = reply.get("r") else { continue };
            if !matches!(r, Bencode::Dict(_))
                || r.get("id").and_then(Bencode::bytes).map(<[u8]>::len) != Some(20)
            {
                continue;
            }
            if let Some(Bencode::List(values)) = r.get("values") {
                for value in values {
                    if let Some((address, port)) = value.bytes().and_then(compact_peers) {
                        peers.insert(format!("{address}:{port}"));
                    }
                }
            }
            if let Some(nodes) = r.get("nodes").and_then(Bencode::bytes) {
                if nodes.len() % 26 == 0 {
                    for chunk in nodes.chunks(26) {
                        if let Some((address, port)) = compact_peers(&chunk[20..26]) {
                            enqueue(
                                Node {
                                    address,
                                    port,
                                    id: Some(chunk[..20].to_vec()),
                                },
                                &mut queue,
                            );
                        }
                    }
                }
            }
        }
    }
    if token.is_cancelled() {
        return Err(ABORTED.into());
    }
    Ok((!peers.is_empty()).then(|| json!({ "hash": hash, "method": "discovery", "total": peers.len(), "approximate": true, "source": "DHT", "checkedAt": now_ms() })))
}

pub fn live(engine: Weak<Engine>) -> (Resolver, Exchanger) {
    let resolver: Resolver =
        Arc::new(move |host, ms, token| Box::pin(resolve_public(engine.clone(), host, ms, token)));
    let exchanger: Exchanger = Arc::new(|address, port, packet, accept, token, ms| {
        Box::pin(udp_exchange(
            address, port, packet, accept, token, ms, false,
        ))
    });
    (resolver, exchanger)
}

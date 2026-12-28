use base64::Engine as _;
use serde::Serialize;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Endpoint {
    #[serde(rename = "type")]
    pub kind: String,
    pub host: String,
    pub port: u16,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub pass: String,
}

impl Endpoint {
    pub fn relay(port: u16) -> Self {
        Endpoint {
            kind: "http".into(),
            host: "127.0.0.1".into(),
            port,
            user: String::new(),
            pass: String::new(),
        }
    }
}

pub struct Prefixed<S> {
    prefix: Vec<u8>,
    offset: usize,
    pub inner: S,
}

impl<S> Prefixed<S> {
    pub fn new(prefix: Vec<u8>, inner: S) -> Self {
        Prefixed {
            prefix,
            offset: 0,
            inner,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Prefixed<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.offset < self.prefix.len() {
            let n = (self.prefix.len() - self.offset).min(buf.remaining());
            let start = self.offset;
            buf.put_slice(&self.prefix[start..start + n]);
            self.offset += n;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Prefixed<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, data)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub type Tunnel = Prefixed<TcpStream>;

fn fail(message: &str) -> io::Error {
    io::Error::other(message.to_string())
}

pub fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn socks_reply_length(buffer: &[u8]) -> Result<Option<usize>, ()> {
    if buffer.len() < 4 {
        return Ok(None);
    }
    if buffer[0] != 5 || buffer[1] != 0 || buffer[2] != 0 {
        return Err(());
    }
    match buffer[3] {
        1 => Ok(Some(10)),
        4 => Ok(Some(22)),
        3 if buffer.len() >= 5 => Ok(Some(7 + buffer[4] as usize)),
        3 => Ok(None),
        _ => Err(()),
    }
}

async fn read_more(
    socket: &mut TcpStream,
    buffer: &mut Vec<u8>,
    limit: usize,
    closed: &str,
) -> io::Result<()> {
    let mut chunk = [0u8; 4096];
    let n = socket
        .read(&mut chunk)
        .await
        .map_err(|_| fail("Proxy connection failed"))?;
    if n == 0 {
        return Err(fail(closed));
    }
    buffer.extend_from_slice(&chunk[..n]);
    if buffer.len() > limit {
        return Err(fail("Proxy response too large"));
    }
    Ok(())
}

pub async fn open(route: &Endpoint, host: &str, port: u16) -> io::Result<Tunnel> {
    if !["http", "socks5"].contains(&route.kind.as_str())
        || route.host.is_empty()
        || route.port == 0
    {
        return Err(fail("Proxy unavailable"));
    }
    let mut socket = TcpStream::connect((
        route.host.trim_start_matches('[').trim_end_matches(']'),
        route.port,
    ))
    .await
    .map_err(|_| fail("Proxy connection failed"))?;
    let _ = socket.set_nodelay(true);
    let login = (!route.user.is_empty()).then_some((route.user.as_str(), route.pass.as_str()));
    const LIMIT: usize = 32768;
    if route.kind == "http" {
        let (status, rest) =
            http_connect(&mut socket, &format!("{host}:{port}"), login, LIMIT).await?;
        let ok = status.starts_with("HTTP/1.0 200") || status.starts_with("HTTP/1.1 200");

        if !ok || !matches!(status.as_bytes().get(12), None | Some(b' ') | Some(b'\r')) {
            return Err(fail("Proxy tunnel refused"));
        }
        return Ok(Prefixed::new(rest, socket));
    }
    let destination = host.trim_start_matches('[').trim_end_matches(']');
    let rest = socks5_connect(&mut socket, login, destination, port, LIMIT).await?;
    Ok(Prefixed::new(rest, socket))
}

async fn http_connect(
    socket: &mut TcpStream,
    authority: &str,
    auth: Option<(&str, &str)>,
    limit: usize,
) -> io::Result<(String, Vec<u8>)> {
    let auth = match auth {
        Some((user, pass)) => format!(
            "Proxy-Authorization: Basic {}\r\n",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
        ),
        None => String::new(),
    };
    socket
        .write_all(
            format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n{auth}\r\n").as_bytes(),
        )
        .await
        .map_err(|_| fail("Proxy connection failed"))?;
    let mut buffer = Vec::new();
    loop {
        if let Some(end) = find(&buffer, b"\r\n\r\n") {
            let line = find(&buffer, b"\r\n").unwrap_or(end);
            return Ok((
                String::from_utf8_lossy(&buffer[..line]).into_owned(),
                buffer[end + 4..].to_vec(),
            ));
        }
        read_more(socket, &mut buffer, limit, "Proxy closed connection").await?;
    }
}

async fn socks5_connect(
    socket: &mut TcpStream,
    creds: Option<(&str, &str)>,
    dest: &str,
    port: u16,
    limit: usize,
) -> io::Result<Vec<u8>> {
    let mut buffer = Vec::new();
    let greeting: &[u8] = if creds.is_none() {
        &[5, 1, 0]
    } else {
        &[5, 2, 0, 2]
    };
    socket
        .write_all(greeting)
        .await
        .map_err(|_| fail("Proxy connection failed"))?;
    while buffer.len() < 2 {
        read_more(socket, &mut buffer, limit, "Proxy closed connection").await?;
    }
    let method = buffer[1];
    if buffer[0] != 5 || ![0, 2].contains(&method) {
        return Err(fail("SOCKS authentication unavailable"));
    }
    buffer.drain(..2);
    if method == 2 {
        let (user, pass) = creds
            .map(|(user, pass)| (user.as_bytes(), pass.as_bytes()))
            .unwrap_or_default();
        if user.is_empty() || user.len() > 255 || pass.len() > 255 {
            return Err(fail("SOCKS credentials unavailable"));
        }
        let mut auth = vec![1, user.len() as u8];
        auth.extend_from_slice(user);
        auth.push(pass.len() as u8);
        auth.extend_from_slice(pass);
        socket
            .write_all(&auth)
            .await
            .map_err(|_| fail("Proxy connection failed"))?;
        while buffer.len() < 2 {
            read_more(socket, &mut buffer, limit, "Proxy closed connection").await?;
        }
        if buffer[0] != 1 || buffer[1] != 0 {
            return Err(fail("SOCKS authentication refused"));
        }
        buffer.drain(..2);
    }
    let connect = socks_connect_request(dest, port)?;
    socket
        .write_all(&connect)
        .await
        .map_err(|_| fail("Proxy connection failed"))?;
    loop {
        match socks_reply_length(&buffer) {
            Err(()) => return Err(fail("SOCKS tunnel refused")),
            Ok(Some(length)) if buffer.len() >= length => return Ok(buffer[length..].to_vec()),
            _ => read_more(socket, &mut buffer, limit, "Proxy closed connection").await?,
        }
    }
}

fn socks_connect_request(destination: &str, port: u16) -> io::Result<Vec<u8>> {
    let mut connect = vec![5, 1, 0];
    match destination.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            connect.push(1);
            connect.extend_from_slice(&ip.octets());
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            connect.push(4);
            connect.extend_from_slice(&ip.octets());
        }
        Err(_) => {
            let name = destination.as_bytes();
            if name.is_empty() || name.len() > 255 {
                return Err(fail("Destination invalid"));
            }
            connect.extend_from_slice(&[3, name.len() as u8]);
            connect.extend_from_slice(name);
        }
    }
    connect.extend_from_slice(&port.to_be_bytes());
    Ok(connect)
}

pub async fn probe_proxy(host: &str, port: u16, socks: bool, timeout: std::time::Duration) -> bool {
    const LIMIT: usize = 8192;
    let work = async {
        let Ok(mut socket) = TcpStream::connect((host, port)).await else {
            return false;
        };
        if !socks {
            return http_connect(&mut socket, "example.com:443", None, LIMIT)
                .await
                .is_ok_and(|(status, _)| {
                    let status = status.to_ascii_lowercase();
                    status == "http/1.0 200 connection established"
                        || status == "http/1.1 200 connection established"
                });
        }

        socks5_connect(&mut socket, None, "example.com", 443, LIMIT)
            .await
            .is_ok()
    };
    matches!(tokio::time::timeout(timeout, work).await, Ok(true))
}

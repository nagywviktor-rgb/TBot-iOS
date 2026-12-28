use super::tunnel::{self, Endpoint};
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Empty};
use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::HashSet;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};

pub type RouteFor = Arc<dyn Fn(&url::Url) -> Result<Endpoint, String> + Send + Sync>;
type Body = BoxBody<Bytes, hyper::Error>;

pub(crate) fn direct_endpoint() -> Endpoint {
    Endpoint {
        kind: "direct".into(),
        host: String::new(),
        port: 0,
        user: String::new(),
        pass: String::new(),
    }
}

async fn open_upstream(route: &Endpoint, host: &str, port: u16) -> std::io::Result<tunnel::Tunnel> {
    if route.kind == "public" {
        return super::server::connect_public(host, port).await;
    }
    if route.kind == "direct" {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let stream = tokio::net::TcpStream::connect((host, port)).await?;
        let _ = stream.set_nodelay(true);
        return Ok(tunnel::Prefixed::new(Vec::new(), stream));
    }
    tunnel::open(route, host, port).await
}

const IDLE: Duration = Duration::from_secs(60);

pub struct RouterHandle {
    pub port: u16,
    stop: watch::Sender<bool>,
}

impl RouterHandle {
    pub fn close(&self) {
        let _ = self.stop.send_replace(true);
    }
}

impl Drop for RouterHandle {
    fn drop(&mut self) {
        self.close();
    }
}

fn empty() -> Body {
    Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed()
}

fn status(code: StatusCode) -> Response<Body> {
    let mut response = Response::new(empty());
    *response.status_mut() = code;
    response.headers_mut().insert(
        http::header::CONNECTION,
        http::HeaderValue::from_static("close"),
    );
    response
}

pub fn end_to_end(headers: &http::HeaderMap) -> http::HeaderMap {
    let mut excluded: HashSet<String> = [
        "connection",
        "proxy-connection",
        "proxy-authorization",
        "proxy-authenticate",
        "keep-alive",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for value in headers.get_all(http::header::CONNECTION) {
        for token in value.to_str().unwrap_or("").split(',') {
            excluded.insert(token.trim().to_ascii_lowercase());
        }
    }
    let mut out = http::HeaderMap::new();
    for (name, value) in headers {
        if !excluded.contains(name.as_str()) {
            out.append(name.clone(), value.clone());
        }
    }
    out
}

static AUTHORITY: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^(?:\[[0-9a-f:]+\]|[a-z0-9._-]+):\d+$").unwrap());

pub async fn start(
    route_for: RouteFor,
    timeout: Duration,
    max_connections: usize,
) -> std::io::Result<RouterHandle> {
    let listener =
        tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await?;
    let port = listener.local_addr()?.port();
    let (stop, stopped) = watch::channel(false);
    let slots = Arc::new(Semaphore::new(max_connections));
    tokio::spawn(async move {
        let mut stopped_accept = stopped.clone();
        loop {
            let accepted = tokio::select! {
                _ = stopped_accept.wait_for(|s| *s) => return,
                accepted = listener.accept() => accepted,
            };
            let Ok((stream, _)) = accepted else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let route_for = route_for.clone();
            let mut stop = stopped.clone();
            let stop_for_tunnels = stopped.clone();
            tokio::spawn(async move {
                let permit = Arc::new(permit);
                let service = hyper::service::service_fn(move |request| {
                    let route_for = route_for.clone();
                    let stop = stop_for_tunnels.clone();
                    let permit = permit.clone();
                    async move {
                        Ok::<_, Infallible>(serve(request, route_for, timeout, stop, permit).await)
                    }
                });
                let connection = hyper::server::conn::http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(timeout.min(Duration::from_secs(15)))
                    .max_buf_size(16384)
                    .serve_connection(TokioIo::new(stream), service)
                    .with_upgrades();
                tokio::select! {
                    _ = stop.wait_for(|s| *s) => {}
                    _ = connection => {}
                }
            });
        }
    });
    Ok(RouterHandle { port, stop })
}

async fn serve(
    request: Request<Incoming>,
    route_for: RouteFor,
    timeout: Duration,
    stop: watch::Receiver<bool>,
    permit: Arc<OwnedSemaphorePermit>,
) -> Response<Body> {
    if request.method() == http::Method::CONNECT {
        return connect(request, route_for, timeout, stop, permit).await;
    }
    if request.headers().contains_key(http::header::UPGRADE) {
        return status(StatusCode::NOT_IMPLEMENTED);
    }
    let url = match url::Url::parse(&request.uri().to_string()) {
        Ok(url)
            if url.scheme() == "http"
                && url.username().is_empty()
                && url.password().is_none()
                && url.host_str().is_some() =>
        {
            url
        }
        _ => return status(StatusCode::BAD_REQUEST),
    };
    let route = match route_for(&url) {
        Ok(route) => route,
        Err(_) => return status(StatusCode::BAD_GATEWAY),
    };
    let host = url.host_str().unwrap_or("").to_string();
    let port = url.port_or_known_default().unwrap_or(80);
    let upstream_stop = stop.clone();
    let work = async {
        let tunnel = open_upstream(&route, &host, port).await.map_err(|_| ())?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tunnel))
            .await
            .map_err(|_| ())?;

        let mut stopping = upstream_stop.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = connection => {}
                _ = stopping.wait_for(|s| *s) => {}
            }
        });
        let (parts, body) = request.into_parts();
        let path = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_string(),
        };
        let mut outgoing = Request::builder()
            .method(parts.method)
            .uri(path)
            .body(body)
            .map_err(|_| ())?;
        *outgoing.headers_mut() = end_to_end(&parts.headers);
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.clone(),
        };
        if let Ok(value) = http::HeaderValue::from_str(&authority) {
            outgoing.headers_mut().insert(http::header::HOST, value);
        }
        sender.send_request(outgoing).await.map_err(|_| ())
    };
    let upstream = tokio::select! {
        result = tokio::time::timeout(timeout, work) => match result { Ok(Ok(response)) => response, _ => return status(StatusCode::BAD_GATEWAY) },
        _ = wait_stop(stop) => return status(StatusCode::BAD_GATEWAY),
    };
    let (parts, body) = upstream.into_parts();
    let mut response = Response::new(body.boxed());
    *response.status_mut() = parts.status;
    *response.headers_mut() = end_to_end(&parts.headers);
    response
}

async fn wait_stop(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

async fn connect(
    request: Request<Incoming>,
    route_for: RouteFor,
    timeout: Duration,
    stop: watch::Receiver<bool>,
    permit: Arc<OwnedSemaphorePermit>,
) -> Response<Body> {
    let authority = request
        .uri()
        .authority()
        .map(|a| a.as_str().to_string())
        .unwrap_or_default();
    if !AUTHORITY.is_match(&authority) {
        return status(StatusCode::BAD_REQUEST);
    }
    let url = match url::Url::parse(&format!("https://{authority}")) {
        Ok(url) if url.port_or_known_default().unwrap_or(0) != 0 => url,
        _ => return status(StatusCode::BAD_REQUEST),
    };
    let route = match route_for(&url) {
        Ok(route) => route,
        Err(_) => return status(StatusCode::BAD_GATEWAY),
    };
    let host = url.host_str().unwrap_or("").to_string();
    let port = url.port_or_known_default().unwrap_or(443);
    let mut stop_wait = stop.clone();
    let upstream = tokio::select! {
        result = tokio::time::timeout(timeout, open_upstream(&route, &host, port)) => match result { Ok(Ok(tunnel)) => tunnel, _ => return status(StatusCode::BAD_GATEWAY) },
        _ = stop_wait.wait_for(|s| *s) => return status(StatusCode::BAD_GATEWAY),
    };
    tokio::spawn(async move {
        let _permit = permit;
        let Ok(upgraded) = hyper::upgrade::on(request).await else {
            return;
        };
        let client = TokioIo::new(upgraded);
        tokio::select! {
            _ = wait_stop(stop) => {}
            _ = pipe(client, upstream) => {}
        }
    });
    Response::new(empty())
}

async fn pipe<A, B>(a: A, b: B)
where
    A: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    B: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut ar, mut aw) = tokio::io::split(a);
    let (mut br, mut bw) = tokio::io::split(b);

    let last_activity = Arc::new(parking_lot::Mutex::new(tokio::time::Instant::now()));
    let one = async {
        let mut buffer = vec![0u8; 16384];
        while let Ok(n) = ar.read(&mut buffer).await {
            if n == 0 {
                break;
            }
            *last_activity.lock() = tokio::time::Instant::now();
            if !matches!(
                tokio::time::timeout(IDLE, bw.write_all(&buffer[..n])).await,
                Ok(Ok(()))
            ) {
                break;
            }
            *last_activity.lock() = tokio::time::Instant::now();
        }
        let _ = tokio::time::timeout(IDLE, bw.shutdown()).await;
    };
    let two = async {
        let mut buffer = vec![0u8; 16384];
        while let Ok(n) = br.read(&mut buffer).await {
            if n == 0 {
                break;
            }
            *last_activity.lock() = tokio::time::Instant::now();
            if !matches!(
                tokio::time::timeout(IDLE, aw.write_all(&buffer[..n])).await,
                Ok(Ok(()))
            ) {
                break;
            }
            *last_activity.lock() = tokio::time::Instant::now();
        }
        let _ = tokio::time::timeout(IDLE, aw.shutdown()).await;
    };
    let idle = async {
        loop {
            let deadline = *last_activity.lock() + IDLE;
            tokio::time::sleep_until(deadline).await;
            if tokio::time::Instant::now() >= *last_activity.lock() + IDLE {
                break;
            }
        }
    };

    tokio::select! { _ = async { tokio::join!(one, two) } => {}, _ = idle => {} }
}

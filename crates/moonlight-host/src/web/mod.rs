//! Browser client: an HTTPS page (port 47990) that streams over WebRTC (UDP 47992).
//!
//! HTTPS because browsers only expose gamepads (and other APIs we use) to secure
//! pages; the certificate is the host's self-signed GameStream identity, so the
//! browser asks to trust it once. Every API call carries the host's access code.

mod input;
mod media;
mod rate;
mod session;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::host::Host;
pub use session::WEB_UDP_PORT;

pub const WEB_PORT: u16 = 47990;
const PAGE: &str = include_str!("index.html");
const MAX_BODY: usize = 256 * 1024;
const MAX_CONNECTIONS: usize = 64;
const REQUEST_DEADLINE: Duration = Duration::from_secs(30);

struct Request {
    method: String,
    path: String,
    code: Option<String>,
    body: Vec<u8>,
}

struct Response {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Response {
    fn json(status: u16, v: serde_json::Value) -> Self {
        Self { status, content_type: "application/json", body: v.to_string().into_bytes() }
    }
    fn error(status: u16, message: &str) -> Self {
        Self::json(status, serde_json::json!({ "error": message }))
    }
}

pub async fn serve(host: Arc<Host>) -> anyhow::Result<()> {
    let listener = match TcpListener::bind(("::", WEB_PORT)).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind(("0.0.0.0", WEB_PORT)).await?,
    };
    let acceptor = tls_acceptor(&host)?;
    // The code is logged because the CLI has no other way to show it.
    tracing::info!(code = %host.web_code(), "browser client on https://<this computer>:{WEB_PORT}");
    // A page needs a handful of connections; this bounds what idle or slow clients can hold.
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                // Usually out of file descriptors: back off instead of spinning.
                tracing::debug!("web accept: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
        let (host, acceptor) = (host.clone(), acceptor.clone());
        tokio::spawn(async move {
            let _slot = slot;
            let Ok(local) = stream.local_addr() else { return };
            let Ok(Ok(mut tls)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await else { return };
            // Keep-alive: browsers reuse the connection for the page and API calls. Each
            // request, idle wait included, must arrive in full within the deadline.
            while let Ok(Some(req)) = tokio::time::timeout(REQUEST_DEADLINE, read_request(&mut tls)).await {
                let resp = handle(&host, req, peer, local).await;
                if write_response(&mut tls, resp).await.is_err() {
                    break;
                }
            }
        });
    }
}

/// This computer's LAN addresses, IPv4 first (a route lookup; nothing is sent).
pub fn lan_addresses() -> Vec<IpAddr> {
    let mut out = Vec::new();
    for (bind, probe) in [("0.0.0.0:0", "192.0.2.1:9"), ("[::]:0", "[2001:db8::1]:9")] {
        if let Ok(s) = std::net::UdpSocket::bind(bind)
            && s.connect(probe).is_ok()
            && let Ok(a) = s.local_addr()
            && !a.ip().is_loopback()
            && !a.ip().is_unspecified()
        {
            out.push(a.ip());
        }
    }
    out
}

fn tls_acceptor(host: &Host) -> anyhow::Result<tokio_rustls::TlsAcceptor> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let key = rustls_pemfile::private_key(&mut host.identity.key_pem().as_bytes())?.ok_or_else(|| anyhow::anyhow!("no host key"))?;
    let cert = rustls::pki_types::CertificateDer::from(host.identity.cert_der().to_vec());
    let config = rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions()?.with_no_client_auth().with_single_cert(vec![cert], key)?;
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

async fn handle(host: &Arc<Host>, req: Request, peer: SocketAddr, local: SocketAddr) -> Response {
    tracing::debug!(method = %req.method, path = %req.path, %peer, "web request");
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => return Response { status: 200, content_type: "text/html; charset=utf-8", body: PAGE.as_bytes().to_vec() },
        ("GET", "/api/apps") | ("POST", "/api/session") | ("POST", "/api/end") => {}
        _ => return Response::error(404, "not found"),
    }
    if !req.code.as_deref().is_some_and(|c| constant_time_eq(c.trim().to_ascii_uppercase().as_bytes(), host.web_code().as_bytes())) {
        // Slow down guessing.
        tokio::time::sleep(Duration::from_millis(500)).await;
        return Response::error(401, "wrong access code");
    }
    match req.path.as_str() {
        "/api/apps" => {
            let apps: Vec<_> = host.apps().into_iter().map(|a| serde_json::json!({ "id": a.id, "title": a.title })).collect();
            let codecs: Vec<_> = session::host_codecs(host).into_iter().map(|(name, _)| name).collect();
            Response::json(200, serde_json::json!({ "host": host.options.name, "apps": apps, "current": host.current_app(), "codecs": codecs }))
        }
        "/api/session" => {
            let r: session::Request = match serde_json::from_slice(&req.body) {
                Ok(r) => r,
                Err(e) => return Response::error(400, &format!("bad request: {e}")),
            };
            let host = host.clone();
            // Stopping a previous stream joins its threads: keep that off the async runtime.
            match tokio::task::spawn_blocking(move || session::start(&host, r, local.ip())).await {
                Ok(Ok(answer)) => Response::json(200, serde_json::to_value(answer).unwrap_or_default()),
                Ok(Err(e)) => {
                    tracing::warn!("browser session: {e:#}");
                    Response::error(500, &format!("{e:#}"))
                }
                Err(e) => Response::error(500, &e.to_string()),
            }
        }
        "/api/end" => {
            let host = host.clone();
            let _ = tokio::task::spawn_blocking(move || host.end_session()).await;
            Response::json(200, serde_json::json!({}))
        }
        _ => Response::error(404, "not found"),
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn read_request<S: AsyncRead + Unpin>(s: &mut S) -> Option<Request> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
        // The caller's deadline bounds the whole request, idle wait included.
        let n = s.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_string();
    let path = first.next()?.split('?').next()?.to_string();
    let (mut len, mut code) = (0usize, None);
    for line in lines {
        let Some((k, v)) = line.split_once(':') else { continue };
        match k.trim().to_ascii_lowercase().as_str() {
            "content-length" => len = v.trim().parse().ok()?,
            "x-access-code" => code = Some(v.trim().to_string()),
            _ => {}
        }
    }
    if len > MAX_BODY {
        return None;
    }
    let mut body = buf[head_end..].to_vec();
    while body.len() < len {
        let n = s.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(len);
    Some(Request { method, path, code, body })
}

async fn write_response<S: AsyncWrite + Unpin>(s: &mut S, r: Response) -> std::io::Result<()> {
    let reason = match r.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\r\n",
        r.status,
        r.content_type,
        r.body.len()
    );
    s.write_all(head.as_bytes()).await?;
    s.write_all(&r.body).await?;
    s.flush().await
}

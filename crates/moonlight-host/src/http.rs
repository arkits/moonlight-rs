//! The GameStream HTTP (47989) and HTTPS (47984, mutual TLS) API.
//!
//! A tiny HTTP/1.1 server is enough: every request is a `GET` with a query
//! string and every response is a small XML document.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use moonlight_common::crypto::PairingHash;
use moonlight_common::pairing::ServerPairing;
use moonlight_common::{DEFAULT_HTTP_PORT, DEFAULT_HTTPS_PORT};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::host::{Host, LaunchSession};
use crate::state::PairedClient;

/// Reported in `appversion`; a negative 4th field marks a Sunshine-style host.
pub const APP_VERSION: &str = "7.1.431.-1";
pub const GFE_VERSION: &str = "3.23.0.74";
const PIN_TIMEOUT: Duration = Duration::from_secs(300);

struct Request {
    path: String,
    query: HashMap<String, String>,
}

fn parse_request(head: &str) -> Option<Request> {
    let target = head.lines().next()?.split_whitespace().nth(1)?;
    let (path, qs) = target.split_once('?').unwrap_or((target, ""));
    let query = qs
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), percent_decode(v)))
        .collect();
    Some(Request { path: path.to_string(), query })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// `<root status_code="200">` + `fields`.
fn ok(fields: &[(&str, String)]) -> (u16, String) {
    let mut body = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<root status_code=\"200\">");
    for (k, v) in fields {
        body.push_str(&format!("<{k}>{}</{k}>", xml_escape(v)));
    }
    body.push_str("</root>");
    (200, body)
}

fn error(code: u16, message: &str) -> (u16, String) {
    (code, format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<root status_code=\"{code}\" status_message=\"{}\"/>", xml_escape(message)))
}

async fn respond<S: AsyncWrite + Unpin>(stream: &mut S, (status, body): (u16, String), content_type: &str) {
    let reason = if status == 200 { "OK" } else { "Error" };
    let head = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn read_head<S: AsyncRead + Unpin>(stream: &mut S) -> Option<String> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk)).await.ok()?.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 64 * 1024 {
            return Some(String::from_utf8_lossy(&buf).into_owned());
        }
    }
}

/// Accepts any client certificate during the handshake; authorization is
/// decided per request against the paired-client list.
#[derive(Debug)]
struct AnyClientCert(Arc<rustls::crypto::CryptoProvider>);

impl ClientCertVerifier for AnyClientCert {
    fn offer_client_auth(&self) -> bool {
        true
    }
    fn client_auth_mandatory(&self) -> bool {
        false
    }
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(&self, _: &rustls::pki_types::CertificateDer<'_>, _: &[rustls::pki_types::CertificateDer<'_>], _: rustls::pki_types::UnixTime) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &rustls::pki_types::CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &rustls::pki_types::CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn tls_acceptor(host: &Host) -> anyhow::Result<tokio_rustls::TlsAcceptor> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let key = rustls_pemfile::private_key(&mut host.identity.key_pem().as_bytes())?.ok_or_else(|| anyhow::anyhow!("no host key"))?;
    let cert = rustls::pki_types::CertificateDer::from(host.identity.cert_der().to_vec());
    let config = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(Arc::new(AnyClientCert(provider)))
        .with_single_cert(vec![cert], key)?;
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

pub async fn serve(host: Arc<Host>) -> anyhow::Result<()> {
    let http = TcpListener::bind(("::", DEFAULT_HTTP_PORT)).await.or(TcpListener::bind(("0.0.0.0", DEFAULT_HTTP_PORT)).await)?;
    let https = TcpListener::bind(("::", DEFAULT_HTTPS_PORT)).await.or(TcpListener::bind(("0.0.0.0", DEFAULT_HTTPS_PORT)).await)?;
    let acceptor = tls_acceptor(&host)?;
    tracing::info!("GameStream API on :{DEFAULT_HTTP_PORT} (HTTP) and :{DEFAULT_HTTPS_PORT} (HTTPS)");

    let h = host.clone();
    let http_task = tokio::spawn(async move {
        loop {
            let Ok((stream, peer)) = http.accept().await else { continue };
            let host = h.clone();
            tokio::spawn(async move { handle_plain(host, stream, peer).await });
        }
    });
    loop {
        let Ok((stream, peer)) = https.accept().await else { continue };
        let host = host.clone();
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            let local = stream.local_addr().ok();
            match tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await {
                Ok(Ok(mut tls)) => {
                    let cert = tls.get_ref().1.peer_certificates().and_then(|c| c.first()).map(|c| c.to_vec());
                    let paired = cert.as_deref().is_some_and(|c| host.is_paired(c));
                    let Some(head) = read_head(&mut tls).await else { return };
                    let Some(req) = parse_request(&head) else { return };
                    let resp = handle(&host, &req, peer, local, true, paired).await;
                    respond(&mut tls, resp, "application/xml").await;
                }
                Ok(Err(e)) => tracing::debug!(%peer, "TLS handshake failed: {e}"),
                Err(_) => tracing::debug!(%peer, "TLS handshake timed out"),
            }
        });
        if http_task.is_finished() {
            anyhow::bail!("HTTP listener stopped");
        }
    }
}

async fn handle_plain(host: Arc<Host>, mut stream: TcpStream, peer: SocketAddr) {
    let local = stream.local_addr().ok();
    let Some(head) = read_head(&mut stream).await else { return };
    let Some(req) = parse_request(&head) else { return };
    let resp = handle(&host, &req, peer, local, false, false).await;
    respond(&mut stream, resp, "application/xml").await;
}

async fn handle(host: &Arc<Host>, req: &Request, peer: SocketAddr, local: Option<SocketAddr>, https: bool, paired: bool) -> (u16, String) {
    let q = &req.query;
    tracing::debug!(path = %req.path, %peer, https, paired, "request");
    let unique_id = q.get("uniqueid").cloned().unwrap_or_default();
    match req.path.as_str() {
        "/serverinfo" => serverinfo(host, local, https && paired),
        "/pair" => pair(host, q, &unique_id, https).await,
        "/unpair" => {
            host.remove_client(&unique_id);
            ok(&[])
        }
        // Operator PIN entry, loopback only.
        "/pin" if peer.ip().is_loopback() || peer.ip().to_canonical().is_loopback() => match q.get("pin") {
            Some(pin) if pin.len() == 4 && pin.chars().all(|c| c.is_ascii_digit()) => {
                host.pin_tx.send_replace(Some(pin.clone()));
                ok(&[])
            }
            _ => error(400, "expected pin=NNNN"),
        },
        _ if !https => error(404, "Not found"),
        _ if !paired => error(401, "The client is not authorized. Certificate verification failed."),
        "/applist" => applist(host),
        "/appasset" => error(404, "No box art"),
        "/launch" | "/resume" => launch(host, q, local, &unique_id, req.path == "/resume"),
        "/cancel" => {
            host.end_session();
            ok(&[("cancel", "1".into())])
        }
        _ => error(404, "Not found"),
    }
}

fn serverinfo(host: &Host, local: Option<SocketAddr>, paired: bool) -> (u16, String) {
    let current = host.current_app();
    let local_ip = local.map(|a| a.ip().to_canonical().to_string()).unwrap_or_else(|| "127.0.0.1".into());
    let modes = "<SupportedDisplayMode><DisplayMode><Width>1920</Width><Height>1080</Height><RefreshRate>60</RefreshRate></DisplayMode><DisplayMode><Width>3840</Width><Height>2160</Height><RefreshRate>60</RefreshRate></DisplayMode></SupportedDisplayMode>";
    let (code, body) = ok(&[
        ("hostname", host.options.name.clone()),
        ("appversion", APP_VERSION.into()),
        ("GfeVersion", GFE_VERSION.into()),
        ("uniqueid", host.uuid()),
        ("HttpsPort", DEFAULT_HTTPS_PORT.to_string()),
        ("ExternalPort", DEFAULT_HTTP_PORT.to_string()),
        ("MaxLumaPixelsHEVC", if host.codec_support & 0x100 != 0 { "1869449984".into() } else { "0".into() }),
        ("mac", "00:00:00:00:00:00".into()),
        ("LocalIP", local_ip),
        ("ServerCodecModeSupport", host.codec_support.to_string()),
        ("PairStatus", (paired as u8).to_string()),
        ("currentgame", current.to_string()),
        ("state", if current != 0 { "SUNSHINE_SERVER_BUSY".into() } else { "SUNSHINE_SERVER_FREE".into() }),
    ]);
    (code, body.replace("</root>", &format!("{modes}</root>")))
}

fn applist(host: &Host) -> (u16, String) {
    let apps = host.apps();
    let mut body = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<root status_code=\"200\">");
    for app in apps {
        body.push_str(&format!("<App><IsHdrSupported>0</IsHdrSupported><AppTitle>{}</AppTitle><ID>{}</ID></App>", xml_escape(&app.title), app.id));
    }
    body.push_str("</root>");
    (200, body)
}

async fn pair(host: &Arc<Host>, q: &HashMap<String, String>, unique_id: &str, https: bool) -> (u16, String) {
    let unhex = |k: &str| q.get(k).and_then(|v| hex::decode(v).ok());
    let paired = |v: bool| ("paired", (v as u8).to_string());

    if q.get("phrase").map(String::as_str) == Some("getservercert") {
        let (Some(salt), Some(cert)) = (unhex("salt"), unhex("clientcert")) else {
            return error(400, "missing salt/clientcert");
        };
        let device = q.get("devicename").cloned().unwrap_or_else(|| "client".into());
        let Some(pin) = wait_for_pin(host, &device).await else {
            return ok(&[paired(false)]);
        };
        match ServerPairing::new(host.identity, PairingHash::Sha256, &salt, &cert, &pin) {
            Ok(session) => {
                let plaincert = session.plaincert_hex();
                host.pairing.lock().unwrap().insert(unique_id.to_string(), session);
                return ok(&[paired(true), ("plaincert", plaincert)]);
            }
            Err(e) => {
                tracing::warn!("pairing rejected: {e}");
                return ok(&[paired(false)]);
            }
        }
    }
    if q.get("phrase").map(String::as_str) == Some("pairchallenge") {
        return ok(&[paired(https)]);
    }

    let mut sessions = host.pairing.lock().unwrap();
    let Some(session) = sessions.get_mut(unique_id) else {
        return error(400, "Invalid uniqueid");
    };
    if let Some(c) = unhex("clientchallenge") {
        return match session.on_client_challenge(&c) {
            Ok(r) => ok(&[paired(true), ("challengeresponse", r)]),
            Err(_) => ok(&[paired(false)]),
        };
    }
    if let Some(c) = unhex("serverchallengeresp") {
        return match session.on_server_challenge_resp(&c) {
            Ok(r) => ok(&[paired(true), ("pairingsecret", r)]),
            Err(_) => ok(&[paired(false)]),
        };
    }
    if let Some(c) = unhex("clientpairingsecret") {
        let session = sessions.remove(unique_id).unwrap();
        return match session.on_client_pairing_secret(&c) {
            Ok(()) => {
                let name = q.get("devicename").cloned().unwrap_or_else(|| "client".into());
                tracing::info!(%name, "client paired");
                host.add_client(PairedClient { name, unique_id: unique_id.to_string(), cert_pem: session.client_cert().pem.clone() });
                ok(&[paired(true)])
            }
            Err(e) => {
                tracing::warn!("pairing failed: {e}");
                ok(&[paired(false)])
            }
        };
    }
    error(400, "unknown pairing phase")
}

/// Wait for the operator to enter a PIN (fixed `--pin`, stdin or `/pin`).
async fn wait_for_pin(host: &Host, device: &str) -> Option<String> {
    if let Some(pin) = &host.options.pin {
        return Some(pin.clone());
    }
    let mut rx = host.pin_tx.subscribe();
    host.pin_tx.send_replace(None);
    tracing::warn!(
        "pairing request from \"{device}\": type the PIN shown on the client and press Enter \
         (or GET http://127.0.0.1:{DEFAULT_HTTP_PORT}/pin?pin=NNNN)"
    );
    *host.pairing_request.lock().unwrap() = Some(device.to_string());
    let wait = async {
        loop {
            rx.changed().await.ok()?;
            if let Some(pin) = rx.borrow_and_update().clone() {
                return Some(pin);
            }
        }
    };
    let pin = tokio::time::timeout(PIN_TIMEOUT, wait).await.ok().flatten();
    host.pairing_request.lock().unwrap().take();
    pin
}

fn launch(host: &Arc<Host>, q: &HashMap<String, String>, local: Option<SocketAddr>, unique_id: &str, resume: bool) -> (u16, String) {
    let field = if resume { "resume" } else { "gamesession" };
    let current = host.current_app();
    let app_id: u32 = q.get("appid").and_then(|v| v.parse().ok()).unwrap_or(current);
    if !resume && current != 0 && current != app_id {
        return error(400, "An app is already running on this host");
    }
    if !host.apps().iter().any(|a| a.id == app_id) {
        return error(404, "No such app");
    }
    let Some(rikey) = q.get("rikey").and_then(|k| hex::decode(k).ok()).and_then(|k| <[u8; 16]>::try_from(k).ok()) else {
        return error(400, "Missing a required launch parameter");
    };
    let rikeyid: i32 = q.get("rikeyid").and_then(|v| v.parse::<i64>().ok()).map(|v| v as i32).unwrap_or(0);
    let mode: Vec<u32> = q.get("mode").map(|m| m.split('x').filter_map(|p| p.parse().ok()).collect()).unwrap_or_default();
    let (width, height, fps) = match mode.as_slice() {
        [w, h, f] => (*w, *h, if *f == 0 { 60 } else { *f }),
        _ => (1920, 1080, 60),
    };
    let encrypted_rtsp = q.get("corever").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0) >= 1;
    let mut ping_payload = [0u8; 16];
    for b in &mut ping_payload {
        const ALPHABET: &[u8] = b"0123456789ABCDEF";
        *b = ALPHABET[rand::random::<u8>() as usize % 16];
    }
    // A fresh /launch replaces whatever was running.
    if !resume {
        host.end_session();
        if let Err(e) = host.start_app(app_id) {
            tracing::error!("starting app {app_id}: {e:#}");
            return error(500, "Failed to start the app");
        }
    } else {
        host.stop_stream();
    }
    let session = LaunchSession {
        app_id,
        rikey,
        rikeyid,
        width,
        height,
        fps,
        surround_info: q.get("surroundAudioInfo").and_then(|v| v.parse().ok()).unwrap_or(0x30002),
        encrypted_rtsp,
        ping_payload,
        connect_data: rand::random(),
        client_unique_id: unique_id.to_string(),
        video_nonce: Default::default(),
    };
    tracing::info!(app_id, width, height, fps, encrypted_rtsp, resume, "launch");
    *host.launch.lock().unwrap() = Some(session);
    let ip = local.map(|a| a.ip().to_canonical()).unwrap_or(std::net::IpAddr::from([127, 0, 0, 1]));
    let ip_str = if ip.is_ipv6() { format!("[{ip}]") } else { ip.to_string() };
    let scheme = if encrypted_rtsp { "rtspenc" } else { "rtsp" };
    ok(&[(field, "1".into()), ("sessionUrl0", format!("{scheme}://{ip_str}:{}", crate::rtsp::RTSP_PORT))])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_queries() {
        let r = parse_request("GET /pair?uniqueid=ABC&devicename=my%20pc&phrase=getservercert HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        assert_eq!(r.path, "/pair");
        assert_eq!(r.query["devicename"], "my pc");
        assert_eq!(r.query["phrase"], "getservercert");
    }
}

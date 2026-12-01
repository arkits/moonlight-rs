//! The GameStream ("NvHTTP") API.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use moonlight_common::identity::PeerCert;
use moonlight_common::pairing::ClientPairing;
use moonlight_common::stream_config::StreamConfig;
use moonlight_common::xml::{self, App, ServerInfo};
use moonlight_common::{DEFAULT_HTTP_PORT, Identity};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::tls;

const FAST_FAIL_TIMEOUT: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Pairing step 1 blocks until the user enters the PIN on the host. Matches
/// Sunshine's `PAIRING_SESSION_TIMEOUT`, after which it drops the request.
const PAIR_PIN_TIMEOUT: Duration = Duration::from_secs(300);
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(120);
const QUIT_TIMEOUT: Duration = Duration::from_secs(30);

/// `host:port` for the unauthenticated HTTP endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HostAddress {
    pub host: String,
    pub port: u16,
}

impl HostAddress {
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
        }
    }

    /// Parse `host`, `host:port`, `[v6]` or `[v6]:port`.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        if let Some(rest) = s.strip_prefix('[') {
            let (host, tail) = rest.split_once(']')?;
            let port = match tail.strip_prefix(':') {
                Some(p) => p.parse().ok()?,
                None if tail.is_empty() => DEFAULT_HTTP_PORT,
                None => return None,
            };
            return Some(Self::new(host, port));
        }
        match s.rsplit_once(':') {
            // A bare IPv6 address has several colons and no brackets.
            Some((h, _)) if h.contains(':') => Some(Self::new(s, DEFAULT_HTTP_PORT)),
            Some((h, p)) => Some(Self::new(h, p.parse().ok()?)),
            None => Some(Self::new(s, DEFAULT_HTTP_PORT)),
        }
    }

    fn url_host(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        }
    }
}

impl fmt::Display for HostAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.url_host(), self.port)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchVerb {
    Launch,
    Resume,
}

/// A connection to one host. Cheap to clone.
#[derive(Clone)]
pub struct NvHttp {
    address: HostAddress,
    https_port: Option<u16>,
    identity: Arc<Identity>,
    server_cert: Option<PeerCert>,
    /// GFE needs the fixed uniqueid; Sunshine wants our real one.
    use_true_uid: bool,
    client: reqwest::Client,
}

impl NvHttp {
    pub fn new(
        address: HostAddress,
        identity: Arc<Identity>,
        server_cert: Option<PeerCert>,
    ) -> Result<Self> {
        let client = build_client(&identity, server_cert.as_ref())?;
        Ok(Self {
            address,
            https_port: None,
            identity,
            server_cert,
            use_true_uid: true,
            client,
        })
    }

    pub fn with_https_port(mut self, port: u16) -> Self {
        self.https_port = Some(port);
        self
    }

    pub fn set_nvidia_software(&mut self, is_gfe: bool) {
        self.use_true_uid = !is_gfe;
    }

    pub fn address(&self) -> &HostAddress {
        &self.address
    }
    pub fn server_cert(&self) -> Option<&PeerCert> {
        self.server_cert.as_ref()
    }

    fn set_server_cert(&mut self, cert: Option<PeerCert>) -> Result<()> {
        self.client = build_client(&self.identity, cert.as_ref())?;
        self.server_cert = cert;
        Ok(())
    }

    fn url(&self, https: bool, command: &str, args: &str) -> String {
        let uid = if self.use_true_uid {
            self.identity.unique_id.as_str()
        } else {
            "0123456789ABCDEF"
        };
        let (scheme, port) = if https {
            (
                "https",
                self.https_port
                    .unwrap_or(moonlight_common::DEFAULT_HTTPS_PORT),
            )
        } else {
            ("http", self.address.port)
        };
        let uuid = uuid::Uuid::new_v4().simple();
        let sep = if args.is_empty() || args.starts_with('&') {
            ""
        } else {
            "&"
        };
        format!(
            "{scheme}://{}:{port}/{command}?uniqueid={uid}&uuid={uuid}{sep}{args}",
            self.address.url_host()
        )
    }

    async fn get(
        &self,
        https: bool,
        command: &str,
        args: &str,
        timeout: Duration,
    ) -> Result<String> {
        let url = self.url(https, command, args);
        tracing::debug!(%command, https, host = %self.address, "request");
        let resp = self.client.get(&url).timeout(timeout).send().await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() && body.trim().is_empty() {
            return Err(xml::XmlError::Status {
                code: status.as_u16() as u32,
                message: status.to_string(),
            }
            .into());
        }
        Ok(body)
    }

    /// `/serverinfo`. Prefers HTTPS when paired (it reports pairing status
    /// accurately), falling back to HTTP on 401 just like moonlight-qt.
    pub async fn server_info(&mut self, fast_fail: bool) -> Result<ServerInfo> {
        let timeout = if fast_fail {
            FAST_FAIL_TIMEOUT
        } else {
            REQUEST_TIMEOUT
        };
        if self.server_cert.is_some() && self.https_port.is_some() {
            match self
                .get(true, "serverinfo", "", timeout)
                .await
                .and_then(|x| Ok(ServerInfo::parse(&x)?))
            {
                Ok(info) => return Ok(info),
                Err(e) if e.is_unauthorized() || matches!(e, Error::Http(_)) => {
                    tracing::info!(host = %self.address, "HTTPS serverinfo failed ({e}); falling back to HTTP");
                }
                Err(e) => return Err(e),
            }
            let mut info = ServerInfo::parse(&self.get(false, "serverinfo", "", timeout).await?)?;
            // Over plain HTTP Sunshine always reports PairStatus=0 for us; if
            // HTTPS with our pinned cert failed we really are unpaired.
            info.paired = false;
            return Ok(info);
        }
        let info = ServerInfo::parse(&self.get(false, "serverinfo", "", timeout).await?)?;
        self.https_port = Some(info.https_port);
        self.use_true_uid = !info.is_nvidia_software;
        if self.server_cert.is_some() {
            return Box::pin(self.server_info(fast_fail)).await;
        }
        Ok(info)
    }

    /// Run the full pairing handshake. `pin` must be entered on the host
    /// while this is in flight. On success the returned certificate must be
    /// persisted and passed to future [`NvHttp::new`] calls.
    pub async fn pair(&mut self, app_version: &str, pin: &str) -> Result<PeerCert> {
        let identity = self.identity.clone();
        let mut pairing = ClientPairing::new(&identity, pin, app_version);
        let result = match self.pair_inner(&mut pairing).await {
            // Sunshine: a pairing request from this uniqueid is still waiting for its PIN.
            Err(Error::Xml(xml::XmlError::Status { code: 409, .. })) => {
                Err(Error::PairingInProgress)
            }
            other => other,
        };
        if let Err(e) = &result {
            tracing::warn!(host = %self.address, "pairing failed: {e}");
            if !matches!(e, Error::PairingInProgress) {
                let _ = self.get(false, "unpair", "", REQUEST_TIMEOUT).await;
            }
            let _ = self.set_server_cert(None);
        }
        result
    }

    async fn pair_inner(&mut self, pairing: &mut ClientPairing<'_>) -> Result<PeerCert> {
        const PRE: &str = "devicename=roth&updateState=1";
        let paired = |doc: &roxmltree::Document| xml::text(doc, "paired") == Some("1");

        // 1. Exchange certificates (blocks until the PIN is entered on the host).
        let (salt, cert) = pairing.get_server_cert_params();
        let body = self
            .get(
                false,
                "pair",
                &format!("{PRE}&phrase=getservercert&salt={salt}&clientcert={cert}"),
                PAIR_PIN_TIMEOUT,
            )
            .await?;
        let doc = xml::parse_checked(&body)?;
        if !paired(&doc) {
            return Err(Error::PairingRejected(1));
        }
        let plaincert = xml::text(&doc, "plaincert").unwrap_or_default();
        if plaincert.is_empty() {
            return Err(Error::PairingInProgress);
        }
        let challenge = pairing.on_server_cert(
            &hex::decode(plaincert).map_err(|_| xml::XmlError::Field("plaincert"))?,
        )?;
        let server_cert = pairing
            .server_cert()
            .cloned()
            .expect("set by on_server_cert");
        self.set_server_cert(Some(server_cert.clone()))?;

        // 2. Client challenge.
        let body = self
            .get(
                false,
                "pair",
                &format!("{PRE}&clientchallenge={challenge}"),
                REQUEST_TIMEOUT,
            )
            .await?;
        let doc = xml::parse_checked(&body)?;
        if !paired(&doc) {
            return Err(Error::PairingRejected(2));
        }
        let resp = pairing.on_challenge_response(&xml::hex_field(&doc, "challengeresponse")?)?;

        // 3. Server challenge response; verifies the PIN.
        let body = self
            .get(
                false,
                "pair",
                &format!("{PRE}&serverchallengeresp={resp}"),
                REQUEST_TIMEOUT,
            )
            .await?;
        let doc = xml::parse_checked(&body)?;
        if !paired(&doc) {
            return Err(Error::PairingRejected(3));
        }
        let secret = pairing.on_pairing_secret(&xml::hex_field(&doc, "pairingsecret")?)?;

        // 4. Client pairing secret.
        let body = self
            .get(
                false,
                "pair",
                &format!("{PRE}&clientpairingsecret={secret}"),
                REQUEST_TIMEOUT,
            )
            .await?;
        if !paired(&xml::parse_checked(&body)?) {
            return Err(Error::PairingRejected(4));
        }

        // 5. Prove the pinned TLS channel works.
        let body = self
            .get(
                true,
                "pair",
                &format!("{PRE}&phrase=pairchallenge"),
                REQUEST_TIMEOUT,
            )
            .await?;
        if !paired(&xml::parse_checked(&body)?) {
            return Err(Error::PairingRejected(5));
        }
        Ok(server_cert)
    }

    pub async fn unpair(&self) -> Result<()> {
        self.get(false, "unpair", "", REQUEST_TIMEOUT)
            .await
            .map(drop)
    }

    pub async fn app_list(&self) -> Result<Vec<App>> {
        self.require_paired()?;
        Ok(xml::parse_app_list(
            &self.get(true, "applist", "", REQUEST_TIMEOUT).await?,
        )?)
    }

    /// Box art (PNG bytes).
    pub async fn app_asset(&self, app_id: u32) -> Result<Vec<u8>> {
        self.require_paired()?;
        let url = self.url(
            true,
            "appasset",
            &format!("appid={app_id}&AssetType=2&AssetIdx=0"),
        );
        let resp = self
            .client
            .get(url)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await?
            .error_for_status()?;
        Ok(resp.bytes().await?.to_vec())
    }

    /// `/launch` or `/resume`. Returns the RTSP session URL (`sessionUrl0`),
    /// which may be empty for older hosts (then use `rtsp://host:48010`).
    pub async fn launch(
        &self,
        verb: LaunchVerb,
        app_id: u32,
        config: &StreamConfig,
        is_gfe: bool,
        gamepad_mask: u32,
    ) -> Result<String> {
        self.require_paired()?;
        // Over 60 FPS makes GFE's SOPS fall back to 720p60, so send 0 there.
        let fps = if config.fps > 60 && is_gfe {
            0
        } else {
            config.fps
        };
        let mut args = format!(
            "appid={app_id}&mode={}x{}x{fps}&additionalStates=1&sops={}&rikey={}&rikeyid={}",
            config.width,
            config.height,
            config.optimize_game_settings as u8,
            hex::encode(config.remote_input_aes_key),
            config.remote_input_key_id(),
        );
        if config.hdr {
            args.push_str("&hdrMode=1&clientHdrCapVersion=0&clientHdrCapSupportedFlagsInUint32=0&clientHdrCapMetaDataId=NV_STATIC_METADATA_TYPE_1&clientHdrCapDisplayData=0x0x0x0x0x0x0x0x0x0x0");
        }
        args.push_str(&format!(
            "&localAudioPlayMode={}&surroundAudioInfo={}&remoteControllersBitmap={gamepad_mask}&gcmap={gamepad_mask}&gcpersist=0&corever=1",
            config.local_audio as u8,
            config.audio.surround_audio_info(),
        ));
        let command = match verb {
            LaunchVerb::Launch => "launch",
            LaunchVerb::Resume => "resume",
        };
        let body = self.get(true, command, &args, LAUNCH_TIMEOUT).await?;
        let doc = xml::parse_checked(&body)?;
        Ok(xml::text(&doc, "sessionUrl0")
            .unwrap_or_default()
            .to_owned())
    }

    /// `/cancel` — quit the running app.
    pub async fn quit_app(&self) -> Result<()> {
        self.require_paired()?;
        xml::parse_checked(&self.get(true, "cancel", "", QUIT_TIMEOUT).await?)?;
        Ok(())
    }

    fn require_paired(&self) -> Result<()> {
        if self.server_cert.is_some() {
            Ok(())
        } else {
            Err(Error::NotPaired)
        }
    }
}

fn build_client(identity: &Identity, server_cert: Option<&PeerCert>) -> Result<reqwest::Client> {
    let tls = tls::client_config(identity, server_cert.map(|c| c.der.as_slice()))?;
    Ok(reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .no_proxy()
        .connect_timeout(REQUEST_TIMEOUT)
        .build()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_addresses() {
        assert_eq!(
            HostAddress::parse("10.0.0.2"),
            Some(HostAddress::new("10.0.0.2", 47989))
        );
        assert_eq!(
            HostAddress::parse("pc.local:1234"),
            Some(HostAddress::new("pc.local", 1234))
        );
        assert_eq!(
            HostAddress::parse("[fe80::1]:5"),
            Some(HostAddress::new("fe80::1", 5))
        );
        assert_eq!(
            HostAddress::parse("fe80::1"),
            Some(HostAddress::new("fe80::1", 47989))
        );
        assert_eq!(HostAddress::new("fe80::1", 5).to_string(), "[fe80::1]:5");
        assert_eq!(HostAddress::parse(""), None);
    }
}

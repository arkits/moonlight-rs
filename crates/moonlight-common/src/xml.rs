//! Parsers for the XML documents returned by GameStream HTTP endpoints.

use serde::{Deserialize, Serialize};

use crate::stream_config::ServerCodecModeSupport;

#[derive(Debug, thiserror::Error)]
pub enum XmlError {
    #[error("invalid XML: {0}")]
    Parse(#[from] roxmltree::Error),
    #[error("host returned status {code}: {message}")]
    Status { code: u32, message: String },
    #[error("missing <root> element")]
    NoRoot,
    #[error("missing or invalid field `{0}`")]
    Field(&'static str),
}

/// Parse a response and check `<root status_code="200">`.
pub fn parse_checked(xml: &str) -> Result<roxmltree::Document<'_>, XmlError> {
    let doc = roxmltree::Document::parse(xml)?;
    let root = doc.root_element();
    if root.tag_name().name() != "root" {
        return Err(XmlError::NoRoot);
    }
    // Some GFE builds report 0xFFFFFFFF; treat anything unparsable as an error.
    let code = root
        .attribute("status_code")
        .and_then(|c| c.parse::<u32>().ok())
        .unwrap_or(0);
    if code != 200 {
        return Err(XmlError::Status {
            code,
            message: root
                .attribute("status_message")
                .unwrap_or_default()
                .to_owned(),
        });
    }
    Ok(doc)
}

/// Text of the first descendant element named `name`.
pub fn text<'a>(doc: &'a roxmltree::Document, name: &str) -> Option<&'a str> {
    doc.descendants()
        .find(|n| n.has_tag_name(name))
        .map(|n| n.text().unwrap_or_default().trim())
}

/// Hex-decoded text of `name` (used by pairing responses).
pub fn hex_field(doc: &roxmltree::Document, name: &'static str) -> Result<Vec<u8>, XmlError> {
    let t = text(doc, name).ok_or(XmlError::Field(name))?;
    hex::decode(t).map_err(|_| XmlError::Field(name))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_rate: u32,
}

/// `/serverinfo` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    pub hostname: String,
    /// Host unique id (stable across IP changes — our primary key).
    pub uuid: String,
    pub app_version: String,
    pub gfe_version: String,
    pub mac: Option<String>,
    pub local_ip: Option<String>,
    pub external_ip: Option<String>,
    pub https_port: u16,
    pub external_port: Option<u16>,
    pub paired: bool,
    /// Non-zero only while a session is running.
    pub current_game: u32,
    pub codec_support: ServerCodecModeSupport,
    pub max_luma_pixels_hevc: u64,
    pub gpu_model: String,
    pub display_modes: Vec<DisplayMode>,
    /// GeForce Experience (as opposed to Sunshine/Apollo/...).
    pub is_nvidia_software: bool,
}

impl ServerInfo {
    pub fn parse(xml: &str) -> Result<Self, XmlError> {
        let doc = parse_checked(xml)?;
        let get = |n| text(&doc, n).filter(|s| !s.is_empty()).map(str::to_owned);
        let state = get("state").unwrap_or_default();
        let current_game = if state.ends_with("_SERVER_BUSY") {
            get("currentgame").and_then(|s| s.parse().ok()).unwrap_or(0)
        } else {
            0
        };
        let display_modes = doc
            .descendants()
            .filter(|n| n.has_tag_name("DisplayMode"))
            .filter_map(|m| {
                let f = |name| {
                    m.children()
                        .find(|c| c.has_tag_name(name))?
                        .text()?
                        .trim()
                        .parse()
                        .ok()
                };
                Some(DisplayMode {
                    width: f("Width")?,
                    height: f("Height")?,
                    refresh_rate: f("RefreshRate")?,
                })
            })
            .collect();
        Ok(Self {
            hostname: get("hostname").unwrap_or_else(|| "UNKNOWN".into()),
            uuid: get("uniqueid").ok_or(XmlError::Field("uniqueid"))?,
            app_version: get("appversion").unwrap_or_default(),
            gfe_version: get("GfeVersion").unwrap_or_default(),
            mac: get("mac").filter(|m| m != "00:00:00:00:00:00"),
            local_ip: get("LocalIP").filter(|ip| !ip.starts_with("127.")),
            external_ip: get("ExternalIP"),
            https_port: get("HttpsPort")
                .and_then(|p| p.parse().ok())
                .filter(|&p| p != 0)
                .unwrap_or(crate::DEFAULT_HTTPS_PORT),
            external_port: get("ExternalPort")
                .and_then(|p| p.parse().ok())
                .filter(|&p| p != 0),
            paired: get("PairStatus").as_deref() == Some("1"),
            current_game,
            codec_support: get("ServerCodecModeSupport")
                .and_then(|s| s.parse().ok())
                .map(ServerCodecModeSupport::from_bits_retain)
                .unwrap_or(ServerCodecModeSupport::H264),
            max_luma_pixels_hevc: get("MaxLumaPixelsHEVC")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            gpu_model: get("gputype").unwrap_or_default(),
            display_modes,
            is_nvidia_software: state.contains("MJOLNIR"),
        })
    }
}

/// An entry of `/applist`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct App {
    pub id: u32,
    pub title: String,
    pub hdr_supported: bool,
    pub is_app_collector_game: bool,
}

pub fn parse_app_list(xml: &str) -> Result<Vec<App>, XmlError> {
    let doc = parse_checked(xml)?;
    let mut apps: Vec<App> = doc
        .descendants()
        .filter(|n| n.has_tag_name("App"))
        .map(|app| {
            let f = |name| {
                app.children()
                    .find(|c| c.has_tag_name(name))
                    .map(|c| c.text().unwrap_or_default().trim().to_owned())
            };
            Ok(App {
                id: f("ID")
                    .and_then(|s| s.parse().ok())
                    .ok_or(XmlError::Field("ID"))?,
                title: f("AppTitle").unwrap_or_default(),
                hdr_supported: f("IsHdrSupported").as_deref() == Some("1"),
                is_app_collector_game: f("IsAppCollectorGame").as_deref() == Some("1"),
            })
        })
        .collect::<Result<_, XmlError>>()?;
    apps.sort_by_key(|a| a.title.to_lowercase());
    Ok(apps)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVERINFO: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<root status_code="200">
  <hostname>gaming-pc</hostname>
  <appversion>7.1.431.-1</appversion>
  <GfeVersion>3.23.0.74</GfeVersion>
  <uniqueid>2C7E2F3F-AAAA-BBBB-CCCC-123456789ABC</uniqueid>
  <HttpsPort>47984</HttpsPort>
  <ExternalPort>47989</ExternalPort>
  <mac>aa:bb:cc:dd:ee:ff</mac>
  <LocalIP>192.168.1.20</LocalIP>
  <ServerCodecModeSupport>3843</ServerCodecModeSupport>
  <MaxLumaPixelsHEVC>1869449984</MaxLumaPixelsHEVC>
  <PairStatus>1</PairStatus>
  <currentgame>881448767</currentgame>
  <state>SUNSHINE_SERVER_BUSY</state>
  <SupportedDisplayMode>
    <DisplayMode><Width>2560</Width><Height>1440</Height><RefreshRate>144</RefreshRate></DisplayMode>
  </SupportedDisplayMode>
</root>"#;

    #[test]
    fn parses_serverinfo() {
        let info = ServerInfo::parse(SERVERINFO).unwrap();
        assert_eq!(info.hostname, "gaming-pc");
        assert!(info.paired);
        assert_eq!(info.current_game, 881448767);
        assert!(!info.is_nvidia_software);
        assert!(
            info.codec_support
                .contains(ServerCodecModeSupport::HEVC_MAIN10)
        );
        assert_eq!(info.display_modes[0].refresh_rate, 144);
    }

    #[test]
    fn status_error() {
        let err = ServerInfo::parse(
            r#"<root status_code="401" status_message="The client is not authorized"/>"#,
        )
        .unwrap_err();
        assert!(matches!(err, XmlError::Status { code: 401, .. }));
    }

    #[test]
    fn parses_applist() {
        let xml = r#"<root status_code="200">
            <App><IsHdrSupported>1</IsHdrSupported><AppTitle>Steam Big Picture</AppTitle><ID>2</ID></App>
            <App><IsHdrSupported>0</IsHdrSupported><AppTitle>Desktop</AppTitle><ID>1</ID></App>
        </root>"#;
        let apps = parse_app_list(xml).unwrap();
        assert_eq!(apps[0].title, "Desktop");
        assert!(apps[1].hdr_supported);
    }
}

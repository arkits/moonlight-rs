//! Debug CLI: `cargo run -p moonlight-client --example probe [host-name-or-uuid]`
//! Uses the app's saved identity/hosts and exercises the HTTP API.

use std::sync::Arc;

use moonlight_client::NvHttp;
use moonlight_client::common::Identity;
use moonlight_client::common::identity::PeerCert;
use moonlight_client::store::Store;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let filter = std::env::args().nth(1);
    let state = Store::default_location().load()?;
    let identity = Arc::new(Identity::from_stored(state.identity.ok_or("no identity")?)?);
    for host in state.hosts {
        if filter
            .as_ref()
            .is_some_and(|f| *f != host.name && *f != host.uuid)
        {
            continue;
        }
        let cert = host
            .server_cert_pem
            .as_deref()
            .map(PeerCert::from_pem)
            .transpose()?;
        let mut http = NvHttp::new(host.addresses[0].clone(), identity.clone(), cert)?
            .with_https_port(host.https_port.unwrap_or(47984));
        let info = http.server_info(false).await?;
        println!(
            "{} paired={} codecs={:?} running={}",
            info.hostname, info.paired, info.codec_support, info.current_game
        );
        for app in http.app_list().await? {
            match http.app_asset(app.id).await {
                Ok(bytes) => println!(
                    "  app {} {:?}: {} bytes art, magic {:02x?}",
                    app.id,
                    app.title,
                    bytes.len(),
                    &bytes[..bytes.len().min(8)]
                ),
                Err(e) => println!("  app {} {:?}: art error: {e:?}", app.id, app.title),
            }
        }
    }
    Ok(())
}

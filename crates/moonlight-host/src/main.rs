//! `moonlight-host`: a GameStream / Sunshine-compatible streaming host.
//!
//! ```text
//! moonlight-host [--name NAME] [--capture screen|kms|test|noise] [--display DEV]
//!                [--audio default|silence|tone|DEVICE] [--pin NNNN]
//!                [--encrypt-video never|remote|always]
//! moonlight-host pin NNNN        # enter a pairing PIN into a running host
//! moonlight-host unpair-all      # forget every paired client
//! ```

use std::io::BufRead;

use moonlight_common::DEFAULT_HTTP_PORT;
use moonlight_host::{Host, Options, state};
use tracing_subscriber::EnvFilter;

const USAGE: &str = "usage: moonlight-host [--name NAME] [--capture screen|kms|test|noise] [--display DEVICE] [--audio default|silence|tone|DEVICE] [--pin NNNN]
                      [--encrypt-video never|remote|always]
       moonlight-host pin NNNN
       moonlight-host unpair-all";

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,moonlight_host=info")))
        .init();

    let mut args = std::env::args().skip(1);
    let mut opts = Options {
        name: moonlight_host::hostname(),
        capture: "screen".into(),
        display: None,
        audio: "default".into(),
        pin: None,
        encrypt_video: Default::default(),
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| anyhow::anyhow!("{arg} needs a value\n{USAGE}"));
        match arg.as_str() {
            "--name" => opts.name = value()?,
            "--capture" => opts.capture = value()?,
            "--display" => opts.display = Some(value()?),
            "--audio" => opts.audio = value()?,
            "--pin" => opts.pin = Some(value()?),
            "--encrypt-video" => {
                opts.encrypt_video = moonlight_host::VideoEncryption::parse(&value()?).ok_or_else(|| anyhow::anyhow!("--encrypt-video must be 'never', 'remote' or 'always'"))?
            }
            "pin" => return send_pin(&value()?),
            "unpair-all" => {
                let path = state::state_path();
                let mut s = state::HostState::load_or_create(&path)?;
                s.clients.clear();
                s.save(&path)?;
                println!("All clients unpaired.");
                return Ok(());
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => anyhow::bail!("unknown argument {arg}\n{USAGE}"),
        }
    }
    if !matches!(opts.capture.as_str(), "screen" | "kms" | "test" | "noise") {
        anyhow::bail!("--capture must be 'screen', 'kms', 'test' or 'noise'");
    }

    let caps = moonlight_host::probe()?;
    let host = moonlight_host::create(opts, &caps)?;
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        spawn_pin_reader(host.clone());
        tracing::info!("pair from Moonlight and enter the PIN here");
        tokio::select! {
            r = moonlight_host::serve(host.clone()) => r?,
            _ = tokio::signal::ctrl_c() => tracing::info!("shutting down"),
        }
        host.end_session();
        anyhow::Ok(())
    })
}

/// Read 4-digit PINs typed into the terminal while the host runs.
fn spawn_pin_reader(host: std::sync::Arc<Host>) {
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let pin = line.trim();
            if pin.len() == 4 && pin.chars().all(|c| c.is_ascii_digit()) {
                host.pin_tx.send_replace(Some(pin.to_string()));
            } else if !pin.is_empty() {
                eprintln!("PIN must be 4 digits");
            }
        }
    });
}

/// `moonlight-host pin 1234`: hand a PIN to the running host over loopback HTTP.
fn send_pin(pin: &str) -> anyhow::Result<()> {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", DEFAULT_HTTP_PORT))?;
    write!(s, "GET /pin?pin={pin} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut resp = String::new();
    s.read_to_string(&mut resp)?;
    if resp.contains("status_code=\"200\"") {
        println!("PIN sent.");
        Ok(())
    } else {
        anyhow::bail!("host rejected the PIN: {}", resp.lines().last().unwrap_or_default())
    }
}


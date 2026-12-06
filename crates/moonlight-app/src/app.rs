//! Root view: owns all client state and drives the backend.

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AppContext, Context, Entity, Focusable, Image, ImageFormat, SharedString, Subscription, Task,
    Window,
};
use gpuikit::input::{InputState, InputStateEvent, SubmitOn};
use moonlight_client::common::Identity;
use moonlight_client::common::pairing::generate_pin;
use moonlight_client::common::stream_config::StreamConfig;
use moonlight_client::common::xml::{App as HostApp, ServerInfo};
use moonlight_client::discovery::Discovery;
use moonlight_client::store::{SavedHost, Settings, State, Store};
use moonlight_client::{HostAddress, LaunchVerb, NvHttp};

use crate::model::{HostEntry, HostStatus};
use crate::stream::ActiveStream;
use crate::{platform, rt};
use moonlight_stream::decoder::FrameSink;
use moonlight_stream::{Session, SessionEvent, SessionParams, TerminationReason};

const POLL_INTERVAL: Duration = Duration::from_secs(3);
/// Automatic resume attempts after the connection drops.
const MAX_RECONNECTS: u32 = 3;

/// Keyboard / controller navigation input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    Up,
    Down,
    Left,
    Right,
    Activate,
    Back,
    Settings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    Hosts,
    Apps { uuid: String },
    Settings,
    Stream,
}

pub enum Modal {
    AddHost,
    Pairing {
        uuid: String,
        pin: String,
        host_name: String,
    },
    Busy {
        message: SharedString,
    },
    /// Explain the admin-password requirement before enabling the AWDL pause.
    ConfirmAwdl,
    /// Less common per-computer actions (unpair, remove), kept off the card.
    HostOptions {
        uuid: String,
    },
}

#[derive(Clone)]
pub struct Banner {
    /// Short headline ("Could not load apps").
    pub title: SharedString,
    /// The underlying cause, if any ("network error: connection refused").
    pub detail: Option<SharedString>,
    pub is_error: bool,
}

impl Banner {
    /// Split `"Headline: cause"` into title and detail, and drop request URLs
    /// (they carry pairing IDs and are noise to anyone but a developer).
    fn new(message: &str, is_error: bool) -> Self {
        let tidy = tidy_error(message);
        let (title, detail) = match tidy.split_once(": ") {
            Some((t, d)) => (t.to_owned(), Some(d.to_owned())),
            None => (tidy, None),
        };
        Banner {
            title: title.into(),
            detail: detail.map(Into::into),
            is_error,
        }
    }
}

/// Remove `(https://…)` / `for url (…)` fragments from an error string.
pub fn tidy_error(message: &str) -> String {
    let mut out = message.replace(" for url (", " (");
    while let Some(start) = out.find("(http") {
        let end = out[start..].find(')').map_or(out.len(), |e| start + e + 1);
        out.replace_range(start..end, "");
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub struct MoonlightApp {
    pub(crate) store: Arc<Store>,
    pub(crate) identity: Option<Arc<Identity>>,
    pub(crate) hosts: Vec<HostEntry>,
    pub(crate) settings: Settings,
    pub(crate) screen: Screen,
    pub(crate) modal: Option<Modal>,
    pub(crate) banner: Option<Banner>,
    pub(crate) banner_seq: u64,
    pub(crate) settings_scroll: gpui::ScrollHandle,
    /// Focus target for the non-stream screens, so menu actions always have a dispatch path.
    pub(crate) root_focus: gpui::FocusHandle,
    /// The last app launched (for automatic reconnects) and how many we've tried.
    last_launch: Option<(String, HostApp)>,
    reconnects: u32,
    /// Focused card on the hosts / apps grid (keyboard + controller navigation).
    pub(crate) nav: usize,
    /// Show the focus ring (after the first keyboard/controller input).
    pub(crate) nav_active: bool,
    /// Columns of the current grid, measured at render time.
    pub(crate) grid_cols: usize,
    /// Controller navigation while not streaming.
    menu_pad: Option<crate::menupad::MenuPad>,
    _menu_pad_task: Option<gpui::Task<()>>,
    pub(crate) address_input: Entity<InputState>,
    /// Pairing handshakes still in flight, host uuid → PIN. Sunshine keeps a
    /// pending request per client for 5 minutes and rejects new ones with 409,
    /// so a retry must re-show the same PIN instead of starting over.
    pending_pairs: std::collections::HashMap<String, String>,
    pub(crate) stream: Option<ActiveStream>,
    /// `moonlight stream <host> <app>`: launch this once the host is ready.
    pub(crate) auto_stream: Option<(String, String)>,
    _stream_events: Option<Task<()>>,
    _background: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl MoonlightApp {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = Arc::new(Store::default_location());
        let state = store.load().unwrap_or_else(|e| {
            tracing::error!(
                "failed to load {}: {e}; starting fresh",
                store.path().display()
            );
            State::default()
        });
        let stored_identity = state.identity.clone();
        let hosts = state.hosts.into_iter().map(HostEntry::new).collect();

        let address_input = cx.new(|cx| InputState::new_singleline(cx).submit_on(SubmitOn::Enter));
        let submit = cx.subscribe(&address_input, |this, _, event: &InputStateEvent, cx| {
            if matches!(event, InputStateEvent::Submit) {
                this.submit_add_host(cx);
            }
        });
        let mut this = Self {
            store,
            identity: None,
            hosts,
            settings: state.settings,
            screen: Screen::Hosts,
            modal: None,
            banner: None,
            banner_seq: 0,
            settings_scroll: gpui::ScrollHandle::new(),
            root_focus: cx.focus_handle(),
            last_launch: None,
            reconnects: 0,
            nav: 0,
            nav_active: false,
            grid_cols: 1,
            menu_pad: None,
            _menu_pad_task: None,
            address_input,
            pending_pairs: Default::default(),
            stream: None,
            auto_stream: None,
            _stream_events: None,
            _background: Vec::new(),
            _subscriptions: vec![submit],
        };
        this.init_identity(stored_identity, cx);
        let discovery = this.start_discovery(cx);
        let polling = this.start_polling(cx);
        this._background.extend([discovery, polling]);
        this
    }

    // ------------------------------------------------------------ plumbing --

    fn init_identity(
        &mut self,
        stored: Option<moonlight_client::common::identity::StoredIdentity>,
        cx: &mut Context<Self>,
    ) {
        if let Some(stored) = stored {
            match Identity::from_stored(stored) {
                Ok(id) => {
                    self.identity = Some(Arc::new(id));
                    return;
                }
                Err(e) => tracing::warn!("stored identity unusable ({e}); generating a new one"),
            }
        }
        cx.spawn(async move |this, cx| {
            let result = rt::blocking(|| Identity::generate("NVIDIA GameStream Client")).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(id) => {
                        tracing::info!(unique_id = %id.unique_id, "generated client identity");
                        this.identity = Some(Arc::new(id));
                        this.save();
                        this.poll_all(cx);
                    }
                    Err(e) => this.error(format!("Could not create client identity: {e}"), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn save(&self) {
        let state = State {
            identity: self.identity.as_ref().map(|i| i.to_stored()),
            hosts: self.hosts.iter().map(|h| h.saved.clone()).collect(),
            settings: self.settings.clone(),
        };
        if let Err(e) = self.store.save(&state) {
            tracing::error!("failed to save state: {e}");
        }
    }

    pub(crate) fn error(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        let message = message.into();
        tracing::warn!("{message}");
        self.show_banner(Banner::new(&message, true), cx);
    }

    pub(crate) fn info(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.show_banner(Banner::new(&message.into(), false), cx);
    }

    /// Show a toast and dismiss it after a while (longer for errors), unless a
    /// newer one has replaced it.
    fn show_banner(&mut self, banner: Banner, cx: &mut Context<Self>) {
        let ttl = Duration::from_secs(if banner.is_error { 8 } else { 4 });
        self.banner = Some(banner);
        self.banner_seq = self.banner_seq.wrapping_add(1);
        let seq = self.banner_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ttl).await;
            let _ = this.update(cx, |this, cx| {
                if this.banner_seq == seq && this.banner.take().is_some() {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn host(&self, uuid: &str) -> Option<&HostEntry> {
        self.hosts.iter().find(|h| h.uuid() == uuid)
    }

    fn host_mut(&mut self, uuid: &str) -> Option<&mut HostEntry> {
        self.hosts.iter_mut().find(|h| h.uuid() == uuid)
    }

    fn http_for(&self, uuid: &str) -> Option<NvHttp> {
        self.host(uuid)?.http(self.identity.as_ref()?)
    }

    // ----------------------------------------------------------- discovery --

    fn start_discovery(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        rt::spawn(async move {
            let discovery = match Discovery::start() {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!("mDNS discovery unavailable: {e}");
                    return;
                }
            };
            while let Some(host) = discovery.next().await {
                tracing::debug!(name = %host.name, address = %host.address, "mDNS host");
                if tx.send(host).is_err() {
                    break;
                }
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(found) = rx.recv().await {
                let known = this
                    .update(cx, |this, _| {
                        this.hosts
                            .iter()
                            .any(|h| h.saved.addresses.contains(&found.address))
                    })
                    .unwrap_or(true);
                if !known {
                    this.update(cx, |this, cx| this.probe_address(found.address, false, cx))
                        .ok();
                }
            }
        })
    }

    fn start_polling(&mut self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, |this, cx| this.poll_all(cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(POLL_INTERVAL).await;
            }
        })
    }

    /// Query `/serverinfo` at `address` and add or update the matching host.
    pub(crate) fn probe_address(
        &mut self,
        address: HostAddress,
        manual: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(identity) = self.identity.clone() else {
            if manual {
                self.error(
                    "Still generating the client identity, try again in a moment.",
                    cx,
                );
            }
            return;
        };
        cx.spawn(async move |this, cx| {
            let addr = address.clone();
            let result = rt::io(async move {
                let mut http = NvHttp::new(addr, identity, None)?;
                http.server_info(false).await
            })
            .await;
            this.update(cx, |this, cx| match result {
                Ok(info) => {
                    let uuid = this.upsert_host(address, info, manual);
                    if manual {
                        this.modal = None;
                        let name = this
                            .host(&uuid)
                            .map(|h| h.saved.name.clone())
                            .unwrap_or_default();
                        this.info(format!("Added {name}"), cx);
                    }
                    this.poll_host(&uuid, cx);
                    cx.notify();
                }
                Err(e) if manual => {
                    this.modal = Some(Modal::AddHost);
                    this.error(format!("Could not reach {address}: {e}"), cx);
                }
                Err(e) => tracing::debug!("probe of {address} failed: {e}"),
            })
            .ok();
        })
        .detach();
    }

    fn upsert_host(&mut self, address: HostAddress, info: ServerInfo, manual: bool) -> String {
        let uuid = info.uuid.clone();
        let entry = match self.hosts.iter().position(|h| h.uuid() == uuid) {
            Some(i) => &mut self.hosts[i],
            None => {
                self.hosts.push(HostEntry::new(SavedHost {
                    uuid: uuid.clone(),
                    name: info.hostname.clone(),
                    mac: None,
                    addresses: Vec::new(),
                    manual_address: None,
                    https_port: None,
                    server_cert_pem: None,
                    is_nvidia_software: false,
                    bitrate_scale: 1.0,
                }));
                self.hosts.last_mut().unwrap()
            }
        };
        entry.saved.addresses.retain(|a| a != &address);
        entry.saved.addresses.insert(0, address.clone());
        entry.saved.addresses.truncate(4);
        if manual {
            entry.saved.manual_address = Some(address);
        }
        Self::apply_info(entry, info);
        self.save();
        uuid
    }

    fn apply_info(entry: &mut HostEntry, info: ServerInfo) {
        entry.saved.name = info.hostname.clone();
        entry.saved.mac = info.mac.clone().or(entry.saved.mac.take());
        entry.saved.https_port = Some(info.https_port);
        entry.saved.is_nvidia_software = info.is_nvidia_software;
        entry.status = HostStatus::Online;
        entry.info = Some(info);
    }

    pub(crate) fn poll_all(&mut self, cx: &mut Context<Self>) {
        let uuids: Vec<String> = self.hosts.iter().map(|h| h.uuid().to_owned()).collect();
        for uuid in uuids {
            self.poll_host(&uuid, cx);
        }
    }

    fn poll_host(&mut self, uuid: &str, cx: &mut Context<Self>) {
        let Some(identity) = self.identity.clone() else {
            return;
        };
        let Some(entry) = self.host_mut(uuid) else {
            return;
        };
        if entry.poll_in_flight {
            return;
        }
        entry.poll_in_flight = true;
        let saved = entry.saved.clone();
        let uuid = uuid.to_owned();
        cx.spawn(async move |this, cx| {
            // Try each known address; first answer from the right host wins.
            let result = rt::io(async move {
                let mut probe = HostEntry::new(saved);
                for address in probe.addresses() {
                    probe.saved.addresses = vec![address.clone()];
                    let Some(mut http) = probe.http(&identity) else {
                        continue;
                    };
                    if let Ok(info) = http.server_info(true).await
                        && info.uuid == probe.saved.uuid
                    {
                        return Some((address, info));
                    }
                }
                None
            })
            .await;
            this.update(cx, |this, cx| {
                let Some(entry) = this.host_mut(&uuid) else {
                    return;
                };
                entry.poll_in_flight = false;
                match result {
                    Some((address, info)) => {
                        let first_contact = entry.status != HostStatus::Online;
                        entry.saved.addresses.retain(|a| a != &address);
                        entry.saved.addresses.insert(0, address);
                        Self::apply_info(entry, info);
                        if first_contact && entry.is_paired() && entry.apps.is_empty() {
                            this.load_apps(&uuid, cx);
                        }
                    }
                    None => entry.status = HostStatus::Offline,
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ------------------------------------------------------------- actions --

    pub(crate) fn open_host(&mut self, uuid: &str, cx: &mut Context<Self>) {
        let Some(host) = self.host(uuid) else { return };
        if host.status == HostStatus::Offline {
            self.error(format!("{} is offline", host.saved.name), cx);
            return;
        }
        if host.is_paired() {
            self.screen = Screen::Apps {
                uuid: uuid.to_owned(),
            };
            self.load_apps(uuid, cx);
        } else {
            self.start_pairing(uuid, cx);
        }
        cx.notify();
    }

    pub(crate) fn start_pairing(&mut self, uuid: &str, cx: &mut Context<Self>) {
        let Some(host) = self.host(uuid) else { return };
        let host_name = host.saved.name.clone();

        // A handshake for this host is already waiting on the PIN: just show it again.
        if let Some(pin) = self.pending_pairs.get(uuid).cloned() {
            self.modal = Some(Modal::Pairing {
                uuid: uuid.to_owned(),
                pin,
                host_name,
            });
            self.banner = None;
            cx.notify();
            return;
        }

        let Some(info) = host.info.clone() else {
            self.error("Host has not responded yet", cx);
            return;
        };
        if info.current_game != 0 {
            self.error("You cannot pair while a game is running on the host.", cx);
            return;
        }
        let Some(mut http) = self.http_for(uuid) else {
            return;
        };
        let pin = generate_pin();
        self.pending_pairs.insert(uuid.to_owned(), pin.clone());
        self.modal = Some(Modal::Pairing {
            uuid: uuid.to_owned(),
            pin: pin.clone(),
            host_name,
        });
        self.banner = None;
        cx.notify();

        let uuid = uuid.to_owned();
        cx.spawn(async move |this, cx| {
            let result = rt::io(async move { http.pair(&info.app_version, &pin).await }).await;
            this.update(cx, |this, cx| {
                this.pending_pairs.remove(&uuid);
                if matches!(&this.modal, Some(Modal::Pairing { uuid: u, .. }) if *u == uuid) {
                    this.modal = None;
                }
                match result {
                    Ok(cert) => {
                        let name = if let Some(entry) = this.host_mut(&uuid) {
                            entry.saved.server_cert_pem = Some(cert.pem);
                            if let Some(info) = &mut entry.info {
                                info.paired = true;
                            }
                            entry.saved.name.clone()
                        } else {
                            String::new()
                        };
                        this.save();
                        this.info(format!("Paired with {name}"), cx);
                        this.screen = Screen::Apps { uuid: uuid.clone() };
                        this.load_apps(&uuid, cx);
                    }
                    Err(e) => this.error(format!("Pairing failed: {e}"), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Hide the PIN dialog. The GameStream protocol has no way to abort a
    /// pending pairing request, so the handshake keeps waiting (up to the
    /// host's 5 minute limit); clicking the host again shows the same PIN.
    pub(crate) fn cancel_pairing(&mut self, cx: &mut Context<Self>) {
        if let Some(Modal::Pairing { host_name, .. }) = self.modal.take() {
            self.info(
                format!("Pairing with {host_name} stays pending for up to 5 minutes. Click it again to see the PIN."),
                cx,
            );
        }
        cx.notify();
    }

    pub(crate) fn wake_host(&mut self, uuid: &str, cx: &mut Context<Self>) {
        let Some(host) = self.host(uuid) else { return };
        let Some(mac) = host
            .saved
            .mac
            .as_deref()
            .and_then(moonlight_client::wol::parse_mac)
        else {
            self.error("No MAC address known for this host", cx);
            return;
        };
        let last_ip = host.addresses().iter().find_map(|a| a.host.parse().ok());
        let name = host.saved.name.clone();
        match moonlight_client::wol::wake(mac, last_ip) {
            Ok(()) => self.info(
                format!("Sent Wake-on-LAN to {name}. It may take a minute to come online."),
                cx,
            ),
            Err(e) => self.error(format!("Wake-on-LAN failed: {e}"), cx),
        }
    }

    pub(crate) fn unpair(&mut self, uuid: &str, cx: &mut Context<Self>) {
        if let Some(http) = self.http_for(uuid) {
            rt::spawn(async move { http.unpair().await });
        }
        if let Some(entry) = self.host_mut(uuid) {
            entry.saved.server_cert_pem = None;
            entry.apps.clear();
            entry.box_art.clear();
            if let Some(info) = &mut entry.info {
                info.paired = false;
            }
        }
        if self.screen
            == (Screen::Apps {
                uuid: uuid.to_owned(),
            })
        {
            self.screen = Screen::Hosts;
        }
        self.save();
        cx.notify();
    }

    pub(crate) fn remove_host(&mut self, uuid: &str, cx: &mut Context<Self>) {
        self.unpair(uuid, cx);
        self.hosts.retain(|h| h.uuid() != uuid);
        self.save();
        cx.notify();
    }

    pub(crate) fn load_apps(&mut self, uuid: &str, cx: &mut Context<Self>) {
        let Some(http) = self.http_for(uuid) else {
            return;
        };
        let Some(entry) = self.host_mut(uuid) else {
            return;
        };
        if entry.apps_loading {
            return;
        }
        entry.apps_loading = true;
        entry.apps_error = None;
        let uuid = uuid.to_owned();
        cx.spawn(async move |this, cx| {
            let http2 = http.clone();
            let result = rt::io(async move { http2.app_list().await }).await;
            let apps = this
                .update(cx, |this, cx| {
                    let Some(entry) = this.host_mut(&uuid) else {
                        return None;
                    };
                    entry.apps_loading = false;
                    let out = match result {
                        Ok(apps) => {
                            entry.apps = apps.clone();
                            Some(apps)
                        }
                        Err(e) => {
                            let unauthorized = e.is_unauthorized();
                            tracing::warn!("could not load apps: {e}");
                            entry.apps_error = Some(tidy_error(&e.to_string()));
                            if unauthorized {
                                this.error("This computer no longer recognises this device: pair again to stream", cx);
                                this.unpair(&uuid, cx);
                            }
                            None
                        }
                    };
                    cx.notify();
                    out
                })
                .ok()
                .flatten();

            // Box art: fetch concurrently on the I/O runtime, apply as each lands.
            let Some(apps) = apps else { return };
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            for app in apps {
                let http = http.clone();
                let tx = tx.clone();
                let host_uuid = uuid.clone();
                rt::spawn(async move {
                    // Show the cached copy instantly, then refresh from the host.
                    let cached = moonlight_client::boxart::load(&host_uuid, app.id);
                    if let Some(c) = &cached {
                        let _ = tx.send((app.id, c.clone()));
                    }
                    if let Ok(bytes) = http.app_asset(app.id).await
                        && cached.as_deref() != Some(&bytes[..])
                    {
                        moonlight_client::boxart::store(&host_uuid, app.id, &bytes);
                        let _ = tx.send((app.id, bytes));
                    }
                });
            }
            drop(tx);
            while let Some((id, bytes)) = rx.recv().await {
                let image = Arc::new(Image::from_bytes(ImageFormat::Png, bytes));
                let alive = this
                    .update(cx, |this, cx| {
                        if let Some(entry) = this.host_mut(&uuid) {
                            entry.box_art.insert(id, image);
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn stream_config(&self, uuid: &str) -> StreamConfig {
        let s = &self.settings;
        let scale = self.host(uuid).map(|h| h.saved.bitrate_scale).unwrap_or(1.0).clamp(0.3, 1.0);
        // Only offer codecs the local decoder can actually handle.
        let mut video_formats = s.video_formats & decoder_formats();
        if video_formats.is_empty() {
            video_formats = moonlight_client::common::stream_config::VideoFormats::H264;
        }
        // HDR: offer 10-bit formats (the renderer shows PQ/HLG with EDR on capable displays).
        use moonlight_client::common::stream_config::VideoFormats as Vf;
        if s.hdr {
            video_formats |= (Vf::H265_MAIN10 | Vf::AV1_MAIN10) & decoder_formats() & {
                let mut want = Vf::empty();
                if s.video_formats.contains(Vf::H265) {
                    want |= Vf::H265_MAIN10;
                }
                if s.video_formats.contains(Vf::AV1_MAIN8) {
                    want |= Vf::AV1_MAIN10;
                }
                want
            };
        } else {
            video_formats &= !Vf::MASK_10BIT;
        }
        StreamConfig {
            width: s.width,
            height: s.height,
            fps: s.fps,
            // "Auto" = the default for the mode, scaled by what this network has sustained.
            bitrate_kbps: s.bitrate_kbps.unwrap_or_else(|| (StreamConfig::default_bitrate(s.width, s.height, s.fps) as f32 * scale) as u32),
            audio: s.audio,
            video_formats,
            hdr: s.hdr,
            local_audio: s.local_audio,
            optimize_game_settings: s.optimize_game_settings,
            ..StreamConfig::default()
        }
    }

    pub(crate) fn launch(
        &mut self,
        uuid: &str,
        app: HostApp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.host(uuid) else { return };
        let running = host.running_app();
        if running.is_some_and(|r| r != app.id) {
            self.error("Another app is running on this host. Quit it first.", cx);
            return;
        }
        let Some(info) = host.info.clone() else {
            self.error("Host has not responded yet", cx);
            return;
        };
        let verb = if running == Some(app.id) {
            LaunchVerb::Resume
        } else {
            LaunchVerb::Launch
        };
        let is_gfe = host.saved.is_nvidia_software;
        let address = host.addresses().into_iter().next();
        let Some(http) = self.http_for(uuid) else {
            return;
        };
        let Some(address) = address else { return };
        let config = self.stream_config(uuid);
        self.last_launch = Some((uuid.to_owned(), app.clone()));
        let mute_audio = self.settings.mute_audio;
        let verb_label = if verb == LaunchVerb::Resume {
            "Resuming"
        } else {
            "Starting"
        };
        self.modal = Some(Modal::Busy {
            message: format!("{verb_label} {}…", app.title).into(),
        });
        self.banner = None;
        cx.notify();

        let uuid = uuid.to_owned();
        let sink = Arc::new(FrameSink::default());
        sink.set_pacing(self.settings.frame_pacing);
        cx.spawn_in(window, async move |this, cx| {
            // 1. Ask the host to start (or resume) the app.
            let launch_config = config.clone();
            let launched =
                rt::io(async move { http.launch(verb, app.id, &launch_config, is_gfe, 0x1).await })
                    .await;
            let session_url = match launched {
                Ok(url) => url,
                Err(e) => {
                    this.update(cx, |this, cx| {
                        this.modal = None;
                        this.error(format!("Launch failed: {e}"), cx);
                    })
                    .ok();
                    return;
                }
            };
            this.update(cx, |this, cx| {
                this.modal = Some(Modal::Busy {
                    message: format!("Connecting to {}…", app.title).into(),
                });
                cx.notify();
            })
            .ok();

            // 2. Handshake + start the stream threads (blocking network work).
            let decoder_sink = sink.clone();
            let stream_size = (config.width, config.height & !1);
            let started = rt::blocking(move || {
                let host_ip = resolve_host(&address.host)?;
                let params = SessionParams {
                    host: host_ip,
                    session_url,
                    app_version: info.app_version.clone(),
                    server_codec_support: info.codec_support.bits(),
                    config,
                    mute_audio,
                };
                Session::start(params, make_decoder(decoder_sink)).map_err(|e| e.to_string())
            })
            .await;

            this.update_in(cx, |this, window, cx| {
                this.modal = None;
                match started {
                    Ok(session) => this.begin_stream(
                        uuid.clone(),
                        app.title.clone(),
                        session,
                        sink,
                        stream_size,
                        window,
                        cx,
                    ),
                    Err(e) => this.error(format!("Could not start the stream: {e}"), cx),
                }
                this.poll_host(&uuid, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn begin_stream(
        &mut self,
        uuid: String,
        app_title: String,
        session: Session,
        sink: Arc<FrameSink>,
        stream_size: (u32, u32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let events = session.events.clone();
        let focus = cx.focus_handle();
        // The stream's own poller takes over the controllers.
        self.menu_pad = None;
        self._menu_pad_task = None;
        let mut stream = ActiveStream::new(
            uuid,
            app_title,
            session,
            sink,
            focus.clone(),
            stream_size,
            self.settings.relative_mouse,
            self.settings.show_stats,
            self.settings.log_stats || std::env::var_os("MOONLIGHT_STATS_LOG").is_some(),
        );
        platform::set_vsync(window, self.settings.vsync);
        if !self.settings.vsync {
            stream.sink.set_pacing(false);
        }
        #[cfg(target_os = "macos")]
        if self.settings.pause_awdl {
            self.info("Pausing AirDrop for this stream — macOS will ask for your administrator password.", cx);
            // The admin prompt blocks; run it off the UI thread and attach the guard after.
            let (tx, rx) = futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let _ = tx.send(platform::AwdlGuard::start());
            });
            cx.spawn(async move |this, cx| {
                let result = rx.await;
                this.update(cx, |this, cx| match result {
                    Ok(Ok(guard)) => match this.stream.as_mut() {
                        Some(s) => {
                            s.awdl = Some(guard);
                            this.banner = None;
                            cx.notify();
                        }
                        None => drop(guard),
                    },
                    Ok(Err(e)) if e.contains("-128") => this.info("AirDrop stays on for this stream (password prompt cancelled).", cx),
                    Ok(Err(e)) => this.error(format!("Couldn't pause AirDrop: {e}"), cx),
                    Err(_) => {}
                })
                .ok();
            })
            .detach();
        }
        if self.settings.fullscreen && !window.is_fullscreen() {
            window.toggle_fullscreen();
            stream.entered_fullscreen = true;
        }
        // macOS detaches the pointer in place; Windows/X11 anchor at the cursor, so
        // there capture starts on the first click inside the stream instead.
        if stream.relative_mouse && cfg!(target_os = "macos") {
            platform::set_mouse_captured(true);
            platform::set_cursor_hidden(true);
        }
        self.stream = Some(stream);
        self.screen = Screen::Stream;
        window.focus(&focus, cx);

        // Forward session events (termination, rumble, ...) to the UI thread.
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                let ev = match events.try_recv() {
                    Ok(ev) => ev,
                    Err(crossbeam_channel::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(20))
                            .await;
                        continue;
                    }
                    Err(crossbeam_channel::TryRecvError::Disconnected) => break,
                };
                let done = matches!(ev, SessionEvent::Terminated(_));
                let alive = this
                    .update_in(cx, |this, window, cx| match ev {
                        SessionEvent::Terminated(reason) => {
                            this.end_stream(Some(reason), window, cx)
                        }
                        SessionEvent::Rumble {
                            controller,
                            low_freq,
                            high_freq,
                        } => {
                            if let Some(pads) =
                                this.stream.as_ref().and_then(|s| s.gamepads.as_ref())
                            {
                                pads.rumble(controller, low_freq, high_freq);
                            }
                        }
                        SessionEvent::RumbleTriggers {
                            controller,
                            left,
                            right,
                        } => {
                            if let Some(pads) =
                                this.stream.as_ref().and_then(|s| s.gamepads.as_ref())
                            {
                                pads.rumble_triggers(controller, left, right);
                            }
                        }
                        SessionEvent::SetMotionEvent {
                            controller,
                            motion_type,
                            report_rate_hz,
                        } => {
                            if let Some(pads) =
                                this.stream.as_ref().and_then(|s| s.gamepads.as_ref())
                            {
                                pads.set_motion(controller, motion_type, report_rate_hz);
                            }
                        }
                        SessionEvent::SetLed { controller, rgb } => {
                            if let Some(pads) =
                                this.stream.as_ref().and_then(|s| s.gamepads.as_ref())
                            {
                                pads.set_led(controller, rgb);
                            }
                        }
                        SessionEvent::AdaptiveTriggers(t) => {
                            if let Some(pads) =
                                this.stream.as_ref().and_then(|s| s.gamepads.as_ref())
                            {
                                pads.adaptive_triggers(t);
                            }
                        }
                        other => tracing::debug!(?other, "session event"),
                    })
                    .is_ok();
                if done || !alive {
                    break;
                }
            }
        });
        self._stream_events = Some(task);
        cx.notify();
    }

    /// Leave the stream view and tear the session down. `reason` is set when
    /// the host ended it.
    pub(crate) fn end_stream(
        &mut self,
        reason: Option<TerminationReason>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut stream) = self.stream.take() else {
            return;
        };
        platform::set_mouse_captured(false);
        platform::set_cursor_hidden(false);
        platform::set_vsync(window, true);
        if stream.entered_fullscreen && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        let ran_for = stream.started.elapsed();
        if let Some(session) = stream.session.take() {
            self.learn_bitrate(&stream.uuid, &session, ran_for);
            // Joining the stream threads can take ~100 ms; keep it off the UI thread.
            std::thread::spawn(move || session.stop());
        }
        if ran_for > Duration::from_secs(30) {
            self.reconnects = 0;
        }
        self._stream_events = None;
        let uuid = stream.uuid.clone();
        self.screen = Screen::Apps { uuid: uuid.clone() };
        let reconnect = matches!(reason, Some(TerminationReason::ConnectionLost)) && self.reconnects < MAX_RECONNECTS;
        match reason {
            None | Some(TerminationReason::Graceful) => {
                if let Some(r) = reason {
                    self.info(r.to_string(), cx);
                }
            }
            Some(_) if reconnect => {
                self.reconnects += 1;
                self.info(format!("Connection lost — reconnecting ({}/{MAX_RECONNECTS})…", self.reconnects), cx);
            }
            Some(r) => self.error(r.to_string(), cx),
        }
        self.poll_host(&uuid, cx);
        if reconnect && let Some((uuid, app)) = self.last_launch.clone() {
            // Give the network a moment, then resume the same app.
            let delay = Duration::from_millis(1500 * self.reconnects as u64);
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(delay).await;
                this.update_in(cx, |this, window, cx| {
                    if this.stream.is_none() && this.modal.is_none() {
                        this.launch(&uuid, app, window, cx);
                    }
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    /// Adjust this host's "Auto" bitrate from how the session went.
    fn learn_bitrate(&mut self, uuid: &str, session: &Session, ran_for: Duration) {
        use std::sync::atomic::Ordering::Relaxed;
        if self.settings.bitrate_kbps.is_some() || ran_for < Duration::from_secs(20) {
            return;
        }
        let s = &session.stats;
        let frames = s.frames_received.load(Relaxed).max(1);
        let bad = s.frames_lost.load(Relaxed) + s.idr_requests.load(Relaxed);
        let loss = bad as f64 / frames as f64;
        let Some(host) = self.host_mut(uuid) else { return };
        let old = host.saved.bitrate_scale;
        let new = if loss > 0.01 {
            (old * 0.85).max(0.3)
        } else if loss < 0.001 && ran_for > Duration::from_secs(120) {
            (old * 1.1).min(1.0)
        } else {
            old
        };
        if (new - old).abs() > f32::EPSILON {
            tracing::info!(host = uuid, loss, old, new, "auto bitrate adjusted");
            host.saved.bitrate_scale = new;
            self.save();
        }
    }

    /// Start controller navigation for the library (idempotent; off while streaming).
    pub(crate) fn ensure_menu_pad(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu_pad.is_some() || self.stream.is_some() || std::env::var_os("MOONLIGHT_FLOATING").is_some() {
            return;
        }
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        self.menu_pad = Some(crate::menupad::MenuPad::start(tx));
        let window = window.window_handle();
        self._menu_pad_task = Some(cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            while let Some(nav) = rx.next().await {
                let ok = window.update(cx, |_, window, cx| this.update(cx, |this, cx| this.navigate(nav, window, cx)).is_ok());
                if !matches!(ok, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Move the focus / activate / go back on the current screen.
    pub(crate) fn navigate(&mut self, nav: Nav, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() || self.stream.is_some() {
            return;
        }
        let count = match &self.screen {
            Screen::Hosts => self.hosts.len(),
            Screen::Apps { uuid } => self.host(uuid).map(|h| h.apps.len()).unwrap_or(0),
            _ => 0,
        };
        match nav {
            Nav::Back => {
                if self.screen != Screen::Hosts {
                    self.screen = Screen::Hosts;
                    self.nav = 0;
                }
            }
            Nav::Settings => {
                self.screen = if self.screen == Screen::Settings { Screen::Hosts } else { Screen::Settings };
                self.nav = 0;
            }
            Nav::Activate if self.nav_active && count > 0 => {
                let ix = self.nav.min(count - 1);
                match self.screen.clone() {
                    Screen::Hosts => {
                        let uuid = self.hosts[ix].uuid().to_owned();
                        self.nav = 0;
                        self.open_host(&uuid, cx);
                    }
                    Screen::Apps { uuid } => {
                        if let Some(app) = self.host(&uuid).and_then(|h| h.apps.get(ix).cloned()) {
                            self.launch(&uuid, app, window, cx);
                        }
                    }
                    _ => {}
                }
            }
            _ if count == 0 => {}
            // The first key/button press just reveals the focus ring.
            _ if !self.nav_active => self.nav_active = true,
            dir => {
                let cols = self.grid_cols.max(1) as isize;
                let step = match dir {
                    Nav::Left => -1,
                    Nav::Right => 1,
                    Nav::Up => -cols,
                    Nav::Down => cols,
                    _ => 0,
                };
                self.nav = (self.nav as isize + step).clamp(0, count as isize - 1) as usize;
            }
        }
        cx.notify();
    }

    /// Window-scoped handlers for the menu / shortcut / toolbar actions.
    pub(crate) fn with_actions(el: gpui::Stateful<gpui::Div>, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        use crate::menu::*;
        use gpui::InteractiveElement;
        el.on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
            if this.stream.is_none() {
                this.screen = Screen::Settings;
                cx.notify();
            }
        }))
        .on_action(cx.listener(|this, _: &ShowHosts, _, cx| {
            if this.stream.is_none() {
                this.screen = Screen::Hosts;
                cx.notify();
            }
        }))
        .on_action(cx.listener(|this, _: &Disconnect, window, cx| this.end_stream(None, window, cx)))
        .on_action(cx.listener(|this, _: &DisconnectAndQuitApp, window, cx| this.disconnect_and_quit(window, cx)))
        .on_action(cx.listener(|this, _: &ToggleStats, _, cx| this.toggle_stats(cx)))
        .on_action(cx.listener(|this, _: &ToggleStatsLog, _, cx| this.toggle_stats_log(cx)))
        .on_action(cx.listener(|this, _: &ToggleMouseCapture, _, cx| this.toggle_mouse_capture(cx)))
        .on_action(cx.listener(|_, _: &ToggleFullscreen, window, _| window.toggle_fullscreen()))
        .on_action(cx.listener(|_, _: &Minimize, window, _| window.minimize_window()))
        .on_action(cx.listener(|_, _: &Zoom, window, _| window.zoom_window()))
    }

    pub(crate) fn quit_app(&mut self, uuid: &str, cx: &mut Context<Self>) {
        let Some(http) = self.http_for(uuid) else {
            return;
        };
        self.modal = Some(Modal::Busy {
            message: "Quitting…".into(),
        });
        cx.notify();
        let uuid = uuid.to_owned();
        cx.spawn(async move |this, cx| {
            let result = rt::io(async move { http.quit_app().await }).await;
            this.update(cx, |this, cx| {
                this.modal = None;
                match result {
                    Ok(()) => this.info("App quit", cx),
                    Err(e) => this.error(format!("Quit failed: {e}"), cx),
                }
                this.poll_host(&uuid, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn open_add_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address_input
            .update(cx, |input, cx| input.set_content("", cx));
        self.modal = Some(Modal::AddHost);
        let handle = self.address_input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    pub(crate) fn submit_add_host(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.modal, Some(Modal::AddHost)) {
            return;
        }
        let text = self.address_input.read(cx).content().to_owned();
        match HostAddress::parse(&text) {
            Some(address) => {
                self.modal = Some(Modal::Busy {
                    message: format!("Connecting to {address}…").into(),
                });
                self.banner = None;
                self.probe_address(address, true, cx);
                cx.notify();
            }
            None => self.error("Enter an IP address or hostname", cx),
        }
    }

    /// Drive `moonlight stream <host> <app>`: called every render until it fires.
    pub(crate) fn maybe_auto_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Debug / screenshots: MOONLIGHT_OPEN=settings | library (first paired host's apps).
        static OPENED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if let Ok(target) = std::env::var("MOONLIGHT_OPEN")
            && !OPENED.load(std::sync::atomic::Ordering::Relaxed)
        {
            if target == "settings" {
                self.screen = Screen::Settings;
                OPENED.store(true, std::sync::atomic::Ordering::Relaxed);
            } else if let Some(uuid) = self.hosts.iter().find(|h| h.status == HostStatus::Online && h.is_paired()).map(|h| h.uuid().to_owned()) {
                OPENED.store(true, std::sync::atomic::Ordering::Relaxed);
                self.open_host(&uuid, cx);
            }
        }
        let Some((host_q, app_q)) = self.auto_stream.clone() else {
            return;
        };
        let Some(host) = self.hosts.iter().find(|h| {
            h.saved.name.eq_ignore_ascii_case(&host_q)
                || h.addresses().iter().any(|a| a.host == host_q)
                || h.uuid() == host_q
        }) else {
            return;
        };
        if host.status != HostStatus::Online {
            return;
        }
        let uuid = host.uuid().to_owned();
        if !host.is_paired() {
            self.auto_stream = None;
            self.error(
                format!("{} is not paired; pair it first", host.saved.name),
                cx,
            );
            return;
        }
        if host.apps.is_empty() {
            self.load_apps(&uuid, cx);
            return;
        }
        self.auto_stream = None;
        match host
            .apps
            .iter()
            .find(|a| a.title.eq_ignore_ascii_case(&app_q))
            .cloned()
        {
            Some(app) => {
                self.screen = Screen::Apps { uuid: uuid.clone() };
                self.launch(&uuid, app, window, cx);
            }
            None => self.error(
                format!("No app named \"{app_q}\" on {}", host.saved.name),
                cx,
            ),
        }
    }

    pub(crate) fn update_settings(
        &mut self,
        f: impl FnOnce(&mut Settings),
        cx: &mut Context<Self>,
    ) {
        f(&mut self.settings);
        self.save();
        cx.notify();
    }
}

fn resolve_host(host: &str) -> Result<std::net::IpAddr, String> {
    if let Ok(ip) = host.parse() {
        return Ok(ip);
    }
    use std::net::ToSocketAddrs;
    (host, 0)
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {host}: {e}"))?
        .map(|a| a.ip())
        .min_by_key(|ip| !ip.is_ipv4())
        .ok_or_else(|| format!("cannot resolve {host}"))
}

/// Use FFmpeg instead of VideoToolbox on macOS (`--features ffmpeg` + `MOONLIGHT_DECODER=ffmpeg`).
#[cfg(all(target_os = "macos", feature = "ffmpeg"))]
fn use_ffmpeg() -> bool {
    std::env::var("MOONLIGHT_DECODER").as_deref() == Ok("ffmpeg")
}

/// The platform video decoder: VideoToolbox on macOS (zero-copy), FFmpeg elsewhere.
fn make_decoder(sink: Arc<FrameSink>) -> Box<dyn moonlight_stream::VideoDecoder> {
    #[cfg(target_os = "macos")]
    {
        #[cfg(feature = "ffmpeg")]
        if use_ffmpeg() {
            return Box::new(moonlight_stream::decoder::ffmpeg::FfmpegDecoder::new(
                sink, true,
            ));
        }
        Box::new(moonlight_stream::decoder::videotoolbox::VideoToolboxDecoder::new(sink))
    }
    #[cfg(not(target_os = "macos"))]
    {
        use moonlight_stream::decoder::ffmpeg::{FfmpegDecoder, Output};
        // Windows: decode straight into textures on the renderer's D3D11 device
        // (zero-copy). Elsewhere: NV12 planes, converted to RGB on the GPU.
        #[cfg(target_os = "windows")]
        let output = match gpui::d3d11_device() {
            0 => Output::Nv12,
            device => Output::D3d11 { device },
        };
        #[cfg(not(target_os = "windows"))]
        let output = Output::Nv12;
        Box::new(FfmpegDecoder::with_output(sink, true, output))
    }
}

/// Codecs the platform decoder can handle.
fn decoder_formats() -> moonlight_client::common::stream_config::VideoFormats {
    #[cfg(target_os = "macos")]
    {
        #[cfg(feature = "ffmpeg")]
        if use_ffmpeg() {
            return moonlight_stream::decoder::ffmpeg::FfmpegDecoder::supported_formats();
        }
        moonlight_stream::decoder::videotoolbox::supported_formats()
    }
    #[cfg(not(target_os = "macos"))]
    {
        moonlight_stream::decoder::ffmpeg::FfmpegDecoder::supported_formats()
    }
}

#[cfg(test)]
mod tests {
    use super::tidy_error;

    #[test]
    fn tidy_error_strips_request_urls() {
        assert_eq!(
            tidy_error("network error: error sending request for url (https://10.0.0.175:47984/applist?uniqueid=7ADC&uuid=75fc)"),
            "network error: error sending request"
        );
        assert_eq!(tidy_error("plain message"), "plain message");
    }
}

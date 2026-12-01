//! Moonlight Host — a desktop app around `moonlight-host`: status, pairing PIN
//! entry, paired clients, apps, live session statistics, start at login.
//!
//! The host itself runs on a background tokio runtime; the UI polls its state
//! twice a second.

mod login;
#[allow(dead_code)]
#[path = "../../moonlight-app/src/ui/style.rs"]
mod style;

use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, Application, Bounds, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, TitlebarOptions, Window, WindowBounds, WindowOptions, div, point, px, size,
};
use gpuikit::elements::text_field::text_field;
use gpuikit::input::{InputState, InputStateEvent, SubmitOn};
use moonlight_host::{Capabilities, Host, Options};
use style::*;
use tracing_subscriber::EnvFilter;

enum Phase {
    Starting,
    Running { host: Arc<Host>, caps: Capabilities },
    Failed(String),
}

struct HostApp {
    phase: Phase,
    pin: Entity<InputState>,
    app_title: Entity<InputState>,
    app_command: Entity<InputState>,
    login: bool,
    notice: Option<String>,
    addresses: Vec<String>,
    _tasks: Vec<gpui::Task<()>>,
    _subs: Vec<gpui::Subscription>,
}

/// The LAN address clients should use (route lookup only; nothing is sent).
fn lan_addresses() -> Vec<String> {
    let mut out = Vec::new();
    for probe in ["192.0.2.1:9", "[2001:db8::1]:9"] {
        let bind = if probe.starts_with('[') { "[::]:0" } else { "0.0.0.0:0" };
        if let Ok(s) = std::net::UdpSocket::bind(bind)
            && s.connect(probe).is_ok()
            && let Ok(a) = s.local_addr()
            && !a.ip().is_loopback()
            && !a.ip().is_unspecified()
        {
            out.push(a.ip().to_string());
        }
    }
    out
}

impl HostApp {
    fn new(cx: &mut Context<Self>) -> Self {
        let pin = cx.new(|cx| InputState::new_singleline(cx).submit_on(SubmitOn::Enter));
        let app_title = cx.new(|cx| InputState::new_singleline(cx).submit_on(SubmitOn::Enter));
        let app_command = cx.new(|cx| InputState::new_singleline(cx).submit_on(SubmitOn::Enter));
        let subs = vec![
            cx.subscribe(&pin, |this, _, e: &InputStateEvent, cx| {
                if matches!(e, InputStateEvent::Submit) {
                    this.submit_pin(cx);
                }
            }),
            cx.subscribe(&app_command, |this, _, e: &InputStateEvent, cx| {
                if matches!(e, InputStateEvent::Submit) {
                    this.add_app(cx);
                }
            }),
        ];

        // Probe encoders and start the servers off the UI thread.
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::Builder::new()
            .name("host-runtime".into())
            .spawn(move || {
                let started = (|| {
                    let caps = moonlight_host::probe()?;
                    let name = std::env::var("MOONLIGHT_HOST_NAME").unwrap_or_else(|_| moonlight_host::hostname());
                    let host = moonlight_host::create(Options { name, capture: "screen".into(), display: None, audio: "default".into(), pin: None }, &caps)?;
                    anyhow::Ok((host, caps))
                })();
                let (host, caps) = match started {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = tx.send(Err(format!("{e:#}")));
                        return;
                    }
                };
                let _ = tx.send(Ok((host.clone(), caps)));
                let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
                if let Err(e) = rt.block_on(moonlight_host::serve(host)) {
                    tracing::error!("host stopped: {e:#}");
                }
            })
            .expect("spawn host thread");
        let start = cx.spawn(async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| Err("host thread exited".into()));
            this.update(cx, |this, cx| {
                this.phase = match result {
                    Ok((host, caps)) => Phase::Running { host, caps },
                    Err(e) => Phase::Failed(e),
                };
                cx.notify();
            })
            .ok();
        });
        // Refresh pairing requests, sessions and stats.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            phase: Phase::Starting,
            pin,
            app_title,
            app_command,
            login: login::enabled(),
            notice: None,
            addresses: lan_addresses(),
            _tasks: vec![start, tick],
            _subs: subs,
        }
    }

    fn host(&self) -> Option<&Arc<Host>> {
        match &self.phase {
            Phase::Running { host, .. } => Some(host),
            _ => None,
        }
    }

    fn submit_pin(&mut self, cx: &mut Context<Self>) {
        let pin = self.pin.read(cx).content().trim().to_string();
        if pin.len() != 4 || !pin.chars().all(|c| c.is_ascii_digit()) {
            self.notice = Some("The PIN is the 4 digits shown on the client.".into());
            cx.notify();
            return;
        }
        if let Some(host) = self.host() {
            host.pin_tx.send_replace(Some(pin));
            self.notice = Some("PIN sent — finishing pairing…".into());
        }
        self.pin.update(cx, |s, cx| s.set_content("", cx));
        cx.notify();
    }

    fn add_app(&mut self, cx: &mut Context<Self>) {
        let title = self.app_title.read(cx).content().trim().to_string();
        let command = self.app_command.read(cx).content().trim().to_string();
        if title.is_empty() {
            self.notice = Some("Give the app a name.".into());
            cx.notify();
            return;
        }
        if let Some(host) = self.host() {
            host.add_app(&title, (!command.is_empty()).then_some(command));
        }
        self.app_title.update(cx, |s, cx| s.set_content("", cx));
        self.app_command.update(cx, |s, cx| s.set_content("", cx));
        cx.notify();
    }
}

fn card(title: &'static str) -> gpui::Div {
    glass().p_5().flex().flex_col().gap_3().child(eyebrow(title))
}

impl Render for HostApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .id("host-root")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(backdrop())
            .text_color(c(TEXT))
            .font_family(".SystemUIFont")
            .child(ambient());

        let header = |status: (&'static str, u32, bool)| {
            div()
                .h(px(56.))
                .flex_none()
                .pl(px(if cfg!(target_os = "macos") { 92. } else { 24. }))
                .pr_6()
                .flex()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(ca(0xffffff, 0.06))
                .bg(ca(0x000000, 0.18))
                .child(
                    div()
                        .text_size(px(15.))
                        .font_weight(FontWeight::BLACK)
                        .text_color(c(0xffffff))
                        .child("MOONLIGHT HOST")
                        .child(div().h(px(2.)).w(px(28.)).mt(px(2.)).rounded_full().bg(c(ACCENT)).shadow(glow(ACCENT, 0.9, 10.))),
                )
                .child(div().flex().items_center().gap_2().text_sm().child(pulse_dot("hdr-dot", status.1, status.2)).child(div().text_color(c(status.1)).child(status.0)))
        };

        let (host, caps) = match &self.phase {
            Phase::Starting => {
                return root.child(header(("Starting…", WARN, true))).child(
                    div().flex_1().flex().flex_col().items_center().justify_center().gap_3().child(pulse_dot("start", ACCENT, true)).child("Checking video encoders…"),
                );
            }
            Phase::Failed(e) => {
                return root.child(header(("Stopped", DANGER, false))).child(
                    div().flex_1().flex().flex_col().items_center().justify_center().gap_3().child(div().text_lg().child("The host couldn't start")).child(div().text_sm().text_color(c(MUTED)).child(e.clone())),
                );
            }
            Phase::Running { host, caps } => (host.clone(), caps.clone()),
        };

        let live = host.live();
        let launch = host.launch.lock().unwrap().clone();
        let apps = host.apps();
        let clients = host.state.lock().unwrap().clients.clone();
        let pairing = host.pairing_request.lock().unwrap().clone();
        let status = if live.is_some() { ("Streaming", ACCENT, true) } else { ("Ready", OK, true) };

        // ---- hero: session or how to connect
        let hero = match (&live, &launch) {
            (Some(l), Some(session)) => {
                let app = apps.iter().find(|a| a.id == session.app_id).map(|a| a.title.clone()).unwrap_or_default();
                let stat = |label: &str, value: String| {
                    div().flex().flex_col().gap_1().child(div().text_xs().text_color(c(MUTED)).child(label.to_string())).child(div().text_xl().font_weight(FontWeight::BOLD).text_color(c(0xffffff)).child(value))
                };
                glass()
                    .p_6()
                    .flex()
                    .flex_col()
                    .gap_5()
                    .shadow(glow(ACCENT, 0.18, 48.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().flex().flex_col().gap_1().child(eyebrow("Now streaming")).child(div().text_size(px(28.)).font_weight(FontWeight::BOLD).text_color(c(0xffffff)).child(app)))
                            .child(btn("end-session", "End session", Tone::Danger).on_click(cx.listener(|this, _, _, cx| {
                                if let Some(h) = this.host() {
                                    h.end_session();
                                }
                                cx.notify();
                            }))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_10()
                            .child(stat("Resolution", format!("{}×{}", l.width, l.height)))
                            .child(stat("Frame rate", format!("{:.0} fps", l.fps)))
                            .child(stat("Bitrate", format!("{:.1} Mbps", l.mbps)))
                            .child(stat("Encode", format!("{:.1} ms", l.encode_ms)))
                            .child(stat("Recoveries", format!("{} / {} IDR", l.recoveries, l.keyframes))),
                    )
                    .child(div().text_xs().text_color(c(DIM)).child(l.encoder.clone()))
                    .into_any_element()
            }
            _ => glass()
                .p_6()
                .flex()
                .items_center()
                .gap_6()
                .child(
                    div()
                        .size(px(84.))
                        .flex_none()
                        .rounded_2xl()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(40.))
                        .bg(ca(OK, 0.14))
                        .border_1()
                        .border_color(ca(OK, 0.4))
                        .shadow(glow(OK, 0.35, 30.))
                        .child("📡"),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(div().text_size(px(26.)).font_weight(FontWeight::BOLD).text_color(c(0xffffff)).child(host.options.name.clone()))
                        .child(div().text_sm().text_color(c(MUTED)).child("Open Moonlight on another device — this computer shows up automatically on your network."))
                        .child(div().text_sm().text_color(c(TEXT)).child(if self.addresses.is_empty() { "No network address found".to_string() } else { format!("Or add it by address: {}", self.addresses.join("  ·  ")) })),
                )
                .into_any_element(),
        };

        // ---- pairing request
        let pairing_card = pairing.map(|device| {
            enter(
                glass_strong()
                    .p_6()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .shadow(glow(ACCENT, 0.45, 50.))
                    .child(div().text_xl().font_weight(FontWeight::BOLD).text_color(c(0xffffff)).child(format!("“{device}” wants to pair")))
                    .child(div().text_sm().text_color(c(MUTED)).child("Type the 4-digit PIN shown on that device."))
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            .items_center()
                            .child(div().w(px(160.)).child(text_field(&self.pin, cx).placeholder("PIN")))
                            .child(btn("pair", "Pair", Tone::Primary).on_click(cx.listener(|this, _, _, cx| this.submit_pin(cx)))),
                    ),
                "pairing",
                0,
            )
        });

        // ---- clients
        let client_rows: Vec<_> = clients
            .iter()
            .enumerate()
            .map(|(i, cl)| {
                let id = cl.unique_id.clone();
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .py_2()
                    .border_b_1()
                    .border_color(ca(0xffffff, 0.05))
                    .child(div().flex().items_center().gap_3().child(div().text_lg().child("💻")).child(div().child(cl.name.clone())))
                    .child(btn(("unpair", i), "Unpair", Tone::Ghost).on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(h) = this.host() {
                            h.remove_client(&id);
                        }
                        cx.notify();
                    })))
            })
            .collect();
        let clients_card = card("Paired devices")
            .when(client_rows.is_empty(), |el| el.child(div().text_sm().text_color(c(MUTED)).child("None yet. Pair from Moonlight on another device.")))
            .children(client_rows);

        // ---- apps
        let app_rows: Vec<_> = apps
            .iter()
            .map(|a| {
                let id = a.id;
                let removable = a.display.is_none() && id != 881448767;
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .py_2()
                    .border_b_1()
                    .border_color(ca(0xffffff, 0.05))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(div().child(a.title.clone()))
                            .child(div().text_xs().text_color(c(DIM)).child(a.command.clone().unwrap_or_else(|| "Streams the desktop".into()))),
                    )
                    .when(removable, |el| {
                        el.child(btn(("rm-app", id as usize), "Remove", Tone::Ghost).on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(h) = this.host() {
                                h.remove_app(id);
                            }
                            cx.notify();
                        })))
                    })
            })
            .collect();
        let apps_card = card("Apps").children(app_rows).child(
            div()
                .pt_2()
                .flex()
                .gap_2()
                .items_center()
                .child(div().w(px(180.)).child(text_field(&self.app_title, cx).placeholder("Name (e.g. Steam)")))
                .child(div().flex_1().child(text_field(&self.app_command, cx).placeholder("Command to run (optional)").full_width(true)))
                .child(btn("add-app", "Add", Tone::Primary).on_click(cx.listener(|this, _, _, cx| this.add_app(cx)))),
        );

        // ---- settings / capabilities
        let codecs = caps.encoders.iter().map(|(codec, name)| format!("{codec:?} · {name}")).collect::<Vec<_>>().join("\n");
        let login_on = self.login;
        let settings_card = card("This computer")
            .child(
                div()
                    .id("login-toggle")
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().flex().flex_col().child("Start at login").child(div().text_xs().text_color(c(MUTED)).child("Run the host in the background when you sign in.")))
                    .child(switch(login_on))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        match login::set(!login_on) {
                            Ok(()) => this.login = !login_on,
                            Err(e) => this.notice = Some(format!("Couldn't change start at login: {e}")),
                        }
                        cx.notify();
                    })),
            )
            .child(div().pt_2().text_xs().text_color(c(MUTED)).child("Encoders"))
            .child(div().text_sm().child(codecs))
            .child(div().text_xs().text_color(c(MUTED)).child(if caps.rfi { "Loss recovery: reference frame invalidation (no keyframe spikes)" } else { "Loss recovery: keyframes" }));

        root.child(header(status)).child(
            div()
                .id("host-scroll")
                .flex_1()
                .overflow_y_scroll()
                .px_8()
                .pt_6()
                .pb_10()
                .flex()
                .flex_col()
                .gap_5()
                .children(pairing_card)
                .child(enter(hero, "hero", 0))
                .when_some(self.notice.clone(), |el, n| el.child(div().text_sm().text_color(c(ACCENT_SOFT)).child(n)))
                .child(div().flex().gap_5().child(div().flex_1().child(enter(clients_card, "clients", 60))).child(div().flex_1().child(enter(settings_card, "settings", 110))))
                .child(enter(apps_card, "apps", 160)),
        )
    }
}

fn main() {
    tracing_subscriber::fmt().with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))).init();
    let hidden = std::env::args().any(|a| a == "--hidden");
    Application::with_platform(gpui_platform::current_platform(false)).with_assets(gpuikit::assets()).run(move |cx: &mut App| {
        gpuikit::init(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([gpui::KeyBinding::new("cmd-q", Quit, None)]);
        cx.set_menus([gpui::Menu::new("Moonlight Host").items([gpui::MenuItem::action("Quit Moonlight Host", Quit)])]);
        let window = cx
            .open_window(
                WindowOptions {
                    titlebar: Some(TitlebarOptions { title: Some("Moonlight Host".into()), appears_transparent: cfg!(target_os = "macos"), traffic_light_position: Some(point(px(14.), px(14.))) }),
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(980.), px(720.)), cx))),
                    app_id: Some("com.moonlight-rs.Host".into()),
                    window_background: if cfg!(target_os = "macos") { gpui::WindowBackgroundAppearance::Blurred } else { gpui::WindowBackgroundAppearance::Opaque },
                    show: !hidden,
                    kind: if std::env::var_os("MOONLIGHT_FLOATING").is_some() { gpui::WindowKind::PopUp } else { gpui::WindowKind::Normal },
                    ..Default::default()
                },
                |_, cx| cx.new(HostApp::new),
            )
            .expect("open window");
        if !hidden && std::env::var_os("MOONLIGHT_NO_ACTIVATE").is_none() {
            window.update(cx, |_, _, cx| cx.activate(true)).ok();
        }
    });
}

gpui::actions!(moonlight_host, [Quit]);

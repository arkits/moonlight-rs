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

/// The LAN addresses clients should use.
fn lan_addresses() -> Vec<String> {
    moonlight_host::web::lan_addresses().into_iter().map(|ip| ip.to_string()).collect()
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
                    let host = moonlight_host::create(Options { name, capture: "screen".into(), display: None, audio: "default".into(), pin: None, encrypt_video: Default::default() }, &caps)?;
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

/// A titled group: eyebrow above a hairline panel.
fn group(title: &'static str, body: impl IntoElement) -> gpui::Div {
    div().flex().flex_col().gap(px(8.)).child(div().px(px(4.)).child(eyebrow(title))).child(body)
}

/// A list row inside a panel.
fn list_row() -> gpui::Div {
    div().flex().items_center().justify_between().gap(px(16.)).px(px(16.)).py(px(11.)).border_t_1().border_color(line())
}

impl Render for HostApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div().id("host-root").size_full().flex().flex_col().bg(ca(BG, 0.97)).text_color(c(TEXT)).text_size(px(T_BASE)).font_family(FONT);

        let header = |label: &'static str, color: u32, live: bool| {
            div()
                .h(px(48.))
                .flex_none()
                .pl(px(if cfg!(target_os = "macos") { 86. } else { 16. }))
                .pr(px(16.))
                .flex()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(line())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(div().size(px(9.)).rounded_full().bg(c(ACCENT)))
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("Moonlight Host")),
                )
                .child(status("hdr-dot", label, color, live))
        };

        let (host, caps) = match &self.phase {
            Phase::Starting => {
                return root
                    .child(header("Starting", MUTED, true))
                    .child(div().flex_1().flex().items_center().justify_center().child(status("start", "Checking video encoders…", MUTED, true)));
            }
            Phase::Failed(e) => {
                return root
                    .child(header("Stopped", DANGER, false))
                    .child(div().flex_1().flex().flex_col().items_center().justify_center().gap(px(6.)).child(title("The host couldn't start", T_MD)).child(caption(e.clone())));
            }
            Phase::Running { host, caps } => (host.clone(), caps.clone()),
        };

        let live = host.live();
        let launch = host.launch.lock().unwrap().clone();
        let apps = host.apps();
        let clients = host.state.lock().unwrap().clients.clone();
        let pairing = host.pairing_request.lock().unwrap().clone();
        let (label, color) = if live.is_some() { ("Streaming", ACCENT) } else { ("Ready", OK) };

        // ---- hero: the session, or how to connect
        let hero = match (&live, &launch) {
            (Some(l), Some(session)) => {
                let app = apps.iter().find(|a| a.id == session.app_id).map(|a| a.title.clone()).unwrap_or_default();
                let stat = |label: &'static str, value: String| {
                    div().flex().flex_col().gap(px(4.)).child(div().text_size(px(T_XS)).text_color(c(DIM)).child(label)).child(div().font_family(MONO).text_size(px(T_MD)).child(value))
                };
                panel()
                    .p(px(20.))
                    .flex()
                    .flex_col()
                    .gap(px(18.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().flex().flex_col().gap(px(6.)).child(status("live", "Streaming", ACCENT, true)).child(title(app, T_XL)))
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
                            .gap(px(32.))
                            .pt(px(14.))
                            .border_t_1()
                            .border_color(line())
                            .child(stat("Resolution", format!("{}×{}", l.width, l.height)))
                            .child(stat("Frame rate", format!("{:.0} fps", l.fps)))
                            .child(stat("Bitrate", format!("{:.1} Mbps", l.mbps)))
                            .child(stat("Encode", format!("{:.1} ms", l.encode_ms)))
                            .child(stat("Recoveries", format!("{} / {} IDR", l.recoveries, l.keyframes))),
                    )
                    .child(caption(l.encoder.clone()))
                    .into_any_element()
            }
            _ => panel()
                .p(px(20.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(title(host.options.name.clone(), T_XL))
                .child(caption("Open Moonlight on another device — this computer appears automatically on your network."))
                .child(
                    div()
                        .pt(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_size(px(T_SM))
                        .text_color(c(MUTED))
                        .child("Or add it by address")
                        .children(self.addresses.iter().map(|a| div().px(px(6.)).py(px(1.)).rounded(px(R_SM)).bg(c(SURFACE_2)).border_1().border_color(line()).font_family(MONO).text_color(c(TEXT)).child(a.clone()))),
                )
                .into_any_element(),
        };

        // ---- pairing request
        let pairing_card = pairing.map(|device| {
            enter(
                floating()
                    .p(px(18.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .border_color(ca(ACCENT, 0.5))
                    .child(title(format!("“{device}” wants to pair"), T_MD))
                    .child(caption("Type the 4-digit PIN shown on that device."))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .items_center()
                            .child(div().w(px(140.)).child(text_field(&self.pin, cx).placeholder("PIN")))
                            .child(btn("pair", "Pair", Tone::Primary).on_click(cx.listener(|this, _, _, cx| this.submit_pin(cx)))),
                    ),
                "pairing",
                0,
            )
        });

        // ---- paired devices
        let client_rows: Vec<_> = clients
            .iter()
            .enumerate()
            .map(|(i, cl)| {
                let id = cl.unique_id.clone();
                list_row()
                    .when(i == 0, |el| el.border_t_0())
                    .child(div().flex().items_center().gap(px(10.)).child(div().size(px(6.)).rounded_full().bg(c(OK))).child(cl.name.clone()))
                    .child(btn(("unpair", i), "Unpair", Tone::Ghost).on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(h) = this.host() {
                            h.remove_client(&id);
                        }
                        cx.notify();
                    })))
            })
            .collect();
        let clients_panel = panel()
            .overflow_hidden()
            .flex()
            .flex_col()
            .when(client_rows.is_empty(), |el| el.child(div().px(px(16.)).py(px(14.)).child(caption("None yet. Pair from Moonlight on another device."))))
            .children(client_rows);

        // ---- this computer
        let login_on = self.login;
        let codecs: Vec<_> = caps
            .encoders
            .iter()
            .map(|(codec, name)| list_row().child(div().text_color(c(MUTED)).child(format!("{codec:?}"))).child(div().font_family(MONO).text_size(px(T_SM)).child(name.clone())))
            .collect();
        let computer_panel = panel()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("login-toggle")
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(16.))
                    .py(px(12.))
                    .child(div().flex().flex_col().gap(px(3.)).child(div().font_weight(FontWeight::MEDIUM).child("Start at login")).child(caption("Run the host in the background when you sign in.")))
                    .child(switch(login_on))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        match login::set(!login_on) {
                            Ok(()) => this.login = !login_on,
                            Err(e) => this.notice = Some(format!("Couldn't change start at login: {e}")),
                        }
                        cx.notify();
                    })),
            )
            .children(codecs)
            .child(list_row().child(div().text_color(c(MUTED)).child("Loss recovery")).child(div().text_size(px(T_SM)).child(if caps.rfi { "Reference invalidation" } else { "Keyframes" })));

        // ---- browser client
        let web_url = |a: &String| if a.contains(':') { format!("https://[{a}]:{}", moonlight_host::web::WEB_PORT) } else { format!("https://{a}:{}", moonlight_host::web::WEB_PORT) };
        let web_panel = panel()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(list_row().border_t_0().child(div().text_color(c(MUTED)).child("Open")).child(div().font_family(MONO).text_size(px(T_SM)).child(self.addresses.first().map(web_url).unwrap_or_else(|| format!("https://<this computer>:{}", moonlight_host::web::WEB_PORT)))))
            .child(list_row().child(div().text_color(c(MUTED)).child("Access code")).child(div().font_family(MONO).text_size(px(T_MD)).child(host.web_code())))
            .child(div().px(px(16.)).py(px(10.)).border_t_1().border_color(line()).child(caption("No app needed. Your browser asks you to trust this computer the first time.")));

        // ---- apps
        let app_rows: Vec<_> = apps
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let id = a.id;
                let removable = a.display.is_none() && id != 881448767;
                list_row()
                    .when(i == 0, |el| el.border_t_0())
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().font_weight(FontWeight::MEDIUM).child(a.title.clone()))
                            .child(div().text_size(px(T_SM)).text_color(c(DIM)).font_family(MONO).truncate().child(a.command.clone().unwrap_or_else(|| "desktop".into()))),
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
        let apps_panel = panel().overflow_hidden().flex().flex_col().children(app_rows).child(
            div()
                .px(px(12.))
                .py(px(10.))
                .border_t_1()
                .border_color(line())
                .bg(c(BG))
                .flex()
                .gap(px(8.))
                .items_center()
                .child(div().w(px(160.)).child(text_field(&self.app_title, cx).placeholder("Name")))
                .child(div().flex_1().child(text_field(&self.app_command, cx).placeholder("Command (optional)").full_width(true)))
                .child(btn("add-app", "Add app", Tone::Secondary).on_click(cx.listener(|this, _, _, cx| this.add_app(cx)))),
        );

        root.child(header(label, color, live.is_some())).child(
            div()
                .id("host-scroll")
                .flex_1()
                .overflow_y_scroll()
                .px(px(24.))
                .py(px(20.))
                .flex()
                .flex_col()
                .gap(px(22.))
                .children(pairing_card)
                .child(enter(hero, "hero", 0))
                .when_some(self.notice.clone(), |el, n| el.child(caption(n)))
                .child(
                    div()
                        .flex()
                        .gap(px(16.))
                        .child(div().flex_1().child(enter(group("Paired devices", clients_panel), "clients", 30)))
                        .child(div().flex_1().child(enter(group("This computer", computer_panel), "computer", 60))),
                )
                .child(enter(group("Play in a browser", web_panel), "web", 75))
                .child(enter(group("Apps", apps_panel), "apps", 90)),
        )
    }
}

fn main() {
    tracing_subscriber::fmt().with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))).init();
    let hidden = std::env::args().any(|a| a == "--hidden");
    Application::with_platform(gpui_platform::current_platform(false)).with_assets(gpuikit::assets()).run(move |cx: &mut App| {
        gpuikit::init(cx);
        style::install(cx);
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

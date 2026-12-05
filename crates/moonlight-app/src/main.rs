//! Moonlight — a GameStream / Sunshine client built on gpui.

mod app;
mod gamepad;
mod icon;
mod keymap;
mod menupad;
mod menu;
mod model;
mod platform;
mod rt;
mod stats;
mod stream;
mod ui;

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px,
    size,
};
use tracing_subscriber::EnvFilter;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,moonlight=debug")),
        )
        .init();

    // `moonlight stream <host> <app>` starts streaming as soon as the host is reachable.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let auto_stream = match args.as_slice() {
        [cmd, host, app] if cmd == "stream" => Some((host.clone(), app.clone())),
        [] => None,
        _ => {
            eprintln!("usage: moonlight [stream <host> <app>]");
            std::process::exit(2);
        }
    };

    // Start the I/O runtime before the UI so network work never runs on the main thread.
    rt::init();

    // The icon is needed before the window opens (X11 takes it as a window option).
    let app_icon = moonlight_client::store::Store::default_location().load().map(|s| s.settings.app_icon).unwrap_or_default();

    Application::with_platform(gpui_platform::current_platform(false))
        .with_assets(gpuikit::assets())
        .run(move |cx: &mut App| {
            gpuikit::init(cx);
            ui::style::install(cx);
            menu::install(cx);
            icon::apply(&app_icon);
            let window = cx
                .open_window(
                    WindowOptions {
                        titlebar: Some(TitlebarOptions {
                            title: Some("Moonlight".into()),
                            // macOS: draw our header under the traffic lights; elsewhere keep the native titlebar.
                            appears_transparent: cfg!(target_os = "macos"),
                            traffic_light_position: Some(point(px(14.), px(14.))),
                        }),
                        // MOONLIGHT_WINDOW_SIZE=WxH overrides the initial size (screenshots / testing).
                        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, {
                            let (w, h) = std::env::var("MOONLIGHT_WINDOW_SIZE")
                                .ok()
                                .and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))))
                                .unwrap_or((1180., 760.));
                            size(px(w), px(h))
                        }, cx))),
                        app_id: Some("com.moonlight-rs.Moonlight".into()),
                        icon: icon::window_icon(&app_icon),
                        // Screenshots / automation: float above other windows without taking focus.
                        kind: if std::env::var_os("MOONLIGHT_FLOATING").is_some() { gpui::WindowKind::PopUp } else { gpui::WindowKind::Normal },
                        // Frosted window: the desktop shows through, blurred, behind the translucent UI.
                        window_background: if cfg!(target_os = "macos") { gpui::WindowBackgroundAppearance::Blurred } else { gpui::WindowBackgroundAppearance::Opaque },
                        ..Default::default()
                    },
                    move |window, cx| {
                        cx.new(|cx| {
                            let mut app = app::MoonlightApp::new(window, cx);
                            app.auto_stream = auto_stream;
                            app
                        })
                    },
                )
                .expect("failed to open window");
            // MOONLIGHT_NO_ACTIVATE: open without stealing focus (screenshots / automation).
            if std::env::var_os("MOONLIGHT_NO_ACTIVATE").is_none() {
                window.update(cx, |_, _, cx| cx.activate(true)).ok();
            }
        });
}

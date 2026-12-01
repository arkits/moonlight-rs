//! Application menu bar (macOS) and the actions behind it.
//!
//! Every stream command is an action, so it's reachable from the menu bar, its
//! keyboard shortcut, and the in-stream toolbar alike. Shortcuts follow
//! moonlight-qt (Ctrl+Alt+Shift+…) so they never collide with keys meant for the host.

use gpui::{App, KeyBinding, Menu, MenuItem, actions};

actions!(
    moonlight,
    [
        /// Quit Moonlight.
        Quit,
        /// Hide the window (macOS).
        Hide,
        /// Hide other applications (macOS).
        HideOthers,
        /// Show all applications (macOS).
        ShowAll,
        /// Open the settings page.
        OpenSettings,
        /// Back to the host list.
        ShowHosts,
        /// Leave the stream; the app keeps running on the host.
        Disconnect,
        /// Leave the stream and quit the app on the host.
        DisconnectAndQuitApp,
        /// Show or hide the statistics overlay.
        ToggleStats,
        /// Start or stop logging statistics to a CSV file.
        ToggleStatsLog,
        /// Capture the mouse (relative mode) or release it.
        ToggleMouseCapture,
        /// Enter or leave full screen.
        ToggleFullscreen,
        /// Minimize the window.
        Minimize,
        /// Zoom the window.
        Zoom,
    ]
);

pub fn install(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullscreen, None),
        KeyBinding::new("ctrl-alt-shift-q", Disconnect, None),
        KeyBinding::new("ctrl-alt-shift-e", DisconnectAndQuitApp, None),
        KeyBinding::new("ctrl-alt-shift-s", ToggleStats, None),
        KeyBinding::new("ctrl-alt-shift-l", ToggleStatsLog, None),
        KeyBinding::new("ctrl-alt-shift-z", ToggleMouseCapture, None),
        KeyBinding::new("ctrl-alt-shift-x", ToggleFullscreen, None),
    ]);
    // App-wide actions that don't need the window.
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());

    cx.set_menus([
        Menu::new("Moonlight").items([
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::action("Hide Moonlight", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Moonlight", Quit),
        ]),
        Menu::new("Stream").items([
            MenuItem::action("Disconnect", Disconnect),
            MenuItem::action("Disconnect and Quit App on Host", DisconnectAndQuitApp),
            MenuItem::separator(),
            MenuItem::action("Statistics Overlay", ToggleStats),
            MenuItem::action("Log Statistics to File", ToggleStatsLog),
            MenuItem::action("Capture Mouse", ToggleMouseCapture),
        ]),
        Menu::new("View").items([MenuItem::action("Hosts", ShowHosts), MenuItem::separator(), MenuItem::action("Toggle Full Screen", ToggleFullscreen)]),
        Menu::new("Window").items([MenuItem::action("Minimize", Minimize), MenuItem::action("Zoom", Zoom)]),
    ]);
}

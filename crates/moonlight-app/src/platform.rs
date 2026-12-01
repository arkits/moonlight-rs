//! Small OS hooks gpui doesn't expose: hiding the cursor and pointer capture
//! (relative mouse mode for games).

#[cfg(target_os = "macos")]
mod imp {
    use std::sync::atomic::{AtomicBool, Ordering};

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayHideCursor(display: u32) -> i32;
        fn CGDisplayShowCursor(display: u32) -> i32;
        fn CGAssociateMouseAndMouseCursorPosition(connected: u8) -> i32;
        fn CGGetLastMouseDelta(dx: *mut i32, dy: *mut i32);
    }

    static HIDDEN: AtomicBool = AtomicBool::new(false);
    static CAPTURED: AtomicBool = AtomicBool::new(false);

    /// Hide/show the local cursor. Idempotent (CG hide/show calls are counted).
    pub fn set_cursor_hidden(hidden: bool) {
        if HIDDEN.swap(hidden, Ordering::Relaxed) != hidden {
            unsafe {
                if hidden {
                    CGDisplayHideCursor(CGMainDisplayID());
                } else {
                    CGDisplayShowCursor(CGMainDisplayID());
                }
            }
        }
    }

    /// Detach the pointer from the cursor so the mouse produces raw deltas only.
    pub fn set_mouse_captured(captured: bool) {
        if CAPTURED.swap(captured, Ordering::Relaxed) != captured {
            unsafe {
                CGAssociateMouseAndMouseCursorPosition(!captured as u8);
                if captured {
                    // Discard the delta accumulated before capture.
                    let (mut x, mut y) = (0, 0);
                    CGGetLastMouseDelta(&mut x, &mut y);
                }
            }
        }
    }

    pub fn is_mouse_captured() -> bool {
        CAPTURED.load(Ordering::Relaxed)
    }

    /// Hardware mouse movement since the previous mouse event.
    pub fn last_mouse_delta() -> (i32, i32) {
        let (mut x, mut y) = (0, 0);
        unsafe { CGGetLastMouseDelta(&mut x, &mut y) };
        (x, y)
    }
}

/// Windows: hide via `ShowCursor`, capture by warping the cursor back to the
/// point where capture began and reporting the distance moved since.
#[cfg(target_os = "windows")]
mod imp {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetCursorPos(p: *mut Point) -> i32;
        fn SetCursorPos(x: i32, y: i32) -> i32;
        fn ShowCursor(show: i32) -> i32;
    }

    static HIDDEN: AtomicBool = AtomicBool::new(false);
    static ANCHOR: Mutex<Option<(i32, i32)>> = Mutex::new(None);

    pub fn set_cursor_hidden(hidden: bool) {
        if HIDDEN.swap(hidden, Ordering::Relaxed) != hidden {
            // ShowCursor keeps a display counter; one call per state change keeps it balanced.
            unsafe { ShowCursor(!hidden as i32) };
        }
    }

    pub fn set_mouse_captured(captured: bool) {
        let mut anchor = ANCHOR.lock().unwrap();
        *anchor = if captured {
            let mut p = Point::default();
            (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x, p.y))
        } else {
            None
        };
    }

    pub fn is_mouse_captured() -> bool {
        ANCHOR.lock().unwrap().is_some()
    }

    pub fn last_mouse_delta() -> (i32, i32) {
        let Some((ax, ay)) = *ANCHOR.lock().unwrap() else {
            return (0, 0);
        };
        let mut p = Point::default();
        if unsafe { GetCursorPos(&mut p) } == 0 {
            return (0, 0);
        }
        let d = (p.x - ax, p.y - ay);
        if d != (0, 0) {
            unsafe { SetCursorPos(ax, ay) };
        }
        d
    }
}

/// Linux: X11 only (Xlib loaded at runtime). Wayland forbids pointer warping,
/// so capture is unavailable there and the stream stays in absolute mode.
#[cfg(target_os = "linux")]
mod imp {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use x11_dl::{xfixes, xlib};

    struct X11 {
        xlib: xlib::Xlib,
        xfixes: Option<xfixes::Xlib>,
        display: *mut xlib::Display,
        root: xlib::Window,
    }
    // Only used under the mutex below.
    unsafe impl Send for X11 {}

    static X: Mutex<Option<X11>> = Mutex::new(None);
    static TRIED: AtomicBool = AtomicBool::new(false);
    static HIDDEN: AtomicBool = AtomicBool::new(false);
    static ANCHOR: Mutex<Option<(i32, i32)>> = Mutex::new(None);

    fn with_x<R>(f: impl FnOnce(&X11) -> R) -> Option<R> {
        let mut guard = X.lock().unwrap();
        if guard.is_none() && !TRIED.swap(true, Ordering::Relaxed) {
            let wayland_only = std::env::var_os("WAYLAND_DISPLAY").is_some()
                && std::env::var_os("DISPLAY").is_none();
            if wayland_only {
                tracing::info!(
                    "Wayland session: pointer capture unavailable, using absolute mouse"
                );
            } else if let Ok(xlib) = xlib::Xlib::open() {
                let display = unsafe { (xlib.XOpenDisplay)(std::ptr::null()) };
                if !display.is_null() {
                    let root = unsafe { (xlib.XDefaultRootWindow)(display) };
                    *guard = Some(X11 {
                        xfixes: xfixes::Xlib::open().ok(),
                        xlib,
                        display,
                        root,
                    });
                }
            }
        }
        guard.as_ref().map(f)
    }

    fn pointer(x: &X11) -> Option<(i32, i32)> {
        let (mut root, mut child) = (0, 0);
        let (mut rx, mut ry, mut wx, mut wy, mut mask) = (0, 0, 0, 0, 0);
        let ok = unsafe {
            (x.xlib.XQueryPointer)(
                x.display, x.root, &mut root, &mut child, &mut rx, &mut ry, &mut wx, &mut wy,
                &mut mask,
            )
        };
        (ok != 0).then_some((rx, ry))
    }

    pub fn set_cursor_hidden(hidden: bool) {
        if HIDDEN.swap(hidden, Ordering::Relaxed) == hidden {
            return;
        }
        with_x(|x| unsafe {
            if let Some(fx) = &x.xfixes {
                if hidden {
                    (fx.XFixesHideCursor)(x.display, x.root);
                } else {
                    (fx.XFixesShowCursor)(x.display, x.root);
                }
                (x.xlib.XFlush)(x.display);
            }
        });
    }

    pub fn set_mouse_captured(captured: bool) {
        let anchor = if captured {
            with_x(pointer).flatten()
        } else {
            None
        };
        *ANCHOR.lock().unwrap() = anchor;
    }

    pub fn is_mouse_captured() -> bool {
        ANCHOR.lock().unwrap().is_some()
    }

    pub fn last_mouse_delta() -> (i32, i32) {
        let Some((ax, ay)) = *ANCHOR.lock().unwrap() else {
            return (0, 0);
        };
        with_x(|x| {
            let Some((px, py)) = pointer(x) else {
                return (0, 0);
            };
            let d = (px - ax, py - ay);
            if d != (0, 0) {
                unsafe {
                    (x.xlib.XWarpPointer)(x.display, 0, x.root, 0, 0, 0, 0, ax, ay);
                    (x.xlib.XFlush)(x.display);
                }
            }
            d
        })
        .unwrap_or((0, 0))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod imp {
    pub fn set_cursor_hidden(_: bool) {}
    pub fn set_mouse_captured(_: bool) {}
    pub fn is_mouse_captured() -> bool {
        false
    }
    pub fn last_mouse_delta() -> (i32, i32) {
        (0, 0)
    }
}

pub use imp::*;

/// Pausing AWDL (AirDrop / Continuity peer-to-peer Wi-Fi) while streaming.
///
/// AWDL takes the Wi-Fi radio off the access point's channel roughly twice a
/// second for ~100 ms, which shows up as periodic stalls followed by bursts
/// of frames. There is no public API to pause it, so this asks for an admin
/// password once (standard macOS prompt) and starts a tiny root loop that keeps
/// `awdl0` down — macOS re-enables it on its own — until the stream ends or the
/// app exits, then brings it back up.
#[cfg(target_os = "macos")]
pub struct AwdlGuard {
    stop_file: std::path::PathBuf,
}

#[cfg(target_os = "macos")]
impl AwdlGuard {
    /// Blocks on the password prompt: call from a background thread.
    pub fn start() -> Result<Self, String> {
        let stop_file = std::env::temp_dir().join(format!("moonlight-awdl-{}.stop", std::process::id()));
        let _ = std::fs::remove_file(&stop_file);
        let stop = stop_file.display().to_string();
        if stop.contains(['\'', '"', '\\']) {
            return Err("unexpected characters in the temp path".into());
        }
        let apple = awdl_applescript(std::process::id(), &stop, "/sbin/ifconfig");
        let out = std::process::Command::new("/usr/bin/osascript").args(["-e", &apple]).output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        tracing::info!("AWDL paused for the stream");
        Ok(Self { stop_file })
    }
}

/// The AppleScript that starts the root loop (`ifconfig` is injectable for tests).
#[cfg(target_os = "macos")]
fn awdl_shell(pid: u32, stop: &str, ifconfig: &str) -> String {
    // Hold awdl0 down while we run and no stop file exists, then restore it.
    format!(
        "nohup /bin/sh -c 'while kill -0 {pid} 2>/dev/null && [ ! -e \"{stop}\" ]; do {ifconfig} awdl0 down; sleep 1; done; {ifconfig} awdl0 up; rm -f \"{stop}\"' >/dev/null 2>&1 &"
    )
}

#[cfg(target_os = "macos")]
fn awdl_applescript(pid: u32, stop: &str, ifconfig: &str) -> String {
    let script = awdl_shell(pid, stop, ifconfig);
    format!(
        "do shell script \"{}\" with prompt \"Moonlight wants to pause AirDrop (AWDL) while streaming to avoid Wi-Fi stalls.\" with administrator privileges",
        script.replace('\\', "\\\\").replace('"', "\\\"")
    )
}

#[cfg(all(test, target_os = "macos"))]
mod awdl_tests {
    use super::*;

    #[test]
    fn loop_runs_and_stops() {
        let dir = std::env::temp_dir().join(format!("ml-awdl-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("calls");
        let fake = dir.join("ifconfig");
        std::fs::write(&fake, format!("#!/bin/sh\necho \"$@\" >> {}\n", log.display())).unwrap();
        std::process::Command::new("chmod").args(["+x", fake.to_str().unwrap()]).status().unwrap();
        let stop = dir.join("stop").display().to_string();
        // Same AppleScript quoting, minus the privileges: osascript must parse it and run the loop.
        let apple = awdl_applescript(std::process::id(), &stop, fake.to_str().unwrap()).replace(" with administrator privileges", "").replace(
            " with prompt \"Moonlight wants to pause AirDrop (AWDL) while streaming to avoid Wi-Fi stalls.\"",
            "",
        );
        let out = std::process::Command::new("/usr/bin/osascript").args(["-e", &apple]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        std::thread::sleep(std::time::Duration::from_millis(1500));
        std::fs::write(&stop, b"").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.contains("awdl0 down"), "{calls}");
        assert!(calls.trim_end().ends_with("awdl0 up"), "{calls}");
        assert!(!std::path::Path::new(&stop).exists(), "loop removes the stop file");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(target_os = "macos")]
impl Drop for AwdlGuard {
    fn drop(&mut self) {
        // The root loop notices within a second, restores awdl0 and deletes the file.
        let _ = std::fs::write(&self.stop_file, b"");
        tracing::info!("AWDL restored");
    }
}

/// V-Sync for the window's Metal layer. Off = frames reach the display without
/// waiting for vertical sync (lower latency in full screen, may tear).
#[cfg(target_os = "macos")]
pub fn set_vsync(window: &gpui::Window, on: bool) {
    use objc2::runtime::AnyObject;
    use objc2::{msg_send, sel};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return };
    unsafe {
        let view = appkit.ns_view.as_ptr() as *mut AnyObject;
        let layer: *mut AnyObject = msg_send![view, layer];
        if layer.is_null() {
            return;
        }
        let responds: bool = msg_send![layer, respondsToSelector: sel!(setDisplaySyncEnabled:)];
        if responds {
            let _: () = msg_send![layer, setDisplaySyncEnabled: on];
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn set_vsync(_window: &gpui::Window, _on: bool) {}

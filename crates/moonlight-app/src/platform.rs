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

#[cfg(not(target_os = "macos"))]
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

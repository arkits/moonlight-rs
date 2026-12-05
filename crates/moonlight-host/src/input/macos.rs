//! macOS input injection through CoreGraphics events (needs the Accessibility
//! permission for the host process).

use std::ffi::c_void;

use super::{InputEvent, Injector, scale_position};

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

type Ref = *mut c_void;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceCreate(state: i32) -> Ref;
    fn CGEventCreate(source: Ref) -> Ref;
    fn CGEventGetLocation(event: Ref) -> CGPoint;
    fn CGEventCreateKeyboardEvent(source: Ref, key: u16, down: bool) -> Ref;
    fn CGEventCreateMouseEvent(source: Ref, kind: u32, pos: CGPoint, button: u32) -> Ref;
    fn CGEventCreateScrollWheelEvent2(source: Ref, units: u32, count: u32, w1: i32, w2: i32, w3: i32) -> Ref;
    fn CGEventSetFlags(event: Ref, flags: u64);
    fn CGEventSetIntegerValueField(event: Ref, field: u32, value: i64);
    fn CGEventKeyboardSetUnicodeString(event: Ref, len: usize, s: *const u16);
    fn CGEventPost(tap: u32, event: Ref);
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> CGRect;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(r: *const c_void);
}

const HID_SYSTEM_STATE: i32 = 1;
const HID_EVENT_TAP: u32 = 0;
const SCROLL_UNIT_PIXEL: u32 = 0;
const FIELD_CLICK_STATE: u32 = 1;
const FIELD_DELTA_X: u32 = 4;
const FIELD_DELTA_Y: u32 = 5;
const FIELD_BUTTON_NUMBER: u32 = 3;

const FLAG_SHIFT: u64 = 0x0002_0000;
const FLAG_CONTROL: u64 = 0x0004_0000;
const FLAG_ALT: u64 = 0x0008_0000;
const FLAG_COMMAND: u64 = 0x0010_0000;

// CGEventType
const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const MOVED: u32 = 5;
const LEFT_DRAGGED: u32 = 6;
const RIGHT_DRAGGED: u32 = 7;
const OTHER_DOWN: u32 = 25;
const OTHER_UP: u32 = 26;
const OTHER_DRAGGED: u32 = 27;

pub struct MacInjector {
    source: Ref,
    /// Virtual pads by index; `None` = creation failed (don't retry).
    pads: std::collections::HashMap<u8, Option<super::mac_gamepad::HidGamepad>>,
    /// Pressed mouse buttons (bit n = Moonlight button n).
    buttons: u8,
    flags: u64,
    /// Rumble from the virtual pads, back to the client.
    feedback: crossbeam_channel::Sender<super::Feedback>,
}

unsafe impl Send for MacInjector {}

impl MacInjector {
    pub fn new(feedback: crossbeam_channel::Sender<super::Feedback>) -> Self {
        Self { source: unsafe { CGEventSourceCreate(HID_SYSTEM_STATE) }, pads: Default::default(), buttons: 0, flags: 0, feedback }
    }

    fn pad(&mut self, index: u8) -> Option<&super::mac_gamepad::HidGamepad> {
        let feedback = self.feedback.clone();
        self.pads
            .entry(index)
            .or_insert_with(|| {
                super::mac_gamepad::HidGamepad::create(index, feedback)
                    .map_err(|e| tracing::warn!("virtual gamepad {index}: {e:#}"))
                    .ok()
            })
            .as_ref()
    }

    fn post(&self, ev: Ref) {
        if !ev.is_null() {
            unsafe {
                CGEventPost(HID_EVENT_TAP, ev);
                CFRelease(ev);
            }
        }
    }

    fn cursor(&self) -> CGPoint {
        unsafe {
            let e = CGEventCreate(self.source);
            let p = CGEventGetLocation(e);
            CFRelease(e);
            p
        }
    }

    fn display() -> CGRect {
        unsafe { CGDisplayBounds(CGMainDisplayID()) }
    }

    fn move_to(&self, p: CGPoint, dx: i64, dy: i64) {
        let (kind, button) = if self.buttons & 0b10 != 0 {
            (LEFT_DRAGGED, 0)
        } else if self.buttons & 0b1000 != 0 {
            (RIGHT_DRAGGED, 1)
        } else if self.buttons & 0b0100 != 0 {
            (OTHER_DRAGGED, 2)
        } else {
            (MOVED, 0)
        };
        unsafe {
            let e = CGEventCreateMouseEvent(self.source, kind, p, button);
            CGEventSetIntegerValueField(e, FIELD_DELTA_X, dx);
            CGEventSetIntegerValueField(e, FIELD_DELTA_Y, dy);
            CGEventSetFlags(e, self.flags);
            self.post(e);
        }
    }
}

impl Injector for MacInjector {
    fn inject(&mut self, ev: &InputEvent, _screen: (u32, u32)) {
        match *ev {
            InputEvent::Key { vk, down, .. } => {
                let flag = match vk {
                    0x10 | 0xA0 | 0xA1 => FLAG_SHIFT,
                    0x11 | 0xA2 | 0xA3 => FLAG_CONTROL,
                    0x12 | 0xA4 | 0xA5 => FLAG_ALT,
                    0x5B | 0x5C => FLAG_COMMAND,
                    _ => 0,
                };
                if down {
                    self.flags |= flag;
                } else {
                    self.flags &= !flag;
                }
                let Some(code) = vk_to_mac(vk) else {
                    return tracing::debug!(vk, "unmapped key");
                };
                unsafe {
                    let e = CGEventCreateKeyboardEvent(self.source, code, down);
                    CGEventSetFlags(e, self.flags);
                    self.post(e);
                }
            }
            InputEvent::Text(ref s) => {
                for unit in s.encode_utf16().collect::<Vec<_>>().chunks(20) {
                    for down in [true, false] {
                        unsafe {
                            let e = CGEventCreateKeyboardEvent(self.source, 0, down);
                            CGEventKeyboardSetUnicodeString(e, unit.len(), unit.as_ptr());
                            self.post(e);
                        }
                    }
                }
            }
            InputEvent::MouseMove { dx, dy } => {
                let b = Self::display();
                let c = self.cursor();
                let p = CGPoint {
                    x: (c.x + dx as f64).clamp(b.origin.x, b.origin.x + b.size.width - 1.0),
                    y: (c.y + dy as f64).clamp(b.origin.y, b.origin.y + b.size.height - 1.0),
                };
                self.move_to(p, dx as i64, dy as i64);
            }
            InputEvent::MousePosition { x, y, width, height } => {
                let b = Self::display();
                let (fx, fy) = scale_position(x, y, width, height, (b.size.width as u32, b.size.height as u32));
                self.move_to(CGPoint { x: b.origin.x + fx, y: b.origin.y + fy }, 0, 0);
            }
            InputEvent::MouseButton { button, down } => {
                if button == 0 || button > 5 {
                    return;
                }
                if down {
                    self.buttons |= 1 << button;
                } else {
                    self.buttons &= !(1 << button);
                }
                let (kind, cg_button) = match (button, down) {
                    (1, true) => (LEFT_DOWN, 0),
                    (1, false) => (LEFT_UP, 0),
                    (3, true) => (RIGHT_DOWN, 1),
                    (3, false) => (RIGHT_UP, 1),
                    (2, d) => (if d { OTHER_DOWN } else { OTHER_UP }, 2),
                    (n, d) => (if d { OTHER_DOWN } else { OTHER_UP }, n as u32 - 1),
                };
                unsafe {
                    let e = CGEventCreateMouseEvent(self.source, kind, self.cursor(), cg_button);
                    CGEventSetIntegerValueField(e, FIELD_CLICK_STATE, 1);
                    CGEventSetIntegerValueField(e, FIELD_BUTTON_NUMBER, cg_button as i64);
                    CGEventSetFlags(e, self.flags);
                    self.post(e);
                }
            }
            InputEvent::Scroll(v) => self.post(unsafe { CGEventCreateScrollWheelEvent2(self.source, SCROLL_UNIT_PIXEL, 1, v as i32 / 3, 0, 0) }),
            InputEvent::HScroll(v) => self.post(unsafe { CGEventCreateScrollWheelEvent2(self.source, SCROLL_UNIT_PIXEL, 2, 0, -(v as i32) / 3, 0) }),
            InputEvent::GamepadArrival { index } => {
                let _ = self.pad(index);
            }
            InputEvent::Gamepad(s) => {
                self.pads.retain(|i, _| s.active_mask & (1 << i) != 0);
                // An unplug message carries the gone pad's index with its bit cleared:
                // don't re-create it.
                if s.active_mask.checked_shr(s.index as u32).is_none_or(|m| m & 1 == 0) {
                    return;
                }
                if let Some(p) = self.pad(s.index) {
                    p.update(&s);
                }
            }
        }
    }
}

impl Drop for MacInjector {
    fn drop(&mut self) {
        if !self.source.is_null() {
            unsafe { CFRelease(self.source) };
        }
    }
}

/// Windows virtual-key → macOS virtual keycode (ANSI layout).
fn vk_to_mac(vk: u8) -> Option<u16> {
    Some(match vk {
        0x41 => 0x00, // A
        0x53 => 0x01,
        0x44 => 0x02,
        0x46 => 0x03,
        0x48 => 0x04,
        0x47 => 0x05,
        0x5A => 0x06,
        0x58 => 0x07,
        0x43 => 0x08,
        0x56 => 0x09,
        0x42 => 0x0B,
        0x51 => 0x0C,
        0x57 => 0x0D,
        0x45 => 0x0E,
        0x52 => 0x0F,
        0x59 => 0x10,
        0x54 => 0x11,
        0x31 => 0x12,
        0x32 => 0x13,
        0x33 => 0x14,
        0x34 => 0x15,
        0x36 => 0x16,
        0x35 => 0x17,
        0xBB => 0x18, // =
        0x39 => 0x19,
        0x37 => 0x1A,
        0xBD => 0x1B, // -
        0x38 => 0x1C,
        0x30 => 0x1D,
        0xDD => 0x1E, // ]
        0x4F => 0x1F,
        0x55 => 0x20,
        0xDB => 0x21, // [
        0x49 => 0x22,
        0x50 => 0x23,
        0x0D => 0x24, // Return
        0x4C => 0x25,
        0x4A => 0x26,
        0xDE => 0x27, // '
        0x4B => 0x28,
        0xBA => 0x29, // ;
        0xDC => 0x2A, // \
        0xBC => 0x2B, // ,
        0xBF => 0x2C, // /
        0x4E => 0x2D,
        0x4D => 0x2E,
        0xBE => 0x2F, // .
        0x09 => 0x30, // Tab
        0x20 => 0x31, // Space
        0xC0 => 0x32, // `
        0x08 => 0x33, // Backspace
        0x1B => 0x35, // Escape
        0x5C => 0x36, // Right Win → Right Command
        0x5B => 0x37, // Left Win → Command
        0x10 | 0xA0 => 0x38,
        0x14 => 0x39, // Caps Lock
        0x12 | 0xA4 => 0x3A,
        0x11 | 0xA2 => 0x3B,
        0xA1 => 0x3C,
        0xA5 => 0x3D,
        0xA3 => 0x3E,
        0x6E => 0x41, // Numpad .
        0x6A => 0x43, // Numpad *
        0x6B => 0x45, // Numpad +
        0x90 => 0x47, // Num Lock → Clear
        0x6F => 0x4B, // Numpad /
        0x6D => 0x4E, // Numpad -
        0x60 => 0x52,
        0x61 => 0x53,
        0x62 => 0x54,
        0x63 => 0x55,
        0x64 => 0x56,
        0x65 => 0x57,
        0x66 => 0x58,
        0x67 => 0x59,
        0x68 => 0x5B,
        0x69 => 0x5C,
        0x74 => 0x60, // F5
        0x75 => 0x61,
        0x76 => 0x62,
        0x72 => 0x63, // F3
        0x77 => 0x64, // F8
        0x78 => 0x65, // F9
        0x7A => 0x67, // F11
        0x7C => 0x69, // F13
        0x7D => 0x6B, // F14
        0x79 => 0x6D, // F10
        0x7B => 0x6F, // F12
        0x7E => 0x71, // F15
        0x2D => 0x72, // Insert → Help
        0x24 => 0x73, // Home
        0x21 => 0x74, // Page Up
        0x2E => 0x75, // Delete
        0x73 => 0x76, // F4
        0x23 => 0x77, // End
        0x71 => 0x78, // F2
        0x22 => 0x79, // Page Down
        0x70 => 0x7A, // F1
        0x25 => 0x7B, // Left
        0x27 => 0x7C, // Right
        0x28 => 0x7D, // Down
        0x26 => 0x7E, // Up
        _ => return None,
    })
}

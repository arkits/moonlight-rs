//! Windows input injection with `SendInput` (virtual-key codes pass straight through).

use std::collections::HashMap;
use std::sync::Arc;

use crossbeam_channel::Sender;

use super::vigem::{Bus, Pad};
use super::{Feedback, InputEvent, Injector};

#[repr(C)]
#[derive(Clone, Copy)]
struct MouseInput {
    dx: i32,
    dy: i32,
    mouse_data: u32,
    flags: u32,
    time: u32,
    extra: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct KeybdInput {
    vk: u16,
    scan: u16,
    flags: u32,
    time: u32,
    extra: usize,
}

#[repr(C)]
union InputUnion {
    mi: MouseInput,
    ki: KeybdInput,
}

#[repr(C)]
struct Input {
    kind: u32,
    u: InputUnion,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SendInput(count: u32, inputs: *const Input, size: i32) -> u32;
    fn MapVirtualKeyW(code: u32, map_type: u32) -> u32;
}

const INPUT_MOUSE: u32 = 0;
const INPUT_KEYBOARD: u32 = 1;
const KEYEVENTF_EXTENDEDKEY: u32 = 0x1;
const KEYEVENTF_KEYUP: u32 = 0x2;
const KEYEVENTF_UNICODE: u32 = 0x4;
const KEYEVENTF_SCANCODE: u32 = 0x8;
const MOUSEEVENTF_MOVE: u32 = 0x1;
const MOUSEEVENTF_LEFTDOWN: u32 = 0x2;
const MOUSEEVENTF_LEFTUP: u32 = 0x4;
const MOUSEEVENTF_RIGHTDOWN: u32 = 0x8;
const MOUSEEVENTF_RIGHTUP: u32 = 0x10;
const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x20;
const MOUSEEVENTF_MIDDLEUP: u32 = 0x40;
const MOUSEEVENTF_XDOWN: u32 = 0x80;
const MOUSEEVENTF_XUP: u32 = 0x100;
const MOUSEEVENTF_WHEEL: u32 = 0x800;
const MOUSEEVENTF_HWHEEL: u32 = 0x1000;
const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
const MAPVK_VK_TO_VSC: u32 = 0;

pub struct WinInjector {
    feedback: Sender<Feedback>,
    /// `None` once we know ViGEmBus is missing (don't retry every report).
    bus: Option<Option<Arc<Bus>>>,
    pads: HashMap<u8, Pad>,
}

impl WinInjector {
    pub fn new(feedback: Sender<Feedback>) -> Self {
        Self { feedback, bus: None, pads: HashMap::new() }
    }

    fn pad(&mut self, index: u8) -> Option<&Pad> {
        if !self.pads.contains_key(&index) {
            let bus = self.bus.get_or_insert_with(|| match Bus::open() {
                Ok(b) => Some(b),
                Err(e) => {
                    tracing::warn!("virtual gamepads unavailable: {e:#}");
                    None
                }
            });
            let bus = bus.clone()?;
            match Pad::plug(bus, index, self.feedback.clone()) {
                Ok(p) => {
                    self.pads.insert(index, p);
                }
                Err(e) => {
                    tracing::warn!("virtual gamepad {index}: {e:#}");
                    return None;
                }
            }
        }
        self.pads.get(&index)
    }
}

fn send(inputs: &[Input]) {
    unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<Input>() as i32) };
}

fn mouse(dx: i32, dy: i32, data: u32, flags: u32) -> Input {
    Input { kind: INPUT_MOUSE, u: InputUnion { mi: MouseInput { dx, dy, mouse_data: data, flags, time: 0, extra: 0 } } }
}

fn key(vk: u16, scan: u16, flags: u32) -> Input {
    Input { kind: INPUT_KEYBOARD, u: InputUnion { ki: KeybdInput { vk, scan, flags, time: 0, extra: 0 } } }
}

/// Keys whose scan codes carry the E0 prefix.
fn is_extended(vk: u8) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0x6F | 0x90 | 0xA3 | 0xA5 | 0x2C)
}

impl Injector for WinInjector {
    fn inject(&mut self, ev: &InputEvent, _screen: (u32, u32)) {
        match *ev {
            InputEvent::Key { vk, down, .. } => {
                // Scan codes make games (DirectInput / raw input) see the key too.
                let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
                let mut flags = if down { 0 } else { KEYEVENTF_KEYUP };
                if is_extended(vk) {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                if scan != 0 {
                    flags |= KEYEVENTF_SCANCODE;
                }
                send(&[key(vk as u16, scan, flags)]);
            }
            InputEvent::Text(ref s) => {
                let inputs: Vec<Input> = s
                    .encode_utf16()
                    .flat_map(|u| [key(0, u, KEYEVENTF_UNICODE), key(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)])
                    .collect();
                send(&inputs);
            }
            InputEvent::MouseMove { dx, dy } => send(&[mouse(dx as i32, dy as i32, 0, MOUSEEVENTF_MOVE)]),
            InputEvent::MousePosition { x, y, width, height } => {
                // Normalised 0..65535 coordinates over the virtual desktop.
                let nx = (x.max(0) as i64 * 65535 / width.max(1) as i64) as i32;
                let ny = (y.max(0) as i64 * 65535 / height.max(1) as i64) as i32;
                send(&[mouse(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)]);
            }
            InputEvent::MouseButton { button, down } => {
                let (flags, data) = match (button, down) {
                    (1, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                    (1, false) => (MOUSEEVENTF_LEFTUP, 0),
                    (2, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                    (2, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                    (3, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                    (3, false) => (MOUSEEVENTF_RIGHTUP, 0),
                    (4 | 5, d) => (if d { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, button as u32 - 3),
                    _ => return,
                };
                send(&[mouse(0, 0, data, flags)]);
            }
            InputEvent::Scroll(v) => send(&[mouse(0, 0, v as i32 as u32, MOUSEEVENTF_WHEEL)]),
            InputEvent::HScroll(v) => send(&[mouse(0, 0, v as i32 as u32, MOUSEEVENTF_HWHEEL)]),
            InputEvent::GamepadArrival { index } => {
                let _ = self.pad(index);
            }
            InputEvent::Gamepad(s) => {
                // Controllers whose bit left the mask were unplugged.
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

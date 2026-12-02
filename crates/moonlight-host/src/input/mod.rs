//! Client input: parse the `0x0206` control messages and inject them into the
//! host OS (CoreGraphics on macOS, SendInput on Windows, XTest + uinput on Linux).
//!
//! Each packet is `BE32(size) ‖ LE32(magic) ‖ body`; key codes are Windows
//! virtual-key codes, which each backend maps to its native codes.

use std::sync::Arc;

use crossbeam_channel::Receiver;

use crate::stream::Shared;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac_gamepad;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod vigem;
#[cfg(target_os = "windows")]
mod windows;

const KEY_DOWN: u32 = 0x03;
const KEY_UP: u32 = 0x04;
const MOUSE_MOVE_ABS: u32 = 0x05;
const MOUSE_MOVE_REL: u32 = 0x07;
const MOUSE_BUTTON_DOWN: u32 = 0x08;
const MOUSE_BUTTON_UP: u32 = 0x09;
const SCROLL: u32 = 0x0A;
const MULTI_CONTROLLER: u32 = 0x0C;
const UTF8_TEXT: u32 = 0x17;
const SS_HSCROLL: u32 = 0x5500_0001;
const SS_CONTROLLER_ARRIVAL: u32 = 0x5500_0004;

#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    /// Windows virtual-key code.
    Key { vk: u8, down: bool, modifiers: u8 },
    Text(String),
    MouseMove { dx: i16, dy: i16 },
    /// Position within a `width` × `height` reference rectangle.
    MousePosition { x: i16, y: i16, width: i16, height: i16 },
    /// 1 left, 2 middle, 3 right, 4 X1, 5 X2.
    MouseButton { button: u8, down: bool },
    /// High-resolution units: 120 per notch; positive = up / right.
    Scroll(i16),
    HScroll(i16),
    Gamepad(GamepadState),
    GamepadArrival { index: u8 },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GamepadState {
    pub index: u8,
    /// Bitmask of connected controllers.
    pub active_mask: u16,
    /// Moonlight button bits (see `moonlight_stream::input::buttons`).
    pub buttons: u32,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
}

impl InputEvent {
    pub fn parse(p: &[u8]) -> Option<Self> {
        if p.len() < 8 {
            return None;
        }
        let size = u32::from_be_bytes(p[..4].try_into().ok()?) as usize;
        let magic = u32::from_le_bytes(p[4..8].try_into().ok()?);
        let body = p.get(8..(4 + size).min(p.len()))?;
        let be16 = |o: usize| body.get(o..o + 2).map(|b| i16::from_be_bytes([b[0], b[1]]));
        let le16 = |o: usize| body.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
        Some(match magic {
            KEY_DOWN | KEY_UP => InputEvent::Key {
                // moonlight-qt sets 0x80 in the high byte; only the low byte is the VK.
                vk: le16(1)? as u8,
                down: magic == KEY_DOWN,
                modifiers: *body.get(3)?,
            },
            UTF8_TEXT => InputEvent::Text(String::from_utf8_lossy(body).into_owned()),
            MOUSE_MOVE_REL => InputEvent::MouseMove { dx: be16(0)?, dy: be16(2)? },
            MOUSE_MOVE_ABS => InputEvent::MousePosition { x: be16(0)?, y: be16(2)?, width: be16(6)?.saturating_add(1), height: be16(8)?.saturating_add(1) },
            MOUSE_BUTTON_DOWN | MOUSE_BUTTON_UP => InputEvent::MouseButton { button: *body.first()?, down: magic == MOUSE_BUTTON_DOWN },
            SCROLL => InputEvent::Scroll(be16(0)?),
            SS_HSCROLL => InputEvent::HScroll(be16(0)?),
            SS_CONTROLLER_ARRIVAL => InputEvent::GamepadArrival { index: *body.first()? },
            MULTI_CONTROLLER => {
                let i16le = |o: usize| le16(o).map(|v| v as i16);
                InputEvent::Gamepad(GamepadState {
                    index: le16(2)? as u8,
                    active_mask: le16(4)?,
                    buttons: le16(8)? as u32 | (le16(22)? as u32) << 16,
                    left_trigger: *body.get(10)?,
                    right_trigger: *body.get(11)?,
                    left_x: i16le(12)?,
                    left_y: i16le(14)?,
                    right_x: i16le(16)?,
                    right_y: i16le(18)?,
                })
            }
            _ => return None,
        })
    }
}

/// Host → client messages produced by input backends.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feedback {
    /// Gamepad rumble: motor strengths 0..=65535.
    Rumble { index: u8, low: u16, high: u16 },
}

/// Platform input backend.
pub trait Injector {
    fn inject(&mut self, ev: &InputEvent, screen: (u32, u32));
}

struct NullInjector;
impl Injector for NullInjector {
    fn inject(&mut self, ev: &InputEvent, _: (u32, u32)) {
        tracing::trace!(?ev, "input (no injector)");
    }
}

fn platform_injector(feedback: crossbeam_channel::Sender<Feedback>) -> Box<dyn Injector> {
    #[cfg(target_os = "linux")]
    let _ = feedback;
    #[cfg(target_os = "macos")]
    return Box::new(macos::MacInjector::new(feedback));
    #[cfg(target_os = "windows")]
    return Box::new(windows::WinInjector::new(feedback));
    #[cfg(target_os = "linux")]
    return match linux::LinuxInjector::new() {
        Ok(i) => Box::new(i),
        Err(e) => {
            tracing::warn!("input injection unavailable: {e:#}");
            Box::new(NullInjector)
        }
    };
    #[allow(unreachable_code)]
    Box::new(NullInjector)
}

pub fn run(rx: Receiver<InputEvent>, shared: Arc<Shared>, feedback: crossbeam_channel::Sender<Feedback>) {
    let mut injector = if std::env::var_os("MOONLIGHT_HOST_NO_INPUT").is_some() { Box::new(NullInjector) } else { platform_injector(feedback) };
    while !shared.stopping() {
        match rx.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(ev) => {
                if let Some(tap) = &*shared.input_tap.lock().unwrap() {
                    let _ = tap.send(ev.clone());
                }
                let screen = *shared.capture_size.lock().unwrap();
                injector.inject(&ev, screen);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
}

/// Map an absolute position in the client's reference rectangle onto `screen`.
#[cfg_attr(windows, allow(dead_code))]
pub fn scale_position(x: i16, y: i16, width: i16, height: i16, screen: (u32, u32)) -> (f64, f64) {
    let fx = (x.max(0) as f64 / width.max(1) as f64).clamp(0.0, 1.0);
    let fy = (y.max(0) as f64 / height.max(1) as f64).clamp(0.0, 1.0);
    (fx * screen.0 as f64, fy * screen.1 as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build packets with the client's own encoder and parse them back.
    #[test]
    fn parses_what_the_client_sends() {
        let mk = |magic: u32, body: &[u8]| {
            let mut p = ((4 + body.len()) as u32).to_be_bytes().to_vec();
            p.extend_from_slice(&magic.to_le_bytes());
            p.extend_from_slice(body);
            p
        };
        // Key: flags, LE16 vk (with moonlight-qt's 0x80 high byte), modifiers, zero.
        assert_eq!(InputEvent::parse(&mk(KEY_DOWN, &[0, 0x41, 0x80, 1, 0, 0])), Some(InputEvent::Key { vk: 0x41, down: true, modifiers: 1 }));
        assert_eq!(InputEvent::parse(&mk(MOUSE_MOVE_REL, &[0xFF, 0xFE, 0, 5])), Some(InputEvent::MouseMove { dx: -2, dy: 5 }));
        let mut abs = Vec::new();
        for v in [100i16, 50, 0, 1919, 1079] {
            abs.extend_from_slice(&v.to_be_bytes());
        }
        assert_eq!(InputEvent::parse(&mk(MOUSE_MOVE_ABS, &abs)), Some(InputEvent::MousePosition { x: 100, y: 50, width: 1920, height: 1080 }));
        assert_eq!(InputEvent::parse(&mk(SCROLL, &[0, 120, 0, 120, 0, 0])), Some(InputEvent::Scroll(120)));
        assert_eq!(InputEvent::parse(&mk(UTF8_TEXT, "hé".as_bytes())), Some(InputEvent::Text("hé".into())));
        let mut pad = Vec::new();
        for v in [0x1Au16, 1, 3, 0x14, 0x1000] {
            pad.extend_from_slice(&v.to_le_bytes());
        }
        pad.extend_from_slice(&[10, 20]);
        for v in [100i16, -100, 0, 32767] {
            pad.extend_from_slice(&v.to_le_bytes());
        }
        for v in [0x9Cu16, 0x0001, 0x55] {
            pad.extend_from_slice(&v.to_le_bytes());
        }
        let Some(InputEvent::Gamepad(g)) = InputEvent::parse(&mk(MULTI_CONTROLLER, &pad)) else { panic!() };
        assert_eq!((g.index, g.active_mask, g.buttons, g.left_trigger, g.right_y), (1, 3, 0x1_1000, 10, 32767));
    }
}

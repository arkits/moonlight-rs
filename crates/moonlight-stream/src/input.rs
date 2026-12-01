//! Input packets (keyboard, mouse, gamepad, text), sent inside the encrypted
//! control stream as `0x0206` messages.
//!
//! Every packet is `BE32(size excluding this field) ‖ LE32(magic) ‖ body`.

use crate::control::{
    CHANNEL_GAMEPAD_BASE, CHANNEL_KEYBOARD, CHANNEL_MOUSE, ControlHandle, PTYPE_INPUT, Reliability,
};

const KEY_DOWN: u32 = 0x03;
const KEY_UP: u32 = 0x04;
const UTF8_TEXT: u32 = 0x17;
const MOUSE_MOVE_REL: u32 = 0x07;
const MOUSE_MOVE_ABS: u32 = 0x05;
const MOUSE_BUTTON_DOWN: u32 = 0x08;
const MOUSE_BUTTON_UP: u32 = 0x09;
const SCROLL: u32 = 0x0A;
const SS_HSCROLL: u32 = 0x5500_0001;
const MULTI_CONTROLLER: u32 = 0x0C;
const SS_CONTROLLER_ARRIVAL: u32 = 0x5500_0004;

pub mod modifiers {
    pub const SHIFT: u8 = 0x01;
    pub const CTRL: u8 = 0x02;
    pub const ALT: u8 = 0x04;
    pub const META: u8 = 0x08;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left = 1,
    Middle = 2,
    Right = 3,
    X1 = 4,
    X2 = 5,
}

/// Gamepad button bits (`buttonFlags` | `buttonFlags2 << 16`).
pub mod buttons {
    pub const UP: u32 = 0x0001;
    pub const DOWN: u32 = 0x0002;
    pub const LEFT: u32 = 0x0004;
    pub const RIGHT: u32 = 0x0008;
    pub const START: u32 = 0x0010;
    pub const BACK: u32 = 0x0020;
    pub const LS_CLK: u32 = 0x0040;
    pub const RS_CLK: u32 = 0x0080;
    pub const LB: u32 = 0x0100;
    pub const RB: u32 = 0x0200;
    pub const HOME: u32 = 0x0400;
    pub const A: u32 = 0x1000;
    pub const B: u32 = 0x2000;
    pub const X: u32 = 0x4000;
    pub const Y: u32 = 0x8000;
    pub const PADDLE1: u32 = 0x01_0000;
    pub const PADDLE2: u32 = 0x02_0000;
    pub const PADDLE3: u32 = 0x04_0000;
    pub const PADDLE4: u32 = 0x08_0000;
    pub const TOUCHPAD: u32 = 0x10_0000;
    pub const MISC: u32 = 0x20_0000;
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GamepadState {
    pub buttons: u32,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControllerType {
    Unknown = 0,
    Xbox = 1,
    PlayStation = 2,
    Nintendo = 3,
}

fn packet(magic: u32, body: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(8 + body.len());
    p.extend_from_slice(&((4 + body.len()) as u32).to_be_bytes());
    p.extend_from_slice(&magic.to_le_bytes());
    p.extend_from_slice(body);
    p
}

/// Cheap to clone; safe to use from any thread.
#[derive(Clone)]
pub struct InputSender {
    control: ControlHandle,
}

impl InputSender {
    pub(crate) fn new(control: ControlHandle) -> Self {
        Self { control }
    }

    fn send(&self, channel: u8, pkt: Vec<u8>) {
        self.control
            .send(PTYPE_INPUT, pkt, channel, Reliability::Reliable);
    }

    /// `vk` is a Windows virtual-key code.
    pub fn key(&self, vk: u16, down: bool, mods: u8) {
        let mut body = Vec::with_capacity(6);
        body.push(0); // flags (Sunshine extension)
        body.extend_from_slice(&vk.to_le_bytes());
        body.push(mods);
        body.extend_from_slice(&0u16.to_le_bytes());
        self.send(
            CHANNEL_KEYBOARD,
            packet(if down { KEY_DOWN } else { KEY_UP }, &body),
        );
    }

    pub fn text(&self, text: &str) {
        // The host accepts at most 32 bytes per packet; split on char boundaries.
        let mut start = 0;
        while start < text.len() {
            let mut end = (start + 32).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            self.send(
                CHANNEL_KEYBOARD,
                packet(UTF8_TEXT, &text.as_bytes()[start..end]),
            );
            start = end;
        }
    }

    pub fn mouse_move(&self, dx: i16, dy: i16) {
        if dx == 0 && dy == 0 {
            return;
        }
        let mut body = Vec::with_capacity(4);
        body.extend_from_slice(&dx.to_be_bytes());
        body.extend_from_slice(&dy.to_be_bytes());
        self.send(CHANNEL_MOUSE, packet(MOUSE_MOVE_REL, &body));
    }

    /// Absolute position within a `width`×`height` reference rectangle.
    pub fn mouse_position(&self, x: i16, y: i16, width: i16, height: i16) {
        let mut body = Vec::with_capacity(10);
        body.extend_from_slice(&x.to_be_bytes());
        body.extend_from_slice(&y.to_be_bytes());
        body.extend_from_slice(&0i16.to_be_bytes());
        body.extend_from_slice(&(width - 1).to_be_bytes());
        body.extend_from_slice(&(height - 1).to_be_bytes());
        self.send(CHANNEL_MOUSE, packet(MOUSE_MOVE_ABS, &body));
    }

    pub fn mouse_button(&self, button: MouseButton, down: bool) {
        self.send(
            CHANNEL_MOUSE,
            packet(
                if down {
                    MOUSE_BUTTON_DOWN
                } else {
                    MOUSE_BUTTON_UP
                },
                &[button as u8],
            ),
        );
    }

    /// Vertical scroll in high-resolution units (120 = one wheel notch; positive = up).
    pub fn scroll(&self, amount: i16) {
        if amount == 0 {
            return;
        }
        let mut body = Vec::with_capacity(6);
        body.extend_from_slice(&amount.to_be_bytes());
        body.extend_from_slice(&amount.to_be_bytes());
        body.extend_from_slice(&0i16.to_be_bytes());
        self.send(CHANNEL_MOUSE, packet(SCROLL, &body));
    }

    /// Horizontal scroll (positive = right).
    pub fn hscroll(&self, amount: i16) {
        if amount != 0 {
            self.send(CHANNEL_MOUSE, packet(SS_HSCROLL, &amount.to_be_bytes()));
        }
    }

    pub fn controller_arrival(
        &self,
        index: u8,
        active_mask: u16,
        kind: ControllerType,
        supported_buttons: u32,
        capabilities: u16,
    ) {
        let mut body = Vec::with_capacity(8);
        body.push(index);
        body.push(kind as u8);
        body.extend_from_slice(&capabilities.to_le_bytes());
        body.extend_from_slice(&supported_buttons.to_le_bytes());
        self.send(
            CHANNEL_GAMEPAD_BASE + index,
            packet(SS_CONTROLLER_ARRIVAL, &body),
        );
        // Follow with a neutral state so the host knows the active mask.
        self.controller(index, active_mask, &GamepadState::default());
    }

    pub fn controller(&self, index: u8, active_mask: u16, s: &GamepadState) {
        let mut b = Vec::with_capacity(26);
        b.extend_from_slice(&0x001Au16.to_le_bytes());
        b.extend_from_slice(&(index as u16).to_le_bytes());
        b.extend_from_slice(&active_mask.to_le_bytes());
        b.extend_from_slice(&0x0014u16.to_le_bytes());
        b.extend_from_slice(&(s.buttons as u16).to_le_bytes());
        b.push(s.left_trigger);
        b.push(s.right_trigger);
        for v in [s.left_x, s.left_y, s.right_x, s.right_y] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&0x009Cu16.to_le_bytes());
        b.extend_from_slice(&((s.buttons >> 16) as u16).to_le_bytes());
        b.extend_from_slice(&0x0055u16.to_le_bytes());
        self.send(CHANNEL_GAMEPAD_BASE + index, packet(MULTI_CONTROLLER, &b));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_sizes_match_c_structs() {
        // NV_KEYBOARD_PACKET = 14 bytes, NV_MULTI_CONTROLLER_PACKET = 34 bytes.
        assert_eq!(packet(KEY_DOWN, &[0; 6]).len(), 14);
        assert_eq!(&packet(KEY_DOWN, &[0; 6])[..4], &10u32.to_be_bytes());
        assert_eq!(packet(MULTI_CONTROLLER, &[0; 26]).len(), 34);
        assert_eq!(packet(MOUSE_MOVE_ABS, &[0; 10]).len(), 18);
    }
}

//! Input packets (keyboard, mouse, gamepad, text, touch, pen, controller
//! touchpads, motion sensors and batteries), sent inside the encrypted control
//! stream as `0x0206` messages.
//!
//! Every packet is `BE32(size excluding this field) ‖ LE32(magic) ‖ body`, with
//! the body's integers and floats little-endian (moonlight-common-c's `Input.h`).

use crate::control::{
    CHANNEL_GAMEPAD_BASE, CHANNEL_KEYBOARD, CHANNEL_MOUSE, CHANNEL_PEN, CHANNEL_SENSOR_BASE,
    CHANNEL_TOUCH, ControlHandle, PTYPE_INPUT, Reliability,
};
use crate::handshake::{FF_CONTROLLER_TOUCH_EVENTS, FF_PEN_TOUCH_EVENTS};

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
const SS_TOUCH: u32 = 0x5500_0002;
const SS_PEN: u32 = 0x5500_0003;
const SS_CONTROLLER_ARRIVAL: u32 = 0x5500_0004;
const SS_CONTROLLER_TOUCH: u32 = 0x5500_0005;
const SS_CONTROLLER_MOTION: u32 = 0x5500_0006;
const SS_CONTROLLER_BATTERY: u32 = 0x5500_0007;

/// Touch, pen and controller-touchpad event types (`LI_TOUCH_EVENT_*`).
pub mod touch {
    pub const HOVER: u8 = 0x00;
    pub const DOWN: u8 = 0x01;
    pub const UP: u8 = 0x02;
    pub const MOVE: u8 = 0x03;
    pub const CANCEL: u8 = 0x04;
    pub const BUTTON_ONLY: u8 = 0x05;
    pub const HOVER_LEAVE: u8 = 0x06;
    pub const CANCEL_ALL: u8 = 0x07;
    /// Rotation not known.
    pub const ROTATION_UNKNOWN: u16 = 0xFFFF;
    /// Pen tilt not known.
    pub const TILT_UNKNOWN: u8 = 0xFF;
}

/// Pen tool types and buttons (`LI_TOOL_TYPE_*`, `LI_PEN_BUTTON_*`).
pub mod pen {
    pub const TOOL_UNKNOWN: u8 = 0x00;
    pub const TOOL_PEN: u8 = 0x01;
    pub const TOOL_ERASER: u8 = 0x02;
    pub const BUTTON_PRIMARY: u8 = 0x01;
    pub const BUTTON_SECONDARY: u8 = 0x02;
    pub const BUTTON_TERTIARY: u8 = 0x04;
}

/// Accelerometer, in m/s² including gravity.
pub const MOTION_ACCEL: u8 = 0x01;
/// Gyroscope, in degrees per second.
pub const MOTION_GYRO: u8 = 0x02;

/// Controller capabilities announced at arrival (`LI_CCAP_*`).
pub mod caps {
    pub const ANALOG_TRIGGERS: u16 = 0x01;
    pub const RUMBLE: u16 = 0x02;
    pub const TRIGGER_RUMBLE: u16 = 0x04;
    pub const TOUCHPAD: u16 = 0x08;
    pub const ACCEL: u16 = 0x10;
    pub const GYRO: u16 = 0x20;
    pub const BATTERY_STATE: u16 = 0x40;
    pub const RGB_LED: u16 = 0x80;
    pub const DUAL_TOUCHPAD: u16 = 0x100;
}

/// Battery states (`LI_BATTERY_STATE_*`).
pub mod battery {
    pub const UNKNOWN: u8 = 0x00;
    pub const NOT_PRESENT: u8 = 0x01;
    pub const DISCHARGING: u8 = 0x02;
    pub const CHARGING: u8 = 0x03;
    pub const NOT_CHARGING: u8 = 0x04;
    pub const FULL: u8 = 0x05;
    pub const PERCENT_UNKNOWN: u8 = 0xFF;
}

/// A touchscreen contact. Coordinates are 0..1 across the stream's video.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Touch {
    pub event: u8,
    pub pointer_id: u32,
    pub x: f32,
    pub y: f32,
    /// Pressure 0..1 when touching, distance when hovering (0 if unknown).
    pub pressure_or_distance: f32,
    /// Contact ellipse, as a fraction of the screen (0 if unknown).
    pub contact_major: f32,
    pub contact_minor: f32,
    /// Degrees clockwise from vertical, or [`touch::ROTATION_UNKNOWN`].
    pub rotation: u16,
}

/// A pen or eraser sample. Coordinates are 0..1 across the stream's video.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pen {
    pub event: u8,
    pub tool: u8,
    /// `pen::BUTTON_*` bits.
    pub buttons: u8,
    pub x: f32,
    pub y: f32,
    pub pressure_or_distance: f32,
    pub rotation: u16,
    /// Degrees from perpendicular (0..90), or [`touch::TILT_UNKNOWN`].
    pub tilt: u8,
    pub contact_major: f32,
    pub contact_minor: f32,
}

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
    /// The host's `FF_*` flags.
    features: u32,
    sunshine: bool,
}

impl InputSender {
    pub(crate) fn new(control: ControlHandle, features: u32, sunshine: bool) -> Self {
        Self {
            control,
            features,
            sunshine,
        }
    }

    fn send(&self, channel: u8, pkt: Vec<u8>) {
        self.send_with(channel, pkt, Reliability::Reliable);
    }

    fn send_with(&self, channel: u8, pkt: Vec<u8>, reliability: Reliability) {
        self.control.send(PTYPE_INPUT, pkt, channel, reliability);
    }

    /// The host takes touchscreen and pen events.
    pub fn supports_touch(&self) -> bool {
        self.features & FF_PEN_TOUCH_EVENTS != 0
    }

    /// The host takes controller touchpad and motion events.
    pub fn supports_controller_touch(&self) -> bool {
        self.features & FF_CONTROLLER_TOUCH_EVENTS != 0
    }

    /// Touchscreen contact. Returns `false` (nothing sent) if the host doesn't take touch.
    pub fn touch(&self, t: &Touch) -> bool {
        if !self.supports_touch() {
            return false;
        }
        self.send(CHANNEL_TOUCH, packet(SS_TOUCH, &touch_body(t)));
        true
    }

    /// Pen or eraser sample. Returns `false` (nothing sent) if the host doesn't take pens.
    pub fn pen(&self, p: &Pen) -> bool {
        if !self.supports_touch() {
            return false;
        }
        self.send(CHANNEL_PEN, packet(SS_PEN, &pen_body(p)));
        true
    }

    /// A finger on a controller touchpad; `x`, `y` and `pressure` are 0..1.
    /// Returns `false` (nothing sent) if the host doesn't take controller touch.
    #[allow(clippy::too_many_arguments)]
    pub fn controller_touch(
        &self,
        index: u8,
        event: u8,
        touchpad: u8,
        pointer_id: u32,
        x: f32,
        y: f32,
        pressure: f32,
    ) -> bool {
        if !self.supports_controller_touch() {
            return false;
        }
        let mut b = Vec::with_capacity(20);
        b.extend_from_slice(&[index, event, 0, touchpad]);
        b.extend_from_slice(&pointer_id.to_le_bytes());
        for v in [x, y, pressure] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        self.send(CHANNEL_GAMEPAD_BASE + index, packet(SS_CONTROLLER_TOUCH, &b));
        true
    }

    /// A motion sensor sample ([`MOTION_ACCEL`] in m/s², [`MOTION_GYRO`] in deg/s).
    /// Sent unreliably (the next sample supersedes it), except an all-zero gyro
    /// sample, which is how a client says the gyro stopped. Samples are sequenced, so
    /// one delayed in the network is dropped rather than overriding that stop.
    pub fn controller_motion(&self, index: u8, kind: u8, x: f32, y: f32, z: f32) -> bool {
        if !self.supports_controller_touch() {
            return false;
        }
        let mut b = Vec::with_capacity(16);
        b.extend_from_slice(&[index, kind, 0, 0]);
        for v in [x, y, z] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        let reliability = if kind == MOTION_GYRO && x == 0.0 && y == 0.0 && z == 0.0 {
            Reliability::Reliable
        } else {
            Reliability::Unreliable
        };
        self.send_with(
            CHANNEL_SENSOR_BASE + index,
            packet(SS_CONTROLLER_MOTION, &b),
            reliability,
        );
        true
    }

    /// Battery state (`battery::*`) and percentage (or `battery::PERCENT_UNKNOWN`).
    pub fn controller_battery(&self, index: u8, state: u8, percent: u8) -> bool {
        if !self.sunshine {
            return false;
        }
        self.send(
            CHANNEL_GAMEPAD_BASE + index,
            packet(SS_CONTROLLER_BATTERY, &[index, state, percent, 0]),
        );
        true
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

fn touch_body(t: &Touch) -> Vec<u8> {
    let mut b = Vec::with_capacity(28);
    b.extend_from_slice(&[t.event, 0]);
    b.extend_from_slice(&t.rotation.to_le_bytes());
    b.extend_from_slice(&t.pointer_id.to_le_bytes());
    for v in [t.x, t.y, t.pressure_or_distance, t.contact_major, t.contact_minor] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b
}

fn pen_body(p: &Pen) -> Vec<u8> {
    let mut b = Vec::with_capacity(28);
    b.extend_from_slice(&[p.event, p.tool, p.buttons, 0]);
    for v in [p.x, p.y, p.pressure_or_distance] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&p.rotation.to_le_bytes());
    b.extend_from_slice(&[p.tilt, 0]);
    for v in [p.contact_major, p.contact_minor] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b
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

    #[test]
    fn extension_packets_match_c_structs() {
        // Sizes of SS_TOUCH_PACKET (36) and SS_PEN_PACKET (36), packed.
        let t = Touch {
            event: touch::MOVE,
            pointer_id: 0x0102_0304,
            x: 0.25,
            y: 0.5,
            pressure_or_distance: 1.0,
            contact_major: 0.0,
            contact_minor: 0.0,
            rotation: touch::ROTATION_UNKNOWN,
        };
        let tb = touch_body(&t);
        assert_eq!(packet(SS_TOUCH, &tb).len(), 36);
        assert_eq!(&tb[..8], &[3, 0, 0xFF, 0xFF, 4, 3, 2, 1]);
        assert_eq!(&tb[8..12], &0.25f32.to_le_bytes());

        let p = Pen {
            event: touch::DOWN,
            tool: pen::TOOL_ERASER,
            buttons: pen::BUTTON_PRIMARY,
            x: 0.1,
            y: 0.2,
            pressure_or_distance: 0.3,
            rotation: 90,
            tilt: 45,
            contact_major: 0.0,
            contact_minor: 0.0,
        };
        let pb = pen_body(&p);
        assert_eq!(packet(SS_PEN, &pb).len(), 36);
        assert_eq!(&pb[..4], &[1, 2, 1, 0]);
        // rotation and tilt follow the three floats.
        assert_eq!(&pb[16..20], &[90, 0, 45, 0]);
        assert_eq!(&pb[20..24], &0.0f32.to_le_bytes());
    }
}

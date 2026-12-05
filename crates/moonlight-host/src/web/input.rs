//! The browser's input messages on the `input` data channel.
//!
//! Each message is one event: a type byte, then little-endian fields.
//!
//! | type | event              | fields                                                        |
//! |------|--------------------|---------------------------------------------------------------|
//! | 0x01 | key                | vk u8, down u8, modifiers u8                                  |
//! | 0x02 | relative mouse     | dx i16, dy i16                                                |
//! | 0x03 | absolute mouse     | x u16, y u16, width u16, height u16                           |
//! | 0x04 | mouse button       | button u8 (1 left, 2 middle, 3 right, 4 X1, 5 X2), down u8    |
//! | 0x05 | vertical scroll    | amount i16 (120 per notch, positive = up)                     |
//! | 0x06 | horizontal scroll  | amount i16 (positive = right)                                 |
//! | 0x07 | gamepad state      | index u8, active mask u16, buttons u32, lt u8, rt u8, lx ly rx ry i16 (positive = right / up) |
//! | 0x08 | text               | UTF-8                                                         |
//! | 0x09 | gamepad connected  | index u8                                                      |
//!
//! Host → browser: `0x81` rumble, index u8, low u16, high u16; `0x82` the host ended the stream.

use crate::input::{Feedback, GamepadState, InputEvent};

pub fn parse(msg: &[u8]) -> Option<InputEvent> {
    let (&kind, b) = msg.split_first()?;
    let u8_at = |o: usize| b.get(o).copied();
    let u16_at = |o: usize| b.get(o..o + 2).map(|v| u16::from_le_bytes([v[0], v[1]]));
    let i16_at = |o: usize| u16_at(o).map(|v| v as i16);
    let clamp16 = |v: u16| v.min(i16::MAX as u16) as i16;
    Some(match kind {
        0x01 => InputEvent::Key { vk: u8_at(0)?, down: u8_at(1)? != 0, modifiers: u8_at(2)? },
        0x02 => InputEvent::MouseMove { dx: i16_at(0)?, dy: i16_at(2)? },
        0x03 => InputEvent::MousePosition { x: clamp16(u16_at(0)?), y: clamp16(u16_at(2)?), width: clamp16(u16_at(4)?), height: clamp16(u16_at(6)?) },
        0x04 => InputEvent::MouseButton { button: u8_at(0)?, down: u8_at(1)? != 0 },
        0x05 => InputEvent::Scroll(i16_at(0)?),
        0x06 => InputEvent::HScroll(i16_at(0)?),
        0x07 => InputEvent::Gamepad(GamepadState {
            index: u8_at(0)?.min(15),
            active_mask: u16_at(1)?,
            buttons: b.get(3..7).map(|v| u32::from_le_bytes([v[0], v[1], v[2], v[3]]))?,
            left_trigger: u8_at(7)?,
            right_trigger: u8_at(8)?,
            left_x: i16_at(9)?,
            left_y: i16_at(11)?,
            right_x: i16_at(13)?,
            right_y: i16_at(15)?,
        }),
        0x08 => InputEvent::Text(std::str::from_utf8(b).ok()?.to_string()),
        0x09 => InputEvent::GamepadArrival { index: u8_at(0)?.min(15) },
        _ => return None,
    })
}

pub fn encode_feedback(f: &Feedback) -> Vec<u8> {
    match *f {
        Feedback::Rumble { index, low, high } => {
            let mut v = vec![0x81, index];
            v.extend_from_slice(&low.to_le_bytes());
            v.extend_from_slice(&high.to_le_bytes());
            v
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_browser_messages() {
        assert_eq!(parse(&[0x01, 0x41, 1, 2]), Some(InputEvent::Key { vk: 0x41, down: true, modifiers: 2 }));
        assert_eq!(parse(&[0x02, 0xFE, 0xFF, 5, 0]), Some(InputEvent::MouseMove { dx: -2, dy: 5 }));
        assert_eq!(parse(&[0x03, 100, 0, 50, 0, 0x80, 7, 0x38, 4]), Some(InputEvent::MousePosition { x: 100, y: 50, width: 1920, height: 1080 }));
        assert_eq!(parse(&[0x04, 3, 0]), Some(InputEvent::MouseButton { button: 3, down: false }));
        assert_eq!(parse(&[0x05, 0x88, 0xFF]), Some(InputEvent::Scroll(-120)));
        assert_eq!(parse(&[0x08, b'h', b'i']), Some(InputEvent::Text("hi".into())));
        let mut pad = vec![0x07, 1, 3, 0];
        pad.extend_from_slice(&0x1000u32.to_le_bytes());
        pad.extend_from_slice(&[10, 20]);
        for v in [100i16, -100, 0, 32767] {
            pad.extend_from_slice(&v.to_le_bytes());
        }
        let Some(InputEvent::Gamepad(g)) = parse(&pad) else { panic!() };
        assert_eq!((g.index, g.active_mask, g.buttons, g.left_trigger, g.left_y, g.right_y), (1, 3, 0x1000, 10, -100, 32767));
        // Truncated messages are dropped, not misread.
        assert_eq!(parse(&pad[..10]), None);
        assert_eq!(parse(&[0x02, 1]), None);
        assert_eq!(parse(&[]), None);
    }
}

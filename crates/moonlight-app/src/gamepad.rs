//! Gamepads via gilrs → GameStream multi-controller packets.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gilrs::{Axis, Button, EventType, Gilrs};
use moonlight_stream::InputSender;
use moonlight_stream::input::{ControllerType, GamepadState, buttons};

pub struct GamepadPoller {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl GamepadPoller {
    pub fn start(input: InputSender) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("ml-gamepad".into())
                .spawn(move || run(input, &stop))
                .ok()
        };
        Self { stop, thread }
    }
}

impl Drop for GamepadPoller {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn button_bit(b: Button) -> u32 {
    match b {
        Button::South => buttons::A,
        Button::East => buttons::B,
        Button::West => buttons::X,
        Button::North => buttons::Y,
        Button::LeftTrigger => buttons::LB,
        Button::RightTrigger => buttons::RB,
        Button::Select => buttons::BACK,
        Button::Start => buttons::START,
        Button::Mode => buttons::HOME,
        Button::LeftThumb => buttons::LS_CLK,
        Button::RightThumb => buttons::RS_CLK,
        Button::DPadUp => buttons::UP,
        Button::DPadDown => buttons::DOWN,
        Button::DPadLeft => buttons::LEFT,
        Button::DPadRight => buttons::RIGHT,
        _ => 0,
    }
}

fn axis_i16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0) as i16
}

fn run(input: InputSender, stop: &AtomicBool) {
    let mut gilrs = match Gilrs::new() {
        Ok(g) => g,
        Err(e) => {
            tracing::warn!("gamepad support unavailable: {e}");
            return;
        }
    };
    // gilrs id → (controller slot, state)
    let mut pads: HashMap<gilrs::GamepadId, (u8, GamepadState)> = HashMap::new();
    let mask = |pads: &HashMap<gilrs::GamepadId, (u8, GamepadState)>| {
        pads.values().fold(0u16, |m, (i, _)| m | (1 << i))
    };
    let free_slot = |pads: &HashMap<gilrs::GamepadId, (u8, GamepadState)>| {
        (0..16u8).find(|s| !pads.values().any(|(i, _)| i == s))
    };

    let add = |pads: &mut HashMap<gilrs::GamepadId, (u8, GamepadState)>,
               id: gilrs::GamepadId,
               gilrs: &Gilrs| {
        if pads.contains_key(&id) {
            return;
        }
        let Some(slot) = free_slot(pads) else { return };
        pads.insert(id, (slot, GamepadState::default()));
        let name = gilrs.gamepad(id).name().to_lowercase();
        let kind = if name.contains("dualsense")
            || name.contains("dualshock")
            || name.contains("playstation")
        {
            ControllerType::PlayStation
        } else if name.contains("nintendo") || name.contains("switch") || name.contains("joy-con") {
            ControllerType::Nintendo
        } else {
            ControllerType::Xbox
        };
        tracing::info!(slot, name, ?kind, "gamepad connected");
        input.controller_arrival(slot, mask(pads), kind, 0x000F_F7FF | buttons::MISC, 0x01);
    };
    for (id, _) in gilrs.gamepads() {
        add(&mut pads, id, &gilrs);
    }

    while !stop.load(Ordering::Relaxed) {
        let mut dirty: Vec<gilrs::GamepadId> = Vec::new();
        while let Some(ev) = gilrs.next_event() {
            match ev.event {
                EventType::Connected => add(&mut pads, ev.id, &gilrs),
                EventType::Disconnected => {
                    if let Some((slot, _)) = pads.remove(&ev.id) {
                        tracing::info!(slot, "gamepad disconnected");
                        input.controller(slot, mask(&pads), &GamepadState::default());
                    }
                }
                EventType::ButtonPressed(b, _) | EventType::ButtonReleased(b, _) => {
                    let pressed = matches!(ev.event, EventType::ButtonPressed(..));
                    if let Some((_, s)) = pads.get_mut(&ev.id) {
                        let bit = button_bit(b);
                        if bit != 0 {
                            if pressed {
                                s.buttons |= bit
                            } else {
                                s.buttons &= !bit
                            }
                            dirty.push(ev.id);
                        }
                    }
                }
                EventType::ButtonChanged(b, v, _) => {
                    if let Some((_, s)) = pads.get_mut(&ev.id) {
                        match b {
                            Button::LeftTrigger2 => {
                                s.left_trigger = (v.clamp(0.0, 1.0) * 255.0) as u8
                            }
                            Button::RightTrigger2 => {
                                s.right_trigger = (v.clamp(0.0, 1.0) * 255.0) as u8
                            }
                            _ => continue,
                        }
                        dirty.push(ev.id);
                    }
                }
                EventType::AxisChanged(a, v, _) => {
                    if let Some((_, s)) = pads.get_mut(&ev.id) {
                        match a {
                            Axis::LeftStickX => s.left_x = axis_i16(v),
                            Axis::LeftStickY => s.left_y = axis_i16(v),
                            Axis::RightStickX => s.right_x = axis_i16(v),
                            Axis::RightStickY => s.right_y = axis_i16(v),
                            _ => continue,
                        }
                        dirty.push(ev.id);
                    }
                }
                _ => {}
            }
        }
        dirty.dedup();
        let m = mask(&pads);
        for id in dirty {
            if let Some((slot, s)) = pads.get(&id) {
                input.controller(*slot, m, s);
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

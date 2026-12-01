//! Gamepads via SDL3 → GameStream multi-controller packets, and host rumble →
//! controller motors. SDL is what moonlight-qt uses too: it has the community
//! controller database and drives rumble on macOS, Windows and Linux.
//!
//! All SDL calls happen on one dedicated thread; the session talks to it
//! through a channel.

use std::ffi::CStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use moonlight_stream::InputSender;
use moonlight_stream::input::{ControllerType, GamepadState, buttons};
use sdl3_sys::everything::*;

const MAX_PADS: usize = 16;
/// Rumble is (re)issued with this duration; the host sends a zero update to stop it.
const RUMBLE_MS: u32 = 30_000;

#[derive(Debug, Clone, Copy)]
enum Command {
    Rumble { slot: u16, low: u16, high: u16 },
    RumbleTriggers { slot: u16, left: u16, right: u16 },
}

pub struct GamepadPoller {
    stop: Arc<AtomicBool>,
    /// Set when someone holds Start + Back + LB + RB (moonlight-qt's "quit stream" combo).
    pub quit_combo: Arc<AtomicBool>,
    tx: Sender<Command>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl GamepadPoller {
    pub fn start(input: InputSender) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let quit_combo = Arc::new(AtomicBool::new(false));
        let (tx, rx) = crossbeam_channel::unbounded();
        let thread = {
            let (stop, quit) = (stop.clone(), quit_combo.clone());
            std::thread::Builder::new()
                .name("ml-gamepad".into())
                .spawn(move || run(input, rx, &stop, &quit))
                .ok()
        };
        Self { stop, quit_combo, tx, thread }
    }

    /// Host rumble request (`controller` = GameStream slot).
    pub fn rumble(&self, controller: u16, low: u16, high: u16) {
        let _ = self.tx.send(Command::Rumble {
            slot: controller,
            low,
            high,
        });
    }

    pub fn rumble_triggers(&self, controller: u16, left: u16, right: u16) {
        let _ = self.tx.send(Command::RumbleTriggers {
            slot: controller,
            left,
            right,
        });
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

const BUTTON_MAP: &[(SDL_GamepadButton, u32)] = &[
    (SDL_GAMEPAD_BUTTON_SOUTH, buttons::A),
    (SDL_GAMEPAD_BUTTON_EAST, buttons::B),
    (SDL_GAMEPAD_BUTTON_WEST, buttons::X),
    (SDL_GAMEPAD_BUTTON_NORTH, buttons::Y),
    (SDL_GAMEPAD_BUTTON_BACK, buttons::BACK),
    (SDL_GAMEPAD_BUTTON_GUIDE, buttons::HOME),
    (SDL_GAMEPAD_BUTTON_START, buttons::START),
    (SDL_GAMEPAD_BUTTON_LEFT_STICK, buttons::LS_CLK),
    (SDL_GAMEPAD_BUTTON_RIGHT_STICK, buttons::RS_CLK),
    (SDL_GAMEPAD_BUTTON_LEFT_SHOULDER, buttons::LB),
    (SDL_GAMEPAD_BUTTON_RIGHT_SHOULDER, buttons::RB),
    (SDL_GAMEPAD_BUTTON_DPAD_UP, buttons::UP),
    (SDL_GAMEPAD_BUTTON_DPAD_DOWN, buttons::DOWN),
    (SDL_GAMEPAD_BUTTON_DPAD_LEFT, buttons::LEFT),
    (SDL_GAMEPAD_BUTTON_DPAD_RIGHT, buttons::RIGHT),
    (SDL_GAMEPAD_BUTTON_MISC1, buttons::MISC),
    (SDL_GAMEPAD_BUTTON_RIGHT_PADDLE1, buttons::PADDLE1),
    (SDL_GAMEPAD_BUTTON_LEFT_PADDLE1, buttons::PADDLE2),
    (SDL_GAMEPAD_BUTTON_RIGHT_PADDLE2, buttons::PADDLE3),
    (SDL_GAMEPAD_BUTTON_LEFT_PADDLE2, buttons::PADDLE4),
    (SDL_GAMEPAD_BUTTON_TOUCHPAD, buttons::TOUCHPAD),
];

struct Pad {
    handle: *mut SDL_Gamepad,
    id: SDL_JoystickID,
    state: GamepadState,
}

fn sdl_error() -> String {
    unsafe {
        CStr::from_ptr(SDL_GetError())
            .to_string_lossy()
            .into_owned()
    }
}

fn controller_type(pad: *mut SDL_Gamepad) -> ControllerType {
    let t = unsafe { SDL_GetGamepadType(pad) };
    if t == SDL_GAMEPAD_TYPE_PS3 || t == SDL_GAMEPAD_TYPE_PS4 || t == SDL_GAMEPAD_TYPE_PS5 {
        ControllerType::PlayStation
    } else if t == SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_PRO
        || t == SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_JOYCON_LEFT
        || t == SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_JOYCON_RIGHT
        || t == SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_JOYCON_PAIR
    {
        ControllerType::Nintendo
    } else if t == SDL_GAMEPAD_TYPE_XBOX360 || t == SDL_GAMEPAD_TYPE_XBOXONE {
        ControllerType::Xbox
    } else {
        ControllerType::Unknown
    }
}

fn read_state(pad: *mut SDL_Gamepad) -> GamepadState {
    unsafe {
        let mut b = 0u32;
        for (sdl, bit) in BUTTON_MAP {
            if SDL_GetGamepadButton(pad, *sdl) {
                b |= bit;
            }
        }
        let axis = |a| SDL_GetGamepadAxis(pad, a);
        // SDL: +Y is down; GameStream (XInput): +Y is up.
        let flip = |v: i16| (-(v as i32)).clamp(-32768, 32767) as i16;
        let trigger = |v: i16| ((v.max(0) as u32 * 255) / 32767) as u8;
        GamepadState {
            buttons: b,
            left_trigger: trigger(axis(SDL_GAMEPAD_AXIS_LEFT_TRIGGER)),
            right_trigger: trigger(axis(SDL_GAMEPAD_AXIS_RIGHT_TRIGGER)),
            left_x: axis(SDL_GAMEPAD_AXIS_LEFTX),
            left_y: flip(axis(SDL_GAMEPAD_AXIS_LEFTY)),
            right_x: axis(SDL_GAMEPAD_AXIS_RIGHTX),
            right_y: flip(axis(SDL_GAMEPAD_AXIS_RIGHTY)),
        }
    }
}

/// Start + Back + LB + RB.
const QUIT_COMBO: u32 = buttons::START | buttons::BACK | buttons::LB | buttons::RB;

fn run(input: InputSender, rx: Receiver<Command>, stop: &AtomicBool, quit: &AtomicBool) {
    unsafe {
        // We never create SDL windows, so SDL must not wait for "focus" to report input.
        SDL_SetHint(SDL_HINT_JOYSTICK_ALLOW_BACKGROUND_EVENTS, c"1".as_ptr());
        if !SDL_Init(SDL_INIT_GAMEPAD) {
            tracing::warn!("gamepad support unavailable: {}", sdl_error());
            return;
        }
    }
    let mut pads: [Option<Pad>; MAX_PADS] = Default::default();
    let mask = |pads: &[Option<Pad>; MAX_PADS]| {
        pads.iter()
            .enumerate()
            .fold(0u16, |m, (i, p)| if p.is_some() { m | (1 << i) } else { m })
    };

    while !stop.load(Ordering::Relaxed) {
        unsafe {
            let mut ev: SDL_Event = std::mem::zeroed();
            while SDL_PollEvent(&mut ev) {
                let kind = SDL_EventType(ev.r#type);
                if kind == SDL_EVENT_GAMEPAD_ADDED {
                    let id = ev.gdevice.which;
                    if pads.iter().flatten().any(|p| p.id == id) {
                        continue;
                    }
                    let Some(slot) = pads.iter().position(Option::is_none) else {
                        continue;
                    };
                    let handle = SDL_OpenGamepad(id);
                    if handle.is_null() {
                        tracing::warn!("could not open gamepad: {}", sdl_error());
                        continue;
                    }
                    let name = CStr::from_ptr(SDL_GetGamepadName(handle))
                        .to_string_lossy()
                        .into_owned();
                    let kind = controller_type(handle);
                    pads[slot] = Some(Pad {
                        handle,
                        id,
                        state: GamepadState::default(),
                    });
                    tracing::info!(slot, name, ?kind, "gamepad connected");
                    // Capabilities: analog triggers + rumble (+ trigger rumble on Xbox One/Series).
                    let caps = 0x01
                        | 0x02
                        | if kind == ControllerType::Xbox {
                            0x04
                        } else {
                            0
                        };
                    input.controller_arrival(
                        slot as u8,
                        mask(&pads),
                        kind,
                        0x000F_F7FF | buttons::MISC | buttons::TOUCHPAD,
                        caps,
                    );
                } else if kind == SDL_EVENT_GAMEPAD_REMOVED {
                    let id = ev.gdevice.which;
                    if let Some(slot) = pads
                        .iter()
                        .position(|p| p.as_ref().is_some_and(|p| p.id == id))
                    {
                        let pad = pads[slot].take().unwrap();
                        SDL_CloseGamepad(pad.handle);
                        tracing::info!(slot, "gamepad disconnected");
                        input.controller(slot as u8, mask(&pads), &GamepadState::default());
                    }
                }
            }

            while let Ok(cmd) = rx.try_recv() {
                match cmd {
                    Command::Rumble { slot, low, high } => {
                        if let Some(Some(p)) = pads.get(slot as usize) {
                            SDL_RumbleGamepad(
                                p.handle,
                                low,
                                high,
                                if low == 0 && high == 0 { 0 } else { RUMBLE_MS },
                            );
                        }
                    }
                    Command::RumbleTriggers { slot, left, right } => {
                        if let Some(Some(p)) = pads.get(slot as usize) {
                            SDL_RumbleGamepadTriggers(
                                p.handle,
                                left,
                                right,
                                if left == 0 && right == 0 {
                                    0
                                } else {
                                    RUMBLE_MS
                                },
                            );
                        }
                    }
                }
            }

            let m = mask(&pads);
            for (slot, pad) in pads.iter_mut().enumerate() {
                let Some(pad) = pad else { continue };
                let s = read_state(pad.handle);
                if s != pad.state {
                    if s.buttons & QUIT_COMBO == QUIT_COMBO {
                        quit.store(true, Ordering::Relaxed);
                        // Release everything on the host instead of leaving buttons held.
                        input.controller(slot as u8, m, &GamepadState::default());
                        pad.state = s;
                        continue;
                    }
                    pad.state = s;
                    input.controller(slot as u8, m, &s);
                }
            }
        }
        // ~1 kHz polling: well under a frame of added input latency.
        std::thread::sleep(Duration::from_millis(1));
    }

    unsafe {
        for p in pads.iter_mut().filter_map(Option::take) {
            SDL_RumbleGamepad(p.handle, 0, 0, 0);
            SDL_CloseGamepad(p.handle);
        }
        SDL_QuitSubSystem(SDL_INIT_GAMEPAD);
    }
}

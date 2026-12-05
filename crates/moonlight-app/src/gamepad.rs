//! Gamepads via SDL3 → GameStream multi-controller packets, plus touchpads,
//! motion sensors and battery state; and host rumble, trigger rumble, LED colour
//! and DualSense adaptive triggers → the controller. SDL is what moonlight-qt
//! uses too: it has the community controller database and drives all of this on
//! macOS, Windows and Linux.
//!
//! All SDL calls happen on one dedicated thread; the session talks to it
//! through a channel.

use std::ffi::CStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use moonlight_stream::input::{
    ControllerType, GamepadState, MOTION_ACCEL, MOTION_GYRO, battery, buttons, caps, touch,
};
use moonlight_stream::{AdaptiveTriggers, InputSender};
use sdl3_sys::everything::*;

const MAX_PADS: usize = 16;
/// Rumble is (re)issued with this duration; the host sends a zero update to stop it.
const RUMBLE_MS: u32 = 30_000;

#[derive(Debug, Clone, Copy)]
enum Command {
    Rumble { slot: u16, low: u16, high: u16 },
    RumbleTriggers { slot: u16, left: u16, right: u16 },
    Motion { slot: u16, kind: u8, rate_hz: u16 },
    Led { slot: u16, rgb: [u8; 3] },
    AdaptiveTriggers(AdaptiveTriggers),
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

    /// The host wants motion sensor `kind` at `rate_hz` (0 = stop).
    pub fn set_motion(&self, controller: u16, kind: u8, rate_hz: u16) {
        let _ = self.tx.send(Command::Motion {
            slot: controller,
            kind,
            rate_hz,
        });
    }

    pub fn set_led(&self, controller: u16, rgb: [u8; 3]) {
        let _ = self.tx.send(Command::Led {
            slot: controller,
            rgb,
        });
    }

    pub fn adaptive_triggers(&self, t: AdaptiveTriggers) {
        let _ = self.tx.send(Command::AdaptiveTriggers(t));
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
    /// Accelerometer and gyro reporting, as the host asked for it.
    accel: Sensor,
    gyro: Sensor,
}

/// A motion sensor the host may have asked for, throttled to its report rate.
#[derive(Default)]
struct Sensor {
    /// Minimum time between samples sent; `None` when the host doesn't want them.
    period_ns: Option<u64>,
    last_ns: u64,
    last: [f32; 3],
}

impl Sensor {
    fn set_rate(&mut self, rate_hz: u16) {
        self.period_ns = (rate_hz > 0).then(|| (1_000_000_000 / rate_hz as u64).max(1_000_000));
        self.last_ns = 0;
    }

    /// Whether a sample taken at `now_ns` should be sent (the rate allows it and it changed).
    fn take(&mut self, now_ns: u64, data: [f32; 3]) -> bool {
        let Some(period) = self.period_ns else { return false };
        if now_ns < self.last_ns + period || data == self.last {
            return false;
        }
        self.last_ns = now_ns;
        self.last = data;
        true
    }
}

/// SDL's power state → GameStream battery state and percentage.
fn battery_state(state: SDL_PowerState, percent: i32) -> (u8, u8) {
    let kind = if state == SDL_POWERSTATE_ON_BATTERY {
        battery::DISCHARGING
    } else if state == SDL_POWERSTATE_NO_BATTERY {
        battery::NOT_PRESENT
    } else if state == SDL_POWERSTATE_CHARGING {
        battery::CHARGING
    } else if state == SDL_POWERSTATE_CHARGED {
        battery::FULL
    } else {
        battery::UNKNOWN
    };
    let percent = if percent < 0 {
        battery::PERCENT_UNKNOWN
    } else {
        percent.min(100) as u8
    };
    (kind, percent)
}

/// What the controller can do, for the arrival message.
fn capabilities(pad: *mut SDL_Gamepad) -> u16 {
    unsafe {
        let props = SDL_GetGamepadProperties(pad);
        let has = |name: *const std::ffi::c_char| SDL_GetBooleanProperty(props, name, false);
        let mut c = caps::ANALOG_TRIGGERS;
        if has(SDL_PROP_GAMEPAD_CAP_RUMBLE_BOOLEAN) {
            c |= caps::RUMBLE;
        }
        if has(SDL_PROP_GAMEPAD_CAP_TRIGGER_RUMBLE_BOOLEAN) {
            c |= caps::TRIGGER_RUMBLE;
        }
        if has(SDL_PROP_GAMEPAD_CAP_RGB_LED_BOOLEAN) {
            c |= caps::RGB_LED;
        }
        let touchpads = SDL_GetNumGamepadTouchpads(pad);
        if touchpads > 0 {
            c |= caps::TOUCHPAD;
        }
        if touchpads > 1 {
            c |= caps::DUAL_TOUCHPAD;
        }
        if SDL_GamepadHasSensor(pad, SDL_SENSOR_ACCEL) {
            c |= caps::ACCEL;
        }
        if SDL_GamepadHasSensor(pad, SDL_SENSOR_GYRO) {
            c |= caps::GYRO;
        }
        // SDL reports power state for every controller (wired ones as charging or no battery).
        c | caps::BATTERY_STATE
    }
}

/// rad/s → deg/s.
const RAD_TO_DEG: f32 = 57.295_78;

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

/// The slot and state of the pad SDL knows as `id`.
fn find(pads: &mut [Option<Pad>; MAX_PADS], id: SDL_JoystickID) -> Option<(u8, &mut Pad)> {
    pads.iter_mut()
        .enumerate()
        .find_map(|(i, p)| p.as_mut().filter(|p| p.id == id).map(|p| (i as u8, p)))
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
                        accel: Sensor::default(),
                        gyro: Sensor::default(),
                    });
                    let caps = capabilities(handle);
                    tracing::info!(slot, name, ?kind, caps = format!("{caps:#x}"), "gamepad connected");
                    input.controller_arrival(
                        slot as u8,
                        mask(&pads),
                        kind,
                        0x000F_F7FF | buttons::MISC | buttons::TOUCHPAD,
                        caps,
                    );
                    let mut percent = -1;
                    let (state, percent) =
                        battery_state(SDL_GetGamepadPowerInfo(handle, &mut percent), percent);
                    if state != battery::UNKNOWN {
                        input.controller_battery(slot as u8, state, percent);
                    }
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
                } else if kind == SDL_EVENT_GAMEPAD_SENSOR_UPDATE {
                    let e = ev.gsensor;
                    let Some((slot, pad)) = find(&mut pads, e.which) else { continue };
                    if e.sensor == SDL_SENSOR_ACCEL.0 {
                        if pad.accel.take(e.timestamp, e.data) {
                            let [x, y, z] = e.data;
                            input.controller_motion(slot, MOTION_ACCEL, x, y, z);
                        }
                    } else if e.sensor == SDL_SENSOR_GYRO.0 && pad.gyro.take(e.timestamp, e.data) {
                        let [x, y, z] = e.data.map(|v| v * RAD_TO_DEG);
                        input.controller_motion(slot, MOTION_GYRO, x, y, z);
                    }
                } else if kind == SDL_EVENT_GAMEPAD_TOUCHPAD_DOWN
                    || kind == SDL_EVENT_GAMEPAD_TOUCHPAD_MOTION
                    || kind == SDL_EVENT_GAMEPAD_TOUCHPAD_UP
                {
                    let e = ev.gtouchpad;
                    let Some((slot, _)) = find(&mut pads, e.which) else { continue };
                    let event = if kind == SDL_EVENT_GAMEPAD_TOUCHPAD_DOWN {
                        touch::DOWN
                    } else if kind == SDL_EVENT_GAMEPAD_TOUCHPAD_UP {
                        touch::UP
                    } else {
                        touch::MOVE
                    };
                    input.controller_touch(
                        slot,
                        event,
                        e.touchpad as u8,
                        e.finger as u32,
                        e.x,
                        e.y,
                        e.pressure,
                    );
                } else if kind == SDL_EVENT_JOYSTICK_BATTERY_UPDATED {
                    let e = ev.jbattery;
                    let Some((slot, _)) = find(&mut pads, e.which) else { continue };
                    let (state, percent) = battery_state(e.state, e.percent);
                    input.controller_battery(slot, state, percent);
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
                    Command::Motion {
                        slot,
                        kind,
                        rate_hz,
                    } => {
                        let Some(Some(p)) = pads.get_mut(slot as usize) else { continue };
                        let (sensor, state) = match kind {
                            MOTION_ACCEL => (SDL_SENSOR_ACCEL, &mut p.accel),
                            MOTION_GYRO => (SDL_SENSOR_GYRO, &mut p.gyro),
                            _ => continue,
                        };
                        let was_on = state.period_ns.is_some();
                        state.set_rate(rate_hz);
                        if !SDL_SetGamepadSensorEnabled(p.handle, sensor, rate_hz > 0) {
                            tracing::debug!(slot, kind, "sensor unavailable: {}", sdl_error());
                        }
                        tracing::info!(slot, kind, rate_hz, "motion reporting");
                        // A zero gyro sample tells the host the gyro stopped.
                        if was_on && rate_hz == 0 && kind == MOTION_GYRO {
                            input.controller_motion(slot as u8, MOTION_GYRO, 0.0, 0.0, 0.0);
                        }
                    }
                    Command::Led { slot, rgb } => {
                        if let Some(Some(p)) = pads.get(slot as usize) {
                            SDL_SetGamepadLED(p.handle, rgb[0], rgb[1], rgb[2]);
                        }
                    }
                    Command::AdaptiveTriggers(t) => {
                        // DualSense only; the effect report is its native format.
                        if let Some(Some(p)) = pads.get(t.controller as usize)
                            && SDL_GetGamepadType(p.handle) == SDL_GAMEPAD_TYPE_PS5
                        {
                            let effect = t.ds5_effect();
                            SDL_SendGamepadEffect(
                                p.handle,
                                effect.as_ptr().cast(),
                                effect.len() as i32,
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
            SDL_SetGamepadSensorEnabled(p.handle, SDL_SENSOR_ACCEL, false);
            SDL_SetGamepadSensorEnabled(p.handle, SDL_SENSOR_GYRO, false);
            SDL_RumbleGamepad(p.handle, 0, 0, 0);
            SDL_CloseGamepad(p.handle);
        }
        SDL_QuitSubSystem(SDL_INIT_GAMEPAD);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensors_follow_the_host_rate_and_skip_repeats() {
        let mut s = Sensor::default();
        assert!(!s.take(1, [1.0, 0.0, 0.0]), "off until the host asks");
        s.set_rate(100); // every 10 ms
        assert!(s.take(10_000_000, [1.0, 0.0, 0.0]));
        assert!(!s.take(15_000_000, [2.0, 0.0, 0.0]), "too soon");
        assert!(s.take(20_000_000, [2.0, 0.0, 0.0]));
        assert!(!s.take(40_000_000, [2.0, 0.0, 0.0]), "unchanged");
        s.set_rate(5000);
        assert_eq!(s.period_ns, Some(1_000_000), "at most 1 kHz");
        s.set_rate(0);
        assert!(!s.take(u64::MAX / 2, [3.0, 0.0, 0.0]));
    }

    #[test]
    fn battery_states_map_to_gamestream() {
        assert_eq!(battery_state(SDL_POWERSTATE_ON_BATTERY, 42), (battery::DISCHARGING, 42));
        assert_eq!(battery_state(SDL_POWERSTATE_CHARGING, -1), (battery::CHARGING, battery::PERCENT_UNKNOWN));
        assert_eq!(battery_state(SDL_POWERSTATE_CHARGED, 100), (battery::FULL, 100));
        assert_eq!(battery_state(SDL_POWERSTATE_NO_BATTERY, -1).0, battery::NOT_PRESENT);
        assert_eq!(battery_state(SDL_POWERSTATE_ERROR, 7).0, battery::UNKNOWN);
    }
}

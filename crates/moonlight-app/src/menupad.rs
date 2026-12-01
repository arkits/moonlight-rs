//! Controller navigation for the library ("couch mode"): D-pad / left stick move
//! the focus, A opens, B goes back, Start opens settings.
//!
//! Runs only while no stream is active — the stream has its own SDL poller that
//! forwards everything to the host — so SDL is never used from two threads.

use std::ffi::CStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sdl3_sys::everything::*;

use crate::app::Nav;

pub struct MenuPad {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MenuPad {
    pub fn start(tx: futures::channel::mpsc::UnboundedSender<Nav>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let thread = std::thread::Builder::new().name("ml-menupad".into()).spawn(move || run(tx, &s)).ok();
        Self { stop, thread }
    }
}

impl Drop for MenuPad {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Auto-repeat for held directions: first repeat after 350 ms, then every 110 ms.
struct Repeat {
    held: Option<(Nav, Instant, bool)>,
}

impl Repeat {
    fn update(&mut self, dir: Option<Nav>, now: Instant) -> Option<Nav> {
        match (dir, self.held) {
            (None, _) => {
                self.held = None;
                None
            }
            (Some(d), Some((h, since, repeating))) if d == h => {
                let wait = if repeating { Duration::from_millis(110) } else { Duration::from_millis(350) };
                if now.duration_since(since) >= wait {
                    self.held = Some((d, now, true));
                    Some(d)
                } else {
                    None
                }
            }
            (Some(d), _) => {
                self.held = Some((d, now, false));
                Some(d)
            }
        }
    }
}

fn run(tx: futures::channel::mpsc::UnboundedSender<Nav>, stop: &AtomicBool) {
    unsafe {
        SDL_SetHint(SDL_HINT_JOYSTICK_ALLOW_BACKGROUND_EVENTS, c"1".as_ptr());
        if !SDL_Init(SDL_INIT_GAMEPAD) {
            tracing::debug!("menu gamepad navigation unavailable: {}", CStr::from_ptr(SDL_GetError()).to_string_lossy());
            return;
        }
    }
    let mut pads: Vec<*mut SDL_Gamepad> = Vec::new();
    let mut repeat = Repeat { held: None };
    let mut prev_buttons = [false; 3];
    while !stop.load(Ordering::Relaxed) {
        unsafe {
            let mut ev: SDL_Event = std::mem::zeroed();
            while SDL_PollEvent(&mut ev) {
                let kind = SDL_EventType(ev.r#type);
                if kind == SDL_EVENT_GAMEPAD_ADDED {
                    let p = SDL_OpenGamepad(ev.gdevice.which);
                    if !p.is_null() {
                        pads.push(p);
                    }
                } else if kind == SDL_EVENT_GAMEPAD_REMOVED {
                    pads.retain(|&p| {
                        let keep = SDL_GetGamepadID(p) != ev.gdevice.which;
                        if !keep {
                            SDL_CloseGamepad(p);
                        }
                        keep
                    });
                }
            }
            let any = |b| pads.iter().any(|&p| SDL_GetGamepadButton(p, b));
            let axis = |a| pads.iter().map(|&p| SDL_GetGamepadAxis(p, a) as i32).max_by_key(|v| v.abs()).unwrap_or(0);
            const DEAD: i32 = 20_000;
            let (x, y) = (axis(SDL_GAMEPAD_AXIS_LEFTX), axis(SDL_GAMEPAD_AXIS_LEFTY));
            let dir = if any(SDL_GAMEPAD_BUTTON_DPAD_UP) || y < -DEAD {
                Some(Nav::Up)
            } else if any(SDL_GAMEPAD_BUTTON_DPAD_DOWN) || y > DEAD {
                Some(Nav::Down)
            } else if any(SDL_GAMEPAD_BUTTON_DPAD_LEFT) || x < -DEAD {
                Some(Nav::Left)
            } else if any(SDL_GAMEPAD_BUTTON_DPAD_RIGHT) || x > DEAD {
                Some(Nav::Right)
            } else {
                None
            };
            if let Some(d) = repeat.update(dir, Instant::now()) {
                let _ = tx.unbounded_send(d);
            }
            // Edge-triggered buttons.
            for (i, (button, nav)) in [(SDL_GAMEPAD_BUTTON_SOUTH, Nav::Activate), (SDL_GAMEPAD_BUTTON_EAST, Nav::Back), (SDL_GAMEPAD_BUTTON_START, Nav::Settings)].into_iter().enumerate() {
                let down = any(button);
                if down && !prev_buttons[i] {
                    let _ = tx.unbounded_send(nav);
                }
                prev_buttons[i] = down;
            }
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    unsafe {
        for p in pads {
            SDL_CloseGamepad(p);
        }
        SDL_QuitSubSystem(SDL_INIT_GAMEPAD);
    }
}

//! Controller diagnostic: `cargo run -p moonlight-app --example gamepads`
//! Lists the gamepads SDL sees, rumbles each for half a second, then prints
//! live button/axis changes for 5 seconds.

use std::ffi::CStr;
use std::time::{Duration, Instant};

use sdl3_sys::everything::*;

fn main() {
    unsafe {
        SDL_SetHint(SDL_HINT_JOYSTICK_ALLOW_BACKGROUND_EVENTS, c"1".as_ptr());
        assert!(
            SDL_Init(SDL_INIT_GAMEPAD),
            "SDL_Init: {}",
            CStr::from_ptr(SDL_GetError()).to_string_lossy()
        );
        // Give Bluetooth/HID enumeration a moment.
        let t = Instant::now();
        let mut ev: SDL_Event = std::mem::zeroed();
        while t.elapsed() < Duration::from_millis(1500) {
            while SDL_PollEvent(&mut ev) {}
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut count = 0;
        let ids = SDL_GetGamepads(&mut count);
        println!("{count} gamepad(s)");
        let mut pads = Vec::new();
        for i in 0..count as usize {
            let pad = SDL_OpenGamepad(*ids.add(i));
            if pad.is_null() {
                continue;
            }
            let name = CStr::from_ptr(SDL_GetGamepadName(pad)).to_string_lossy();
            let ok = SDL_RumbleGamepad(pad, 0xC000, 0xC000, 500);
            println!(
                "  {name} — type {}, rumble {}",
                SDL_GetGamepadType(pad).0,
                if ok { "ok" } else { "unsupported" }
            );
            pads.push(pad);
        }
        SDL_free(ids as *mut _);
        let t = Instant::now();
        let mut last = vec![0u64; pads.len()];
        while t.elapsed() < Duration::from_secs(5) && !pads.is_empty() {
            while SDL_PollEvent(&mut ev) {}
            for (i, &pad) in pads.iter().enumerate() {
                let mut sig = 0u64;
                for b in 0..SDL_GAMEPAD_BUTTON_COUNT.0 {
                    if SDL_GetGamepadButton(pad, SDL_GamepadButton(b)) {
                        sig |= 1 << b;
                    }
                }
                let lx = SDL_GetGamepadAxis(pad, SDL_GAMEPAD_AXIS_LEFTX) / 8192;
                sig |= ((lx as i64 + 8) as u64) << 40;
                if sig != last[i] {
                    println!("  pad {i}: buttons {:#x} left-x {}", sig & 0xFF_FFFF, lx);
                    last[i] = sig;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        for p in pads {
            SDL_CloseGamepad(p);
        }
        SDL_Quit();
    }
}

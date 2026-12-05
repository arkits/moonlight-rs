//! Linux input injection: keyboard and mouse through XTest (X11 / XWayland),
//! gamepads as virtual Xbox 360 pads through `/dev/uinput`, with rumble: games'
//! force-feedback effects are sent back to the client.

use std::collections::HashMap;
use std::ffi::c_int;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use x11_dl::{xlib, xtest};

use super::{Feedback, GamepadState, InputEvent, Injector};

pub struct LinuxInjector {
    xlib: xlib::Xlib,
    xtest: xtest::Xf86vmode,
    display: *mut xlib::Display,
    scroll: i32,
    hscroll: i32,
    pads: HashMap<u8, Option<Gamepad>>,
    spares: Option<Vec<u8>>,
    /// `(keysym, keycode)` currently mapped onto spare keycodes, oldest first.
    remapped: Vec<(u64, u8)>,
    feedback: Sender<Feedback>,
}

unsafe impl Send for LinuxInjector {}

impl LinuxInjector {
    pub fn new(feedback: Sender<Feedback>) -> anyhow::Result<Self> {
        let xlib = xlib::Xlib::open().map_err(|e| anyhow::anyhow!("libX11: {e}"))?;
        let xtest = xtest::Xf86vmode::open().map_err(|e| anyhow::anyhow!("libXtst: {e}"))?;
        let display = unsafe { (xlib.XOpenDisplay)(std::ptr::null()) };
        if display.is_null() {
            anyhow::bail!("cannot open X display (is DISPLAY set?)");
        }
        Ok(Self { xlib, xtest, display, scroll: 0, hscroll: 0, pads: HashMap::new(), spares: None, remapped: Vec::new(), feedback })
    }

    /// Type one character: through its key when the layout has one (with Shift
    /// for the second level), otherwise by mapping it onto a spare keycode.
    fn type_char(&mut self, ch: char) {
        let cp = ch as u32;
        let sym: u64 = match ch {
            '\n' | '\r' => 0xFF0D,
            '\t' => 0xFF09,
            _ if matches!(cp, 0x20..=0x7E | 0xA0..=0xFF) => cp as u64,
            _ => 0x0100_0000 | cp as u64,
        };
        let d = self.display;
        unsafe {
            let code = (self.xlib.XKeysymToKeycode)(d, sym);
            if code != 0 {
                let level0 = (self.xlib.XKeycodeToKeysym)(d, code, 0);
                let level1 = (self.xlib.XKeycodeToKeysym)(d, code, 1);
                if level0 == sym || level1 == sym {
                    let shift = (self.xlib.XKeysymToKeycode)(d, 0xFFE1);
                    let need_shift = level0 != sym;
                    if need_shift {
                        (self.xtest.XTestFakeKeyEvent)(d, shift as u32, 1, 0);
                    }
                    (self.xtest.XTestFakeKeyEvent)(d, code as u32, 1, 0);
                    (self.xtest.XTestFakeKeyEvent)(d, code as u32, 0, 0);
                    if need_shift {
                        (self.xtest.XTestFakeKeyEvent)(d, shift as u32, 0, 0);
                    }
                    return;
                }
            }
            // Apps resolve keycodes when they process the event, so the remap has to
            // outlive the key press: keep a few around, recycling the oldest.
            let code = match self.remapped.iter().position(|&(s, _)| s == sym) {
                Some(i) => self.remapped[i].1,
                None => {
                    let Some(code) = self.claim_spare() else {
                        return tracing::debug!(?ch, "no spare keycode to type with");
                    };
                    let mut syms = [sym, sym];
                    (self.xlib.XChangeKeyboardMapping)(d, code as c_int, 2, syms.as_mut_ptr(), 1);
                    (self.xlib.XSync)(d, 0);
                    // Let clients process the MappingNotify before the key arrives
                    // (as xdotool does); otherwise they may still see the old map.
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    self.remapped.push((sym, code));
                    code
                }
            };
            (self.xtest.XTestFakeKeyEvent)(d, code as u32, 1, 0);
            (self.xtest.XTestFakeKeyEvent)(d, code as u32, 0, 0);
        }
    }

    /// A keycode for a new remap: an unused spare, or the least recently mapped one.
    fn claim_spare(&mut self) -> Option<u8> {
        if self.spares.is_none() {
            self.spares = Some(self.find_spares());
        }
        let spares = self.spares.as_ref().unwrap();
        if let Some(&c) = spares.iter().find(|c| !self.remapped.iter().any(|(_, r)| r == *c)) {
            return Some(c);
        }
        if self.remapped.is_empty() {
            return None;
        }
        Some(self.remapped.remove(0).1)
    }

    /// Keycodes with no symbols bound (up to 8), for temporary remaps.
    fn find_spares(&self) -> Vec<u8> {
        unsafe {
            let (mut min, mut max) = (0, 0);
            (self.xlib.XDisplayKeycodes)(self.display, &mut min, &mut max);
            let mut per = 0;
            let map = (self.xlib.XGetKeyboardMapping)(self.display, min as u8, max - min + 1, &mut per);
            if map.is_null() {
                return Vec::new();
            }
            let found = (min..=max)
                .rev()
                .filter(|&code| {
                    let base = ((code - min) * per) as usize;
                    (0..per as usize).all(|i| *map.add(base + i) == 0)
                })
                .take(8)
                .map(|c| c as u8)
                .collect();
            (self.xlib.XFree)(map as *mut _);
            found
        }
    }

    fn click(&self, button: u32) {
        unsafe {
            (self.xtest.XTestFakeButtonEvent)(self.display, button, 1, 0);
            (self.xtest.XTestFakeButtonEvent)(self.display, button, 0, 0);
        }
    }

    fn pointer(&self) -> (c_int, c_int) {
        let (mut root, mut child) = (0, 0);
        let (mut rx, mut ry, mut wx, mut wy, mut mask) = (0, 0, 0, 0, 0);
        unsafe {
            let screen = (self.xlib.XDefaultScreen)(self.display);
            let root_win = (self.xlib.XRootWindow)(self.display, screen);
            (self.xlib.XQueryPointer)(self.display, root_win, &mut root, &mut child, &mut rx, &mut ry, &mut wx, &mut wy, &mut mask);
        }
        (rx, ry)
    }

    fn screen_size(&self) -> (u32, u32) {
        unsafe {
            let screen = (self.xlib.XDefaultScreen)(self.display);
            ((self.xlib.XDisplayWidth)(self.display, screen) as u32, (self.xlib.XDisplayHeight)(self.display, screen) as u32)
        }
    }
}

impl Drop for LinuxInjector {
    fn drop(&mut self) {
        unsafe {
            for &(_, code) in &self.remapped {
                let mut none = [0u64, 0u64];
                (self.xlib.XChangeKeyboardMapping)(self.display, code as c_int, 2, none.as_mut_ptr(), 1);
            }
            (self.xlib.XSync)(self.display, 0);
            (self.xlib.XCloseDisplay)(self.display)
        };
    }
}

impl Injector for LinuxInjector {
    fn inject(&mut self, ev: &InputEvent, _screen: (u32, u32)) {
        let d = self.display;
        match *ev {
            InputEvent::Key { vk, down, .. } => {
                let Some(sym) = vk_to_keysym(vk) else {
                    return tracing::debug!(vk, "unmapped key");
                };
                unsafe {
                    let code = (self.xlib.XKeysymToKeycode)(d, sym as xlib::KeySym);
                    if code != 0 {
                        (self.xtest.XTestFakeKeyEvent)(d, code as u32, down as c_int, 0);
                    }
                }
            }
            InputEvent::Text(ref text) => {
                for ch in text.chars() {
                    self.type_char(ch);
                }
            }
            InputEvent::MouseMove { dx, dy } => {
                // x11-dl's XTestFakeRelativeMotionEvent binding doesn't match libXtst's
                // signature, so move relative to the queried pointer position instead.
                let (x, y) = self.pointer();
                let (w, h) = self.screen_size();
                let nx = (x + dx as c_int).clamp(0, w as c_int - 1);
                let ny = (y + dy as c_int).clamp(0, h as c_int - 1);
                unsafe { (self.xtest.XTestFakeMotionEvent)(d, -1, nx, ny, 0) };
            }
            InputEvent::MousePosition { x, y, width, height } => {
                let (fx, fy) = super::scale_position(x, y, width, height, self.screen_size());
                unsafe { (self.xtest.XTestFakeMotionEvent)(d, -1, fx as c_int, fy as c_int, 0) };
            }
            InputEvent::MouseButton { button, down } => {
                let b = match button {
                    1 => 1,
                    2 => 2,
                    3 => 3,
                    4 => 8,
                    5 => 9,
                    _ => return,
                };
                unsafe { (self.xtest.XTestFakeButtonEvent)(d, b, down as c_int, 0) };
            }
            InputEvent::Scroll(v) => {
                self.scroll += v as i32;
                while self.scroll.abs() >= 120 {
                    self.click(if self.scroll > 0 { 4 } else { 5 });
                    self.scroll -= 120 * self.scroll.signum();
                }
            }
            InputEvent::HScroll(v) => {
                self.hscroll += v as i32;
                while self.hscroll.abs() >= 120 {
                    self.click(if self.hscroll > 0 { 7 } else { 6 });
                    self.hscroll -= 120 * self.hscroll.signum();
                }
            }
            InputEvent::GamepadArrival { index } => {
                let feedback = &self.feedback;
                self.pads.entry(index).or_insert_with(|| Gamepad::create(index, feedback.clone()).map_err(|e| tracing::warn!("virtual gamepad: {e:#}")).ok());
            }
            InputEvent::Gamepad(s) => {
                // Controllers whose bit left the mask were unplugged.
                self.pads.retain(|i, _| s.active_mask & (1 << i) != 0);
                // An unplug message carries the gone pad's index with its bit cleared:
                // don't re-create it.
                if s.active_mask.checked_shr(s.index as u32).is_some_and(|m| m & 1 != 0) {
                    let feedback = &self.feedback;
                    let pad = self.pads.entry(s.index).or_insert_with(|| Gamepad::create(s.index, feedback.clone()).map_err(|e| tracing::warn!("virtual gamepad: {e:#}")).ok());
                    if let Some(p) = pad {
                        p.update(&s);
                    }
                }
            }
        }
        unsafe { (self.xlib.XFlush)(d) };
    }
}

/// Windows virtual-key → X11 keysym.
fn vk_to_keysym(vk: u8) -> Option<u32> {
    Some(match vk {
        0x41..=0x5A => vk as u32 + 0x20, // a..z
        0x30..=0x39 => vk as u32,
        0x70..=0x87 => 0xFFBE + (vk - 0x70) as u32, // F1..F24
        0x60..=0x69 => 0xFFB0 + (vk - 0x60) as u32, // KP_0..KP_9
        0x08 => 0xFF08,
        0x09 => 0xFF09,
        0x0D => 0xFF0D,
        0x10 | 0xA0 => 0xFFE1,
        0xA1 => 0xFFE2,
        0x11 | 0xA2 => 0xFFE3,
        0xA3 => 0xFFE4,
        0x12 | 0xA4 => 0xFFE9,
        0xA5 => 0xFFEA,
        0x13 => 0xFF13,
        0x14 => 0xFFE5,
        0x1B => 0xFF1B,
        0x20 => 0x20,
        0x21 => 0xFF55,
        0x22 => 0xFF56,
        0x23 => 0xFF57,
        0x24 => 0xFF50,
        0x25 => 0xFF51,
        0x26 => 0xFF52,
        0x27 => 0xFF53,
        0x28 => 0xFF54,
        0x2C => 0xFF61,
        0x2D => 0xFF63,
        0x2E => 0xFFFF,
        0x5B => 0xFFEB,
        0x5C => 0xFFEC,
        0x5D => 0xFF67,
        0x6A => 0xFFAA,
        0x6B => 0xFFAB,
        0x6D => 0xFFAD,
        0x6E => 0xFFAE,
        0x6F => 0xFFAF,
        0x90 => 0xFF7F,
        0x91 => 0xFF14,
        0xBA => 0x3B,
        0xBB => 0x3D,
        0xBC => 0x2C,
        0xBD => 0x2D,
        0xBE => 0x2E,
        0xBF => 0x2F,
        0xC0 => 0x60,
        0xDB => 0x5B,
        0xDC => 0x5C,
        0xDD => 0x5D,
        0xDE => 0x27,
        _ => return None,
    })
}

// ---- uinput gamepad ----

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const ABS_Z: u16 = 2;
const ABS_RX: u16 = 3;
const ABS_RY: u16 = 4;
const ABS_RZ: u16 = 5;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;
const UI_SET_EVBIT: u64 = 0x4004_5564;
const UI_SET_KEYBIT: u64 = 0x4004_5565;
const UI_SET_ABSBIT: u64 = 0x4004_5567;
const UI_DEV_CREATE: u64 = 0x5501;
const UI_DEV_DESTROY: u64 = 0x5502;
const EV_FF: u16 = 0x15;
const EV_UINPUT: u16 = 0x0101;
const FF_RUMBLE: u16 = 0x50;
const FF_GAIN: u16 = 0x60;
const UI_FF_UPLOAD: u16 = 1;
const UI_FF_ERASE: u16 = 2;
/// Effects a game can have uploaded at once.
const FF_EFFECTS_MAX: u32 = 16;

/// `_IOC(dir, type, nr, size)` (asm-generic layout, used by x86 and arm).
const fn ioc(dir: u64, ty: u8, nr: u8, size: usize) -> u64 {
    (dir << 30) | ((size as u64) << 16) | ((ty as u64) << 8) | nr as u64
}
const IOC_W: u64 = 1;
const IOC_RW: u64 = 3;
const UI_SET_FFBIT: u64 = ioc(IOC_W, b'U', 107, size_of::<c_int>());
const UI_BEGIN_FF_UPLOAD: u64 = ioc(IOC_RW, b'U', 200, size_of::<libc::uinput_ff_upload>());
const UI_END_FF_UPLOAD: u64 = ioc(IOC_W, b'U', 201, size_of::<libc::uinput_ff_upload>());
const UI_BEGIN_FF_ERASE: u64 = ioc(IOC_RW, b'U', 202, size_of::<libc::uinput_ff_erase>());
const UI_END_FF_ERASE: u64 = ioc(IOC_W, b'U', 203, size_of::<libc::uinput_ff_erase>());

/// Moonlight button bit → Linux key code (Xbox 360 layout, as xpad reports it).
const BUTTONS: [(u32, u16); 11] = [
    (0x1000, 0x130), // A → BTN_SOUTH
    (0x2000, 0x131), // B → BTN_EAST
    (0x4000, 0x133), // X → BTN_NORTH
    (0x8000, 0x134), // Y → BTN_WEST
    (0x0100, 0x136), // LB → BTN_TL
    (0x0200, 0x137), // RB → BTN_TR
    (0x0020, 0x13a), // Back → BTN_SELECT
    (0x0010, 0x13b), // Start → BTN_START
    (0x0400, 0x13c), // Home → BTN_MODE
    (0x0040, 0x13d), // LS → BTN_THUMBL
    (0x0080, 0x13e), // RS → BTN_THUMBR
];

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputUserDev {
    name: [u8; 80],
    id: InputId,
    ff_effects_max: u32,
    absmax: [i32; 64],
    absmin: [i32; 64],
    absfuzz: [i32; 64],
    absflat: [i32; 64],
}

unsafe extern "C" {
    fn ioctl(fd: c_int, request: u64, ...) -> c_int;
}

struct Gamepad {
    file: File,
    last: GamepadState,
    /// Dropping this end wakes the rumble thread and ends it.
    wake: Option<UnixStream>,
    rumble: Option<std::thread::JoinHandle<()>>,
}

impl Gamepad {
    fn create(index: u8, feedback: Sender<Feedback>) -> anyhow::Result<Self> {
        // Read access too: force-feedback requests arrive as events on this fd.
        let file = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open("/dev/uinput").map_err(|e| anyhow::anyhow!("/dev/uinput: {e} (add the user to the input group)"))?;
        let fd = file.as_raw_fd();
        let mut dev: UinputUserDev = unsafe { std::mem::zeroed() };
        let name = format!("Moonlight Host Pad {}", index + 1);
        dev.name[..name.len()].copy_from_slice(name.as_bytes());
        dev.id = InputId { bustype: 0x03, vendor: 0x045e, product: 0x028e, version: 0x110 };
        dev.ff_effects_max = FF_EFFECTS_MAX;
        unsafe {
            ioctl(fd, UI_SET_EVBIT, EV_KEY as c_int);
            ioctl(fd, UI_SET_EVBIT, EV_ABS as c_int);
            ioctl(fd, UI_SET_EVBIT, EV_FF as c_int);
            ioctl(fd, UI_SET_FFBIT, FF_RUMBLE as c_int);
            ioctl(fd, UI_SET_FFBIT, FF_GAIN as c_int);
            for (_, code) in BUTTONS {
                ioctl(fd, UI_SET_KEYBIT, code as c_int);
            }
            for (axis, min, max) in [(ABS_X, -32768, 32767), (ABS_Y, -32768, 32767), (ABS_RX, -32768, 32767), (ABS_RY, -32768, 32767), (ABS_Z, 0, 255), (ABS_RZ, 0, 255), (ABS_HAT0X, -1, 1), (ABS_HAT0Y, -1, 1)] {
                ioctl(fd, UI_SET_ABSBIT, axis as c_int);
                dev.absmin[axis as usize] = min;
                dev.absmax[axis as usize] = max;
                if max > 255 {
                    dev.absfuzz[axis as usize] = 16;
                    dev.absflat[axis as usize] = 128;
                }
            }
        }
        let bytes = unsafe { std::slice::from_raw_parts(&dev as *const _ as *const u8, std::mem::size_of::<UinputUserDev>()) };
        (&file).write_all(bytes)?;
        if unsafe { ioctl(fd, UI_DEV_CREATE) } < 0 {
            anyhow::bail!("UI_DEV_CREATE failed: {}", std::io::Error::last_os_error());
        }
        tracing::info!(index, "virtual gamepad created");
        let (wake, woken) = UnixStream::pair()?;
        let rumble = {
            let file = file.try_clone()?;
            std::thread::Builder::new().name("host-uinput-rumble".into()).spawn(move || Rumble::new(index, feedback).run(&file, &woken))?
        };
        Ok(Self { file, last: GamepadState::default(), wake: Some(wake), rumble: Some(rumble) })
    }

    fn emit(&self, buf: &mut Vec<u8>, kind: u16, code: u16, value: i32) {
        buf.extend_from_slice(&[0u8; 16]); // struct timeval (kernel fills it)
        buf.extend_from_slice(&kind.to_ne_bytes());
        buf.extend_from_slice(&code.to_ne_bytes());
        buf.extend_from_slice(&value.to_ne_bytes());
    }

    fn update(&mut self, s: &GamepadState) {
        let mut buf = Vec::with_capacity(24 * 20);
        let changed = s.buttons ^ self.last.buttons;
        for (bit, code) in BUTTONS {
            if changed & bit != 0 {
                self.emit(&mut buf, EV_KEY, code, (s.buttons & bit != 0) as i32);
            }
        }
        let hat = |neg: u32, pos: u32| (s.buttons & pos != 0) as i32 - (s.buttons & neg != 0) as i32;
        let flip = |v: i16| -(v as i32).clamp(-32767, 32767);
        for (axis, value, old) in [
            (ABS_X, s.left_x as i32, self.last.left_x as i32),
            (ABS_Y, flip(s.left_y), flip(self.last.left_y)),
            (ABS_RX, s.right_x as i32, self.last.right_x as i32),
            (ABS_RY, flip(s.right_y), flip(self.last.right_y)),
            (ABS_Z, s.left_trigger as i32, self.last.left_trigger as i32),
            (ABS_RZ, s.right_trigger as i32, self.last.right_trigger as i32),
            (ABS_HAT0X, hat(0x4, 0x8), i32::MIN),
            (ABS_HAT0Y, hat(0x1, 0x2), i32::MIN),
        ] {
            if value != old {
                self.emit(&mut buf, EV_ABS, axis, value);
            }
        }
        self.emit(&mut buf, EV_SYN, 0, 0);
        let _ = (&self.file).write_all(&buf);
        self.last = *s;
    }
}

impl Drop for Gamepad {
    fn drop(&mut self) {
        // Closing our end hangs up the thread's poll at once, so the join doesn't wait.
        drop(self.wake.take());
        if let Some(t) = self.rumble.take() {
            let _ = t.join();
        }
        unsafe { ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY) };
    }
}

/// One uploaded rumble effect.
#[derive(Clone, Copy)]
struct Effect {
    strong: u16,
    weak: u16,
    /// Play time per repetition; 0 = until stopped.
    length: Duration,
    delay: Duration,
}

/// Serves a virtual pad's force-feedback requests: effect uploads and erasures
/// (a handshake with the kernel while the game's ioctl waits), and play / stop.
/// Whenever the combined motor strengths change, the client is told.
struct Rumble {
    index: u8,
    feedback: Sender<Feedback>,
    effects: HashMap<i16, Effect>,
    /// Effects playing: when each starts (after its delay) and stops (`None`: until stopped).
    playing: HashMap<i16, (Instant, Option<Instant>)>,
    gain: u32,
    sent: (u16, u16),
}

impl Rumble {
    fn new(index: u8, feedback: Sender<Feedback>) -> Self {
        Self { index, feedback, effects: HashMap::new(), playing: HashMap::new(), gain: 0xFFFF, sent: (0, 0) }
    }

    fn run(mut self, file: &File, wake: &UnixStream) {
        let fd = file.as_raw_fd();
        let mut ev: libc::input_event = unsafe { std::mem::zeroed() };
        loop {
            // Wake for the next effect to start or run out (at least every 100 ms), or
            // when the pad is dropped (its end of `wake` hangs up).
            let now = Instant::now();
            let next = self.playing.values().flat_map(|&(start, until)| [Some(start).filter(|&s| s > now), until]).flatten();
            let wait = next.map(|t| t.saturating_duration_since(now)).min().unwrap_or(Duration::from_millis(100)).min(Duration::from_millis(100));
            let mut pfds = [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
            // SAFETY: two valid pollfds.
            let ready = unsafe { libc::poll(pfds.as_mut_ptr(), 2, wait.as_millis().max(1) as c_int) };
            if ready > 0 && pfds[1].revents != 0 {
                break;
            }
            if ready > 0 {
                loop {
                    // SAFETY: reads at most one input_event into `ev`.
                    let n = unsafe { libc::read(fd, (&mut ev as *mut libc::input_event).cast(), size_of::<libc::input_event>()) };
                    if n != size_of::<libc::input_event>() as isize {
                        break;
                    }
                    self.handle(fd, &ev);
                }
            }
            self.expire(Instant::now());
            self.report();
        }
        if self.sent != (0, 0) {
            let _ = self.feedback.send(Feedback::Rumble { index: self.index, low: 0, high: 0 });
        }
    }

    fn handle(&mut self, fd: c_int, ev: &libc::input_event) {
        match (ev.type_, ev.code) {
            (EV_UINPUT, UI_FF_UPLOAD) => {
                // SAFETY: zero is valid for these plain C structs; the kernel fills them.
                let mut up: libc::uinput_ff_upload = unsafe { std::mem::zeroed() };
                up.request_id = ev.value as u32;
                if unsafe { ioctl(fd, UI_BEGIN_FF_UPLOAD, &mut up) } < 0 {
                    return tracing::debug!("UI_BEGIN_FF_UPLOAD: {}", std::io::Error::last_os_error());
                }
                up.retval = match rumble_effect(&up.effect) {
                    Some(e) => {
                        self.effects.insert(up.effect.id, e);
                        0
                    }
                    None => -libc::EINVAL,
                };
                unsafe { ioctl(fd, UI_END_FF_UPLOAD, &up) };
            }
            (EV_UINPUT, UI_FF_ERASE) => {
                let mut er: libc::uinput_ff_erase = unsafe { std::mem::zeroed() };
                er.request_id = ev.value as u32;
                if unsafe { ioctl(fd, UI_BEGIN_FF_ERASE, &mut er) } < 0 {
                    return tracing::debug!("UI_BEGIN_FF_ERASE: {}", std::io::Error::last_os_error());
                }
                self.effects.remove(&(er.effect_id as i16));
                self.playing.remove(&(er.effect_id as i16));
                er.retval = 0;
                unsafe { ioctl(fd, UI_END_FF_ERASE, &er) };
            }
            (EV_FF, FF_GAIN) => self.gain = (ev.value as u32).min(0xFFFF),
            (EV_FF, id) => self.play(id as i16, ev.value, Instant::now()),
            _ => {}
        }
    }

    /// `count` repetitions of effect `id` (0 stops it).
    fn play(&mut self, id: i16, count: i32, now: Instant) {
        match self.effects.get(&id) {
            Some(e) if count > 0 => {
                let start = now + e.delay;
                let until = (!e.length.is_zero()).then(|| start + e.length * count as u32);
                self.playing.insert(id, (start, until));
            }
            _ => {
                self.playing.remove(&id);
            }
        }
    }

    fn expire(&mut self, now: Instant) {
        self.playing.retain(|_, (_, until)| until.is_none_or(|t| t > now));
    }

    /// Combined strengths of the effects playing at `now` (past their delay), scaled by the gain.
    fn strengths(&self, now: Instant) -> (u16, u16) {
        let (mut strong, mut weak) = (0u32, 0u32);
        for (id, &(start, _)) in &self.playing {
            if start > now {
                continue;
            }
            if let Some(e) = self.effects.get(id) {
                strong += e.strong as u32;
                weak += e.weak as u32;
            }
        }
        let scale = |v: u32| (v.min(0xFFFF) * self.gain / 0xFFFF) as u16;
        (scale(strong), scale(weak))
    }

    fn report(&mut self) {
        let now = self.strengths(Instant::now());
        if now != self.sent {
            self.sent = now;
            let _ = self.feedback.send(Feedback::Rumble { index: self.index, low: now.0, high: now.1 });
        }
    }
}

/// The strong / weak magnitudes and timing of an `FF_RUMBLE` effect.
fn rumble_effect(e: &libc::ff_effect) -> Option<Effect> {
    if e.type_ != FF_RUMBLE {
        return None;
    }
    // `struct ff_rumble_effect { u16 strong_magnitude; u16 weak_magnitude; }` at the union's start.
    let u = e.u[0].to_ne_bytes();
    Some(Effect {
        strong: u16::from_ne_bytes([u[0], u[1]]),
        weak: u16::from_ne_bytes([u[2], u[3]]),
        length: Duration::from_millis(e.replay.length as u64),
        delay: Duration::from_millis(e.replay.delay as u64),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn effect(strong: u16, weak: u16, length_ms: u64) -> Effect {
        Effect { strong, weak, length: Duration::from_millis(length_ms), delay: Duration::ZERO }
    }

    #[test]
    fn effects_combine_scale_and_expire() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut r = Rumble::new(2, tx);
        r.effects.insert(0, effect(0x8000, 0x1000, 100));
        r.effects.insert(1, effect(0x9000, 0, 0));
        let t0 = Instant::now();
        r.play(0, 1, t0);
        r.report();
        assert_eq!(rx.try_recv(), Ok(Feedback::Rumble { index: 2, low: 0x8000, high: 0x1000 }));
        r.play(1, 1, t0);
        r.report();
        assert_eq!(rx.try_recv(), Ok(Feedback::Rumble { index: 2, low: 0xFFFF, high: 0x1000 }), "saturates");
        r.gain = 0x8000;
        r.report();
        assert_eq!(rx.try_recv(), Ok(Feedback::Rumble { index: 2, low: 0x8000, high: 0x0800 }));
        // Effect 0 runs out after 100 ms; effect 1 (length 0) plays until stopped.
        r.expire(t0 + Duration::from_millis(150));
        r.report();
        assert_eq!(rx.try_recv(), Ok(Feedback::Rumble { index: 2, low: 0x4800, high: 0 }));
        r.play(1, 0, t0);
        r.report();
        assert_eq!(rx.try_recv(), Ok(Feedback::Rumble { index: 2, low: 0, high: 0 }));
        r.report();
        assert!(rx.try_recv().is_err(), "unchanged strengths are not resent");
    }

    /// The request numbers linux/uinput.h gives on 64-bit targets.
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn ioctl_numbers_match_the_kernel_headers() {
        assert_eq!(UI_SET_FFBIT, 0x4004_556b);
        assert_eq!(UI_BEGIN_FF_UPLOAD, 0xc068_55c8);
        assert_eq!(UI_END_FF_UPLOAD, 0x4068_55c9);
        assert_eq!(UI_BEGIN_FF_ERASE, 0xc00c_55ca);
        assert_eq!(UI_END_FF_ERASE, 0x400c_55cb);
    }

    #[test]
    fn repeats_extend_the_effect() {
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut r = Rumble::new(0, tx);
        r.effects.insert(3, Effect { delay: Duration::from_millis(50), ..effect(1, 1, 100) });
        let t0 = Instant::now();
        r.play(3, 3, t0);
        assert_eq!(r.strengths(t0 + Duration::from_millis(40)), (0, 0), "silent during the delay");
        assert_eq!(r.strengths(t0 + Duration::from_millis(60)), (1, 1));
        r.expire(t0 + Duration::from_millis(340));
        assert!(r.playing.contains_key(&3));
        r.expire(t0 + Duration::from_millis(360));
        assert!(r.playing.is_empty());
    }

    /// Plays a rumble effect through the kernel's evdev interface, as a game does,
    /// and checks it reaches the client side. Needs `/dev/uinput` (and root to
    /// make the event node inside a container); skipped otherwise.
    #[test]
    fn game_rumble_reaches_the_client() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let pad = match Gamepad::create(6, tx) {
            Ok(p) => p,
            Err(e) => return eprintln!("skipped: {e:#}"),
        };
        let node = event_node("Moonlight Host Pad 7").expect("event node for the virtual pad");
        let dev = OpenOptions::new().read(true).write(true).open(&node).expect("open event node");
        let fd = dev.as_raw_fd();

        // EVIOCSFF: upload a 150 ms rumble (strong 0x8000, weak 0x4000).
        const EVIOCSFF: u64 = ioc(IOC_W, b'E', 0x80, size_of::<libc::ff_effect>());
        const EVIOCRMFF: u64 = ioc(IOC_W, b'E', 0x81, size_of::<c_int>());
        let mut eff: libc::ff_effect = unsafe { std::mem::zeroed() };
        eff.type_ = FF_RUMBLE;
        eff.id = -1;
        eff.replay.length = 150;
        let mut u = [0u8; 8];
        u[..2].copy_from_slice(&0x8000u16.to_ne_bytes());
        u[2..4].copy_from_slice(&0x4000u16.to_ne_bytes());
        eff.u[0] = u64::from_ne_bytes(u);
        assert!(unsafe { ioctl(fd, EVIOCSFF, &mut eff) } >= 0, "EVIOCSFF: {}", std::io::Error::last_os_error());
        assert!(eff.id >= 0);

        let play = |code: u16, value: i32| {
            let mut ev: libc::input_event = unsafe { std::mem::zeroed() };
            ev.type_ = EV_FF;
            ev.code = code;
            ev.value = value;
            let bytes = unsafe { std::slice::from_raw_parts((&ev as *const libc::input_event).cast::<u8>(), size_of::<libc::input_event>()) };
            (&dev).write_all(bytes).unwrap();
        };
        let wait = || rx.recv_timeout(Duration::from_secs(2)).expect("rumble feedback");
        let started = Instant::now();
        play(eff.id as u16, 1);
        assert_eq!(wait(), Feedback::Rumble { index: 6, low: 0x8000, high: 0x4000 });
        assert_eq!(wait(), Feedback::Rumble { index: 6, low: 0, high: 0 });
        let ran = started.elapsed();
        assert!(ran >= Duration::from_millis(140) && ran < Duration::from_millis(400), "ran {ran:?}");

        // Gain halves the next play; stopping early ends it.
        play(FF_GAIN, 0x8000);
        play(eff.id as u16, 1);
        assert_eq!(wait(), Feedback::Rumble { index: 6, low: 0x4000, high: 0x2000 });
        play(eff.id as u16, 0);
        assert_eq!(wait(), Feedback::Rumble { index: 6, low: 0, high: 0 });

        // Erased effects no longer play.
        assert!(unsafe { ioctl(fd, EVIOCRMFF, eff.id as libc::c_long) } >= 0, "EVIOCRMFF: {}", std::io::Error::last_os_error());
        play(eff.id as u16, 1);
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        drop(dev);
        drop(pad);
    }

    /// `/dev/input/eventN` for the input device named `name`, creating the node
    /// when the container's `/dev` lacks it.
    fn event_node(name: &str) -> Option<std::path::PathBuf> {
        for _ in 0..50 {
            for entry in std::fs::read_dir("/sys/class/input").ok()?.flatten() {
                let file = entry.file_name().to_string_lossy().into_owned();
                if !file.starts_with("event") || std::fs::read_to_string(entry.path().join("device/name")).ok()?.trim() != name {
                    continue;
                }
                let node = std::path::Path::new("/dev/input").join(&file);
                if node.exists() {
                    return Some(node);
                }
                let (major, minor) = std::fs::read_to_string(entry.path().join("dev")).ok()?.trim().split_once(':').map(|(a, b)| (a.parse().ok(), b.parse().ok()))?;
                let tmp = std::env::temp_dir().join(format!("ml-{file}"));
                let path = std::ffi::CString::new(tmp.to_str()?).ok()?;
                let _ = std::fs::remove_file(&tmp);
                // SAFETY: valid C string; creates a character device node.
                if unsafe { libc::mknod(path.as_ptr(), libc::S_IFCHR | 0o600, libc::makedev(major?, minor?)) } == 0 {
                    return Some(tmp);
                }
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }
}

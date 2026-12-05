//! Virtual gamepads on macOS, created with IOKit's `IOHIDUserDevice`.
//!
//! By default each pad presents as an Xbox Wireless Controller over Bluetooth
//! (045E:0B13, the Series X|S pad): the report layout SDL's HIDAPI driver and
//! Apple's GameController framework expect from that controller, so games
//! recognise it, and its rumble output report (ID 3) comes back to us. Rumble is
//! forwarded to the client. `MOONLIGHT_HOST_MAC_PAD=generic` creates the plain
//! HID gamepad instead (no rumble: nothing sends it output reports).
//!
//! macOS only allows this for processes with the
//! `com.apple.developer.hid.virtual.device` entitlement; without it creation
//! fails and the host says so once.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use core_foundation::base::TCFType;
use core_foundation::data::CFData;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};

use super::{Feedback, GamepadState};

/// Xbox Wireless Controller (Bluetooth, firmware 5.x) layout. Input report 1:
/// X/Y and Z/Rz sticks (16-bit, 0..65535), brake / accelerator triggers (10-bit),
/// hat (1..8), 15 buttons, and Record (Share). Output report 3: actuator enable
/// bits, four magnitudes (left trigger, right trigger, left motor, right motor;
/// 0..100), duration, delay and loop count.
const XBOX_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, // Generic Desktop / Game Pad / Application
    0x85, 0x01, // Report ID 1
    0x09, 0x01, 0xA1, 0x00, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x27, 0xFF, 0xFF, 0x00, 0x00, 0x95, 0x02, 0x75, 0x10, 0x81, 0x02, 0xC0, // left stick
    0x09, 0x01, 0xA1, 0x00, 0x09, 0x32, 0x09, 0x35, 0x15, 0x00, 0x27, 0xFF, 0xFF, 0x00, 0x00, 0x95, 0x02, 0x75, 0x10, 0x81, 0x02, 0xC0, // right stick
    0x05, 0x02, 0x09, 0xC5, 0x15, 0x00, 0x26, 0xFF, 0x03, 0x95, 0x01, 0x75, 0x0A, 0x81, 0x02, // brake (LT), 10 bits
    0x15, 0x00, 0x25, 0x00, 0x75, 0x06, 0x95, 0x01, 0x81, 0x03, // padding
    0x09, 0xC4, 0x15, 0x00, 0x26, 0xFF, 0x03, 0x95, 0x01, 0x75, 0x0A, 0x81, 0x02, // accelerator (RT), 10 bits
    0x15, 0x00, 0x25, 0x00, 0x75, 0x06, 0x95, 0x01, 0x81, 0x03, // padding
    0x05, 0x01, 0x09, 0x39, 0x15, 0x01, 0x25, 0x08, 0x35, 0x00, 0x46, 0x3B, 0x01, 0x66, 0x14, 0x00, 0x75, 0x04, 0x95, 0x01, 0x81, 0x42, // hat
    0x75, 0x04, 0x95, 0x01, 0x15, 0x00, 0x25, 0x00, 0x35, 0x00, 0x45, 0x00, 0x65, 0x00, 0x81, 0x03, // padding
    0x05, 0x09, 0x19, 0x01, 0x29, 0x0F, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x0F, 0x81, 0x02, // 15 buttons
    0x15, 0x00, 0x25, 0x00, 0x75, 0x01, 0x95, 0x01, 0x81, 0x03, // padding
    0x05, 0x0C, 0x0A, 0xB2, 0x00, 0x15, 0x00, 0x25, 0x01, 0x95, 0x01, 0x75, 0x01, 0x81, 0x02, // Record (Share)
    0x15, 0x00, 0x25, 0x00, 0x75, 0x07, 0x95, 0x01, 0x81, 0x03, // padding
    0x05, 0x0F, 0x09, 0x21, 0xA1, 0x02, // PID / Set Effect Report / Logical
    0x85, 0x03, // Report ID 3
    0x09, 0x97, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x04, 0x91, 0x02, // DC enable actuators
    0x15, 0x00, 0x25, 0x00, 0x75, 0x04, 0x95, 0x01, 0x91, 0x03, // padding
    0x09, 0x70, 0x15, 0x00, 0x25, 0x64, 0x75, 0x08, 0x95, 0x04, 0x91, 0x02, // magnitudes
    0x09, 0x50, 0x66, 0x01, 0x10, 0x55, 0x0E, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x01, 0x91, 0x02, // duration (10 ms)
    0x09, 0xA7, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x01, 0x91, 0x02, // delay (10 ms)
    0x65, 0x00, 0x55, 0x00, 0x09, 0x7C, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x01, 0x91, 0x02, // loop count
    0xC0, 0xC0,
];

/// Generic gamepad: 16 buttons, hat, X/Y/Rx/Ry (int16), Z/Rz triggers (0..255).
const GENERIC_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, // Generic Desktop / Gamepad / Application
    0x05, 0x09, 0x19, 0x01, 0x29, 0x10, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x10, 0x81, 0x02, // 16 buttons
    0x05, 0x01, 0x09, 0x39, 0x15, 0x00, 0x25, 0x07, 0x35, 0x00, 0x46, 0x3B, 0x01, 0x65, 0x14, 0x75, 0x04, 0x95, 0x01, 0x81, 0x42, // hat
    0x75, 0x04, 0x95, 0x01, 0x81, 0x03, // padding
    0x65, 0x00, 0x09, 0x30, 0x09, 0x31, 0x09, 0x33, 0x09, 0x34, 0x16, 0x00, 0x80, 0x26, 0xFF, 0x7F, 0x75, 0x10, 0x95, 0x04, 0x81, 0x02, // sticks
    0x09, 0x32, 0x09, 0x35, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x02, 0x81, 0x02, // triggers
    0xC0,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Xbox,
    Generic,
}

unsafe extern "C" {
    fn dlopen(path: *const i8, mode: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const i8) -> *mut c_void;
    fn dispatch_queue_create(label: *const i8, attr: *const c_void) -> *mut c_void;
    fn dispatch_sync_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    fn dispatch_release(object: *mut c_void);
    fn CFRelease(cf: *const c_void);
}

type CreateFn = unsafe extern "C" fn(*const c_void, *const c_void, u32) -> *mut c_void;
type HandleReportFn = unsafe extern "C" fn(*mut c_void, u64, *const u8, isize) -> i32;
type SetQueueFn = unsafe extern "C" fn(*mut c_void, *mut c_void);
type DeviceFn = unsafe extern "C" fn(*mut c_void);
/// `IOReturn (*)(void *refcon, IOHIDReportType type, uint32_t reportID, const uint8_t *report, CFIndex length)`.
type SetReportCallback = extern "C" fn(*mut c_void, u32, u32, *const u8, isize) -> i32;
type RegisterSetReportFn = unsafe extern "C" fn(*mut c_void, SetReportCallback, *mut c_void);
type SetCancelHandlerFn = unsafe extern "C" fn(*mut c_void, *const block2::Block<dyn Fn()>);

fn iokit(name: &std::ffi::CStr) -> *mut c_void {
    unsafe {
        let h = dlopen(c"/System/Library/Frameworks/IOKit.framework/IOKit".as_ptr(), 1);
        if h.is_null() { std::ptr::null_mut() } else { dlsym(h, name.as_ptr()) }
    }
}

extern "C" fn noop(_: *mut c_void) {}

/// Output reports from the game (on the device's dispatch queue).
extern "C" fn on_set_report(refcon: *mut c_void, _type: u32, report_id: u32, report: *const u8, len: isize) -> i32 {
    if refcon.is_null() || report.is_null() || len <= 0 {
        return 0;
    }
    let sink = unsafe { &*(refcon as *const Sender<RumbleCmd>) };
    let bytes = unsafe { std::slice::from_raw_parts(report, len as usize) };
    if let Some(cmd) = parse_rumble(report_id, bytes) {
        let _ = sink.send(cmd);
    }
    0 // kIOReturnSuccess
}

pub struct HidGamepad {
    device: *mut c_void,
    handle_report: HandleReportFn,
    kind: Kind,
    queue: *mut c_void,
    /// Callback context: dropped (closing the rumble thread's channel) after the
    /// device is cancelled and its queue drained.
    sink: *mut Sender<RumbleCmd>,
    /// Signalled by the cancel handler, which IOKit runs once no callback can follow.
    cancelled: Option<std::sync::mpsc::Receiver<()>>,
    rumble: Option<std::thread::JoinHandle<()>>,
}

unsafe impl Send for HidGamepad {}

impl HidGamepad {
    pub fn create(index: u8, feedback: Sender<Feedback>) -> anyhow::Result<Self> {
        let kind = if std::env::var("MOONLIGHT_HOST_MAC_PAD").is_ok_and(|v| v == "generic") { Kind::Generic } else { Kind::Xbox };
        let create = iokit(c"IOHIDUserDeviceCreateWithProperties");
        let handle_report = iokit(c"IOHIDUserDeviceHandleReportWithTimeStamp");
        if create.is_null() || handle_report.is_null() {
            anyhow::bail!("IOHIDUserDevice API unavailable");
        }
        let n = |v: i32| CFNumber::from(v).as_CFType();
        let s = |v: &str| CFString::new(v).as_CFType();
        let k = |v: &str| CFString::new(v).as_CFType();
        let props = match kind {
            Kind::Xbox => CFDictionary::from_CFType_pairs(&[
                (k("ReportDescriptor"), CFData::from_buffer(XBOX_DESCRIPTOR).as_CFType()),
                (k("VendorID"), n(0x045E)),
                (k("ProductID"), n(0x0B13)),
                (k("VersionNumber"), n(0x0509)),
                (k("Manufacturer"), s("Microsoft")),
                (k("Product"), s("Xbox Wireless Controller")),
                // SDL picks its Bluetooth protocol from the transport.
                (k("Transport"), s("Bluetooth Low Energy")),
                (k("PrimaryUsagePage"), n(0x01)),
                (k("PrimaryUsage"), n(0x05)),
                (k("SerialNumber"), s(&format!("moonlight-host-{index}"))),
            ]),
            Kind::Generic => CFDictionary::from_CFType_pairs(&[
                (k("ReportDescriptor"), CFData::from_buffer(GENERIC_DESCRIPTOR).as_CFType()),
                (k("VendorID"), n(0x16C0)),
                (k("ProductID"), n(0x27DC)),
                (k("Product"), s(&format!("Moonlight Host Pad {}", index + 1))),
                (k("Transport"), s("Virtual")),
                (k("SerialNumber"), s(&format!("moonlight-host-{index}"))),
            ]),
        };
        let device = unsafe { std::mem::transmute::<*mut c_void, CreateFn>(create)(std::ptr::null(), props.as_concrete_TypeRef() as *const c_void, 0) };
        if device.is_null() {
            anyhow::bail!("macOS refused to create a virtual HID device (needs the com.apple.developer.hid.virtual.device entitlement)");
        }
        let mut me = Self {
            device,
            handle_report: unsafe { std::mem::transmute::<*mut c_void, HandleReportFn>(handle_report) },
            kind,
            queue: std::ptr::null_mut(),
            sink: std::ptr::null_mut(),
            cancelled: None,
            rumble: None,
        };
        // macOS 11+ API: callbacks are registered, then a queue set and the device
        // activated, before reports flow.
        let set_queue = iokit(c"IOHIDUserDeviceSetDispatchQueue");
        let activate = iokit(c"IOHIDUserDeviceActivate");
        let register = iokit(c"IOHIDUserDeviceRegisterSetReportCallback");
        let set_cancel = iokit(c"IOHIDUserDeviceSetCancelHandler");
        if !set_queue.is_null() && !activate.is_null() {
            unsafe {
                // Only with a cancel handler can the callback context be freed safely.
                if kind == Kind::Xbox && !register.is_null() && !set_cancel.is_null() {
                    let (done_tx, done_rx) = std::sync::mpsc::channel();
                    let handler = block2::RcBlock::new(move || {
                        let _ = done_tx.send(());
                    });
                    // IOKit copies the block.
                    std::mem::transmute::<*mut c_void, SetCancelHandlerFn>(set_cancel)(device, &*handler);
                    me.cancelled = Some(done_rx);
                    let (tx, rx) = crossbeam_channel::unbounded();
                    me.sink = Box::into_raw(Box::new(tx));
                    me.rumble = std::thread::Builder::new().name("host-hid-rumble".into()).spawn(move || rumble_loop(&rx, index, &feedback)).ok();
                    std::mem::transmute::<*mut c_void, RegisterSetReportFn>(register)(device, on_set_report, me.sink.cast());
                }
                me.queue = dispatch_queue_create(c"moonlight-host.hid".as_ptr(), std::ptr::null());
                std::mem::transmute::<*mut c_void, SetQueueFn>(set_queue)(device, me.queue);
                std::mem::transmute::<*mut c_void, DeviceFn>(activate)(device);
            }
        }
        tracing::info!(index, ?kind, rumble = me.rumble.is_some(), "virtual HID gamepad created");
        Ok(me)
    }

    pub fn update(&self, s: &GamepadState) {
        let rc = match self.kind {
            Kind::Xbox => {
                let r = xbox_report(s);
                unsafe { (self.handle_report)(self.device, 0, r.as_ptr(), r.len() as isize) }
            }
            Kind::Generic => {
                let r = generic_report(s);
                unsafe { (self.handle_report)(self.device, 0, r.as_ptr(), r.len() as isize) }
            }
        };
        if rc != 0 {
            tracing::debug!("HID report rejected (0x{rc:x})");
        }
    }
}

impl Drop for HidGamepad {
    fn drop(&mut self) {
        unsafe {
            let mut quiet = self.sink.is_null();
            if !self.queue.is_null() {
                // Stop callbacks; the cancel handler runs after the last one.
                let cancel = iokit(c"IOHIDUserDeviceCancel");
                if !cancel.is_null() {
                    std::mem::transmute::<*mut c_void, DeviceFn>(cancel)(self.device);
                    if let Some(rx) = &self.cancelled {
                        quiet = rx.recv_timeout(std::time::Duration::from_secs(1)).is_ok();
                    }
                }
                dispatch_sync_f(self.queue, std::ptr::null_mut(), noop);
            }
            CFRelease(self.device);
            if !self.queue.is_null() {
                dispatch_release(self.queue);
            }
            if !self.sink.is_null() {
                if quiet {
                    drop(Box::from_raw(self.sink));
                } else {
                    // A callback might still run: leak the context rather than free it
                    // under it. The rumble thread then never sees its channel close.
                    tracing::warn!("virtual HID pad didn't confirm cancellation; leaking its callback context");
                    self.rumble = None;
                }
            }
        }
        if let Some(t) = self.rumble.take() {
            let _ = t.join();
        }
    }
}

// ---------------------------------------------------------------- rumble

/// A game's rumble request: motor strengths and how long they run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RumbleCmd {
    low: u16,
    high: u16,
    length: Duration,
}

/// Xbox Bluetooth output report 3: `[enable, lt, rt, left, right, duration, delay,
/// loops]` (with or without the report ID in front). Enable bits: 0x01 right
/// (high-frequency) motor, 0x02 left (low-frequency) motor, 0x04 / 0x08 triggers,
/// which the GameStream protocol has no message for here. Strengths are 0..100;
/// timings in 10 ms units, the pattern repeated `loops` more times.
fn parse_rumble(report_id: u32, report: &[u8]) -> Option<RumbleCmd> {
    let p = match report {
        [3, rest @ ..] if rest.len() == 8 => rest,
        r if r.len() == 8 && report_id == 3 => r,
        _ => return None,
    };
    let scale = |m: u8| (m.min(100) as u32 * 0xFFFF / 100) as u16;
    let low = if p[0] & 0x02 != 0 { scale(p[3]) } else { 0 };
    let high = if p[0] & 0x01 != 0 { scale(p[4]) } else { 0 };
    let length = Duration::from_millis((p[5] as u64 + p[6] as u64) * 10 * (p[7] as u64 + 1));
    Some(RumbleCmd { low, high, length })
}

/// Forward rumble to the client, and stop it when the request runs out.
fn rumble_loop(rx: &Receiver<RumbleCmd>, index: u8, feedback: &Sender<Feedback>) {
    let mut stop_at: Option<Instant> = None;
    loop {
        let next = match stop_at {
            Some(t) => rx.recv_deadline(t),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match next {
            Ok(cmd) => {
                let _ = feedback.send(Feedback::Rumble { index, low: cmd.low, high: cmd.high });
                stop_at = (cmd.low != 0 || cmd.high != 0).then(|| Instant::now() + cmd.length);
            }
            Err(RecvTimeoutError::Timeout) => {
                let _ = feedback.send(Feedback::Rumble { index, low: 0, high: 0 });
                stop_at = None;
            }
            Err(RecvTimeoutError::Disconnected) => {
                if stop_at.is_some() {
                    let _ = feedback.send(Feedback::Rumble { index, low: 0, high: 0 });
                }
                return;
            }
        }
    }
}

// ---------------------------------------------------------------- input reports

/// D-pad bits (up, down, left, right) → hat direction 0..7 clockwise from up.
fn hat(buttons: u32) -> Option<u8> {
    let (up, down, left, right) = (buttons & 1 != 0, buttons & 2 != 0, buttons & 4 != 0, buttons & 8 != 0);
    Some(match (up, right, down, left) {
        (true, false, false, false) => 0,
        (true, true, false, false) => 1,
        (false, true, false, false) => 2,
        (false, true, true, false) => 3,
        (false, false, true, false) => 4,
        (false, false, true, true) => 5,
        (false, false, false, true) => 6,
        (true, false, false, true) => 7,
        _ => return None,
    })
}

/// HID Y axes grow downwards; Moonlight's grow upwards.
fn flip(v: i16) -> i16 {
    (-(v as i32)).clamp(-32768, 32767) as i16
}

/// Moonlight state → Xbox Bluetooth input report 1 (17 bytes with the ID).
fn xbox_report(s: &GamepadState) -> [u8; 17] {
    use moonlight_stream::input::buttons as b;
    let mut r = [0u8; 17];
    r[0] = 0x01;
    let stick = |v: i16| (v as i32 + 0x8000) as u16;
    for (i, v) in [s.left_x, flip(s.left_y), s.right_x, flip(s.right_y)].into_iter().enumerate() {
        r[1 + i * 2..3 + i * 2].copy_from_slice(&stick(v).to_le_bytes());
    }
    let trigger = |t: u8| ((t as u32 * 1023 / 255) as u16).to_le_bytes();
    r[9..11].copy_from_slice(&trigger(s.left_trigger));
    r[11..13].copy_from_slice(&trigger(s.right_trigger));
    r[13] = hat(s.buttons).map_or(0, |h| h + 1);
    let bits = |pairs: &[(u32, u8)]| pairs.iter().filter(|(m, _)| s.buttons & m != 0).fold(0u8, |acc, (_, bit)| acc | bit);
    r[14] = bits(&[(b::A, 0x01), (b::B, 0x02), (b::X, 0x08), (b::Y, 0x10), (b::LB, 0x40), (b::RB, 0x80)]);
    r[15] = bits(&[(b::BACK, 0x04), (b::START, 0x08), (b::HOME, 0x10), (b::LS_CLK, 0x20), (b::RS_CLK, 0x40)]);
    r[16] = bits(&[(b::MISC, 0x01)]);
    r
}

/// Moonlight state → the 13-byte generic report described by [`GENERIC_DESCRIPTOR`].
fn generic_report(s: &GamepadState) -> [u8; 13] {
    // Button order: A B X Y LB RB Back Start LS RS Home, then paddles/touchpad/misc.
    const ORDER: [u32; 16] = [0x1000, 0x2000, 0x4000, 0x8000, 0x0100, 0x0200, 0x0020, 0x0010, 0x0040, 0x0080, 0x0400, 0x01_0000, 0x02_0000, 0x04_0000, 0x08_0000, 0x10_0000];
    let mut buttons = 0u16;
    for (i, bit) in ORDER.iter().enumerate() {
        if s.buttons & bit != 0 {
            buttons |= 1 << i;
        }
    }
    let mut r = [0u8; 13];
    r[..2].copy_from_slice(&buttons.to_le_bytes());
    r[2] = hat(s.buttons).unwrap_or(8); // 8 = null
    for (i, v) in [s.left_x, flip(s.left_y), s.right_x, flip(s.right_y)].into_iter().enumerate() {
        r[3 + i * 2..5 + i * 2].copy_from_slice(&v.to_le_bytes());
    }
    r[11] = s.left_trigger;
    r[12] = s.right_trigger;
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use moonlight_stream::input::buttons as b;

    /// Bits per report ID for input (0x80) and output (0x90) main items.
    fn report_bits(desc: &[u8]) -> std::collections::BTreeMap<(u8, u8), u32> {
        let (mut size, mut count, mut id) = (0u32, 0u32, 0u8);
        let mut out = std::collections::BTreeMap::new();
        let mut i = 0;
        while i < desc.len() {
            let prefix = desc[i];
            let len = [0, 1, 2, 4][(prefix & 3) as usize];
            let mut v = 0u32;
            for (k, byte) in desc[i + 1..i + 1 + len].iter().enumerate() {
                v |= (*byte as u32) << (8 * k);
            }
            match prefix & 0xFC {
                0x74 => size = v,
                0x94 => count = v,
                0x84 => id = v as u8,
                tag @ (0x80 | 0x90) => *out.entry((id, tag)).or_insert(0) += size * count,
                _ => {}
            }
            i += 1 + len;
        }
        out
    }

    #[test]
    fn xbox_descriptor_matches_the_reports() {
        let bits = report_bits(XBOX_DESCRIPTOR);
        assert_eq!(bits.get(&(1, 0x80)), Some(&(16 * 8)), "input report 1 is 16 bytes after the ID");
        assert_eq!(bits.get(&(3, 0x90)), Some(&(8 * 8)), "output report 3 is 8 bytes after the ID");
        assert_eq!(report_bits(GENERIC_DESCRIPTOR).get(&(0, 0x80)), Some(&(13 * 8)));
        // Collections balance.
        let opens = XBOX_DESCRIPTOR.windows(2).filter(|w| w[0] == 0xA1).count();
        assert_eq!(opens, XBOX_DESCRIPTOR.iter().filter(|&&b| b == 0xC0).count());
    }

    #[test]
    fn builds_xbox_reports_as_sdl_reads_them() {
        let s = GamepadState {
            buttons: b::A | b::Y | b::RB | b::START | b::HOME | b::RS_CLK | b::MISC | 0x1 | 0x8,
            left_x: -32768,
            left_y: 32767,
            right_x: 0,
            right_y: -100,
            left_trigger: 255,
            right_trigger: 0,
            ..Default::default()
        };
        let r = xbox_report(&s);
        let u16le = |i: usize| u16::from_le_bytes([r[i], r[i + 1]]);
        assert_eq!(r[0], 1);
        // SDL: axis = raw - 0x8000, Y down.
        assert_eq!(u16le(1) as i32 - 0x8000, -32768);
        assert_eq!(u16le(3) as i32 - 0x8000, -32767, "stick up is negative Y");
        assert_eq!(u16le(5) as i32 - 0x8000, 0);
        assert_eq!(u16le(7) as i32 - 0x8000, 100);
        assert_eq!((u16le(9), u16le(11)), (1023, 0));
        assert_eq!(r[13], 2, "up-right");
        assert_eq!(r[14], 0x01 | 0x10 | 0x80);
        assert_eq!(r[15], 0x08 | 0x10 | 0x40);
        assert_eq!(r[16], 0x01);
        assert_eq!(xbox_report(&GamepadState::default())[13], 0, "centred hat");
    }

    #[test]
    fn builds_generic_reports() {
        let s = GamepadState { buttons: 0x1000 | 0x1 | 0x8, left_y: 32767, right_trigger: 200, ..Default::default() };
        let r = generic_report(&s);
        assert_eq!(u16::from_le_bytes([r[0], r[1]]), 1); // A
        assert_eq!(r[2], 1); // up-right
        assert_eq!(i16::from_le_bytes([r[5], r[6]]), -32767);
        assert_eq!(r[12], 200);
    }

    #[test]
    fn parses_sdl_and_gamecontroller_rumble() {
        // SDL's packet: both motors, 2.55 s, repeated 235 more times.
        let sdl = [0x03, 0x0F, 0, 0, 100, 50, 0xFF, 0x00, 0xEB];
        let c = parse_rumble(3, &sdl).unwrap();
        assert_eq!((c.low, c.high), (0xFFFF, 0x7FFF));
        assert_eq!(c.length, Duration::from_millis(2550 * 236));
        // Without the ID, a 100 ms pulse on the left motor only.
        let c = parse_rumble(3, &[0x02, 0, 0, 40, 90, 10, 0, 0]).unwrap();
        assert_eq!((c.low, c.high, c.length), (0x6666, 0, Duration::from_millis(100)));
        assert_eq!(parse_rumble(1, &[0; 8]), None, "not the rumble report");
        assert_eq!(parse_rumble(3, &[0x03, 0x0F]), None);
    }

    #[test]
    fn rumble_stops_when_the_request_runs_out() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let (fb_tx, fb_rx) = crossbeam_channel::unbounded();
        let t = std::thread::spawn(move || rumble_loop(&rx, 1, &fb_tx));
        tx.send(RumbleCmd { low: 1000, high: 0, length: Duration::from_millis(30) }).unwrap();
        assert_eq!(fb_rx.recv_timeout(Duration::from_secs(1)), Ok(Feedback::Rumble { index: 1, low: 1000, high: 0 }));
        let started = Instant::now();
        assert_eq!(fb_rx.recv_timeout(Duration::from_secs(1)), Ok(Feedback::Rumble { index: 1, low: 0, high: 0 }));
        assert!(started.elapsed() >= Duration::from_millis(20));
        // A long request is cut short when the pad goes away.
        tx.send(RumbleCmd { low: 5, high: 5, length: Duration::from_secs(60) }).unwrap();
        assert_eq!(fb_rx.recv_timeout(Duration::from_secs(1)), Ok(Feedback::Rumble { index: 1, low: 5, high: 5 }));
        drop(tx);
        assert_eq!(fb_rx.recv_timeout(Duration::from_secs(1)), Ok(Feedback::Rumble { index: 1, low: 0, high: 0 }));
        t.join().unwrap();
    }

    #[test]
    #[ignore = "creates a virtual HID device on this Mac"]
    fn create_virtual_pad() {
        let (tx, _rx) = crossbeam_channel::unbounded();
        match HidGamepad::create(0, tx) {
            Ok(p) => p.update(&GamepadState::default()),
            Err(e) => eprintln!("{e:#}"),
        }
    }
}

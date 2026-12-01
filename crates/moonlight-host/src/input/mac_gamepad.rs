//! Virtual gamepads on macOS: a generic HID gamepad created with IOKit's
//! `IOHIDUserDevice`. Games using SDL / IOHIDManager see it like a USB pad.
//!
//! macOS only allows this for processes with the
//! `com.apple.developer.hid.virtual.device` entitlement; without it creation
//! fails and the host says so once.

use std::ffi::c_void;

use core_foundation::base::TCFType;
use core_foundation::data::CFData;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;

use super::GamepadState;

/// Gamepad: 16 buttons, hat, X/Y/Rx/Ry (int16), Z/Rz triggers (0..255).
const DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, // Generic Desktop / Gamepad / Application
    0x05, 0x09, 0x19, 0x01, 0x29, 0x10, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x10, 0x81, 0x02, // 16 buttons
    0x05, 0x01, 0x09, 0x39, 0x15, 0x00, 0x25, 0x07, 0x35, 0x00, 0x46, 0x3B, 0x01, 0x65, 0x14, 0x75, 0x04, 0x95, 0x01, 0x81, 0x42, // hat
    0x75, 0x04, 0x95, 0x01, 0x81, 0x03, // padding
    0x65, 0x00, 0x09, 0x30, 0x09, 0x31, 0x09, 0x33, 0x09, 0x34, 0x16, 0x00, 0x80, 0x26, 0xFF, 0x7F, 0x75, 0x10, 0x95, 0x04, 0x81, 0x02, // sticks
    0x09, 0x32, 0x09, 0x35, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x02, 0x81, 0x02, // triggers
    0xC0,
];

unsafe extern "C" {
    fn dlopen(path: *const i8, mode: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const i8) -> *mut c_void;
    fn dispatch_queue_create(label: *const i8, attr: *const c_void) -> *mut c_void;
    fn CFRelease(cf: *const c_void);
}

type CreateFn = unsafe extern "C" fn(*const c_void, *const c_void, u32) -> *mut c_void;
type HandleReportFn = unsafe extern "C" fn(*mut c_void, u64, *const u8, isize) -> i32;
type SetQueueFn = unsafe extern "C" fn(*mut c_void, *mut c_void);
type ActivateFn = unsafe extern "C" fn(*mut c_void);

fn iokit(name: &std::ffi::CStr) -> *mut c_void {
    unsafe {
        let h = dlopen(c"/System/Library/Frameworks/IOKit.framework/IOKit".as_ptr(), 1);
        if h.is_null() { std::ptr::null_mut() } else { dlsym(h, name.as_ptr()) }
    }
}

pub struct HidGamepad {
    device: *mut c_void,
    handle_report: HandleReportFn,
}

unsafe impl Send for HidGamepad {}

impl HidGamepad {
    pub fn create(index: u8) -> anyhow::Result<Self> {
        let create = iokit(c"IOHIDUserDeviceCreateWithProperties");
        let handle_report = iokit(c"IOHIDUserDeviceHandleReportWithTimeStamp");
        if create.is_null() || handle_report.is_null() {
            anyhow::bail!("IOHIDUserDevice API unavailable");
        }
        let props = CFDictionary::from_CFType_pairs(&[
            (CFString::new("ReportDescriptor").as_CFType(), CFData::from_buffer(DESCRIPTOR).as_CFType()),
            (CFString::new("VendorID").as_CFType(), CFNumber::from(0x16C0i32).as_CFType()),
            (CFString::new("ProductID").as_CFType(), CFNumber::from(0x27DCi32).as_CFType()),
            (CFString::new("Product").as_CFType(), CFString::new(&format!("Moonlight Host Pad {}", index + 1)).as_CFType()),
            (CFString::new("Transport").as_CFType(), CFString::new("Virtual").as_CFType()),
            (CFString::new("SerialNumber").as_CFType(), CFString::new(&format!("moonlight-host-{index}")).as_CFType()),
        ]);
        let device = unsafe { std::mem::transmute::<*mut c_void, CreateFn>(create)(std::ptr::null(), props.as_concrete_TypeRef() as *const c_void, 0) };
        if device.is_null() {
            anyhow::bail!("macOS refused to create a virtual HID device (needs the com.apple.developer.hid.virtual.device entitlement)");
        }
        // macOS 11+ API: a queue and activation are required before reports flow.
        let set_queue = iokit(c"IOHIDUserDeviceSetDispatchQueue");
        let activate = iokit(c"IOHIDUserDeviceActivate");
        if !set_queue.is_null() && !activate.is_null() {
            unsafe {
                let q = dispatch_queue_create(c"moonlight-host.hid".as_ptr(), std::ptr::null());
                std::mem::transmute::<*mut c_void, SetQueueFn>(set_queue)(device, q);
                std::mem::transmute::<*mut c_void, ActivateFn>(activate)(device);
            }
        }
        tracing::info!(index, "virtual HID gamepad created");
        Ok(Self { device, handle_report: unsafe { std::mem::transmute::<*mut c_void, HandleReportFn>(handle_report) } })
    }

    pub fn update(&self, s: &GamepadState) {
        let r = report(s);
        let rc = unsafe { (self.handle_report)(self.device, 0, r.as_ptr(), r.len() as isize) };
        if rc != 0 {
            tracing::debug!("HID report rejected (0x{rc:x})");
        }
    }
}

impl Drop for HidGamepad {
    fn drop(&mut self) {
        unsafe { CFRelease(self.device) };
    }
}

/// Moonlight state → the 13-byte input report described by [`DESCRIPTOR`].
fn report(s: &GamepadState) -> [u8; 13] {
    // Button order: A B X Y LB RB Back Start LS RS Home, then paddles/touchpad/misc.
    const ORDER: [u32; 16] = [0x1000, 0x2000, 0x4000, 0x8000, 0x0100, 0x0200, 0x0020, 0x0010, 0x0040, 0x0080, 0x0400, 0x01_0000, 0x02_0000, 0x04_0000, 0x08_0000, 0x10_0000];
    let mut buttons = 0u16;
    for (i, bit) in ORDER.iter().enumerate() {
        if s.buttons & bit != 0 {
            buttons |= 1 << i;
        }
    }
    let (up, down, left, right) = (s.buttons & 1 != 0, s.buttons & 2 != 0, s.buttons & 4 != 0, s.buttons & 8 != 0);
    let hat: u8 = match (up, right, down, left) {
        (true, false, false, false) => 0,
        (true, true, false, false) => 1,
        (false, true, false, false) => 2,
        (false, true, true, false) => 3,
        (false, false, true, false) => 4,
        (false, false, true, true) => 5,
        (false, false, false, true) => 6,
        (true, false, false, true) => 7,
        _ => 8, // null
    };
    let mut r = [0u8; 13];
    r[..2].copy_from_slice(&buttons.to_le_bytes());
    r[2] = hat;
    // HID Y axes grow downwards; Moonlight's grow upwards.
    let flip = |v: i16| (-(v as i32)).clamp(-32768, 32767) as i16;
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

    #[test]
    fn builds_reports() {
        let s = GamepadState { buttons: 0x1000 | 0x1 | 0x8, left_y: 32767, right_trigger: 200, ..Default::default() };
        let r = report(&s);
        assert_eq!(u16::from_le_bytes([r[0], r[1]]), 1); // A
        assert_eq!(r[2], 1); // up-right
        assert_eq!(i16::from_le_bytes([r[5], r[6]]), -32767);
        assert_eq!(r[12], 200);
    }

    #[test]
    #[ignore = "creates a virtual HID device on this Mac"]
    fn create_virtual_pad() {
        match HidGamepad::create(0) {
            Ok(p) => p.update(&GamepadState::default()),
            Err(e) => eprintln!("{e:#}"),
        }
    }
}

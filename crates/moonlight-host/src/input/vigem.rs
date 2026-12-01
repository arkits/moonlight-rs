//! Virtual Xbox 360 controllers on Windows through the ViGEmBus driver
//! (<https://github.com/nefarius/ViGEmBus>), spoken to directly over its
//! device-interface IOCTLs — the same protocol ViGEmClient uses.
//!
//! Rumble requests from games come back through a pending notification IOCTL
//! per pad and are forwarded to the Moonlight client.

#![allow(clippy::upper_case_acronyms)]

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossbeam_channel::Sender;

use super::{Feedback, GamepadState};

type HANDLE = *mut c_void;
type BOOL = i32;

#[repr(C)]
struct GUID {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

/// `GUID_DEVINTERFACE_BUSENUM_VIGEM` {96E42B22-F5E9-42F8-B043-ED0F932F014F}
const VIGEM_INTERFACE: GUID = GUID { data1: 0x96E4_2B22, data2: 0xF5E9, data3: 0x42F8, data4: [0xB0, 0x43, 0xED, 0x0F, 0x93, 0x2F, 0x01, 0x4F] };

#[repr(C)]
struct SpDeviceInterfaceData {
    size: u32,
    class: GUID,
    flags: u32,
    reserved: usize,
}

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: HANDLE,
}

#[link(name = "setupapi")]
unsafe extern "system" {
    fn SetupDiGetClassDevsW(class: *const GUID, enumerator: *const u16, parent: HANDLE, flags: u32) -> HANDLE;
    fn SetupDiEnumDeviceInterfaces(set: HANDLE, info: *mut c_void, class: *const GUID, index: u32, data: *mut SpDeviceInterfaceData) -> BOOL;
    fn SetupDiGetDeviceInterfaceDetailW(set: HANDLE, data: *mut SpDeviceInterfaceData, detail: *mut c_void, size: u32, required: *mut u32, info: *mut c_void) -> BOOL;
    fn SetupDiDestroyDeviceInfoList(set: HANDLE) -> BOOL;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, security: *mut c_void, disposition: u32, flags: u32, template: HANDLE) -> HANDLE;
    fn DeviceIoControl(h: HANDLE, code: u32, inbuf: *const c_void, inlen: u32, outbuf: *mut c_void, outlen: u32, returned: *mut u32, ov: *mut Overlapped) -> BOOL;
    fn GetOverlappedResult(h: HANDLE, ov: *mut Overlapped, transferred: *mut u32, wait: BOOL) -> BOOL;
    fn CreateEventW(security: *mut c_void, manual: BOOL, initial: BOOL, name: *const u16) -> HANDLE;
    fn WaitForSingleObject(h: HANDLE, ms: u32) -> u32;
    fn CancelIoEx(h: HANDLE, ov: *mut Overlapped) -> BOOL;
    fn CloseHandle(h: HANDLE) -> BOOL;
    fn GetLastError() -> u32;
}

const INVALID_HANDLE: HANDLE = -1isize as HANDLE;
const DIGCF_PRESENT: u32 = 0x2;
const DIGCF_DEVICEINTERFACE: u32 = 0x10;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const OPEN_EXISTING: u32 = 3;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
const ERROR_IO_PENDING: u32 = 997;
const WAIT_OBJECT_0: u32 = 0;

// CTL_CODE(FILE_DEVICE_BUS_EXTENDER = 0x2A, function, METHOD_BUFFERED, access)
const fn ctl(function: u32, access: u32) -> u32 {
    (0x2A << 16) | (access << 14) | (function << 2)
}
const FILE_READ_DATA: u32 = 1;
const FILE_WRITE_DATA: u32 = 2;
const IOCTL_PLUGIN_TARGET: u32 = ctl(0x801, FILE_WRITE_DATA);
const IOCTL_UNPLUG_TARGET: u32 = ctl(0x802, FILE_WRITE_DATA);
const IOCTL_CHECK_VERSION: u32 = ctl(0x803, FILE_WRITE_DATA);
const IOCTL_WAIT_DEVICE_READY: u32 = ctl(0x804, FILE_WRITE_DATA);
const IOCTL_XUSB_REQUEST_NOTIFICATION: u32 = ctl(0xA01, FILE_READ_DATA | FILE_WRITE_DATA);
const IOCTL_XUSB_SUBMIT_REPORT: u32 = ctl(0xA02, FILE_WRITE_DATA);
const VIGEM_COMMON_VERSION: u32 = 0x0001;
const TARGET_XBOX360_WIRED: u32 = 0;

#[repr(C)]
struct CheckVersion {
    size: u32,
    version: u32,
}
#[repr(C)]
struct PluginTarget {
    size: u32,
    serial: u32,
    target_type: u32,
    vendor_id: u16,
    product_id: u16,
}
#[repr(C)]
struct SerialOnly {
    size: u32,
    serial: u32,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct XusbReport {
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    lx: i16,
    ly: i16,
    rx: i16,
    ry: i16,
}
#[repr(C)]
struct XusbSubmitReport {
    size: u32,
    serial: u32,
    report: XusbReport,
}
#[repr(C)]
#[derive(Default)]
struct XusbNotification {
    size: u32,
    serial: u32,
    large_motor: u8,
    small_motor: u8,
    led: u8,
}

/// An open handle to the ViGEmBus driver.
pub struct Bus {
    handle: HANDLE,
}

unsafe impl Send for Bus {}
unsafe impl Sync for Bus {}

impl Bus {
    pub fn open() -> anyhow::Result<Arc<Self>> {
        unsafe {
            let set = SetupDiGetClassDevsW(&VIGEM_INTERFACE, std::ptr::null(), std::ptr::null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
            if set == INVALID_HANDLE {
                anyhow::bail!("SetupDiGetClassDevs failed");
            }
            let mut iface = SpDeviceInterfaceData { size: std::mem::size_of::<SpDeviceInterfaceData>() as u32, class: VIGEM_INTERFACE, flags: 0, reserved: 0 };
            let mut result = Err(anyhow::anyhow!("ViGEmBus driver not installed (https://github.com/nefarius/ViGEmBus/releases)"));
            let mut index = 0;
            while SetupDiEnumDeviceInterfaces(set, std::ptr::null_mut(), &VIGEM_INTERFACE, index, &mut iface) != 0 {
                index += 1;
                let mut required = 0u32;
                SetupDiGetDeviceInterfaceDetailW(set, &mut iface, std::ptr::null_mut(), 0, &mut required, std::ptr::null_mut());
                // SP_DEVICE_INTERFACE_DETAIL_DATA_W: DWORD cbSize, then the path (WCHAR[]).
                let mut detail = vec![0u8; required as usize + 8];
                let cb_size: u32 = if cfg!(target_pointer_width = "64") { 8 } else { 6 };
                detail[..4].copy_from_slice(&cb_size.to_ne_bytes());
                if SetupDiGetDeviceInterfaceDetailW(set, &mut iface, detail.as_mut_ptr() as *mut c_void, required, &mut required, std::ptr::null_mut()) == 0 {
                    continue;
                }
                let path = detail.as_ptr().add(4) as *const u16;
                let handle = CreateFileW(
                    path,
                    GENERIC_READ | GENERIC_WRITE,
                    1 | 2, // FILE_SHARE_READ | FILE_SHARE_WRITE
                    std::ptr::null_mut(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL | FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH | FILE_FLAG_OVERLAPPED,
                    std::ptr::null_mut(),
                );
                if handle == INVALID_HANDLE {
                    continue;
                }
                let bus = Bus { handle };
                let mut v = CheckVersion { size: 8, version: VIGEM_COMMON_VERSION };
                if bus.ioctl(IOCTL_CHECK_VERSION, &mut v as *mut _ as *mut c_void, 8, 0).is_ok() {
                    result = Ok(Arc::new(bus));
                    break;
                }
                result = Err(anyhow::anyhow!("ViGEmBus version mismatch"));
            }
            SetupDiDestroyDeviceInfoList(set);
            result
        }
    }

    /// Synchronous IOCTL on the overlapped handle; `buf` is both input and output.
    fn ioctl(&self, code: u32, buf: *mut c_void, in_len: u32, out_len: u32) -> anyhow::Result<u32> {
        unsafe {
            let event = CreateEventW(std::ptr::null_mut(), 0, 0, std::ptr::null());
            let mut ov = Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event };
            let mut transferred = 0u32;
            let ok = DeviceIoControl(self.handle, code, buf, in_len, buf, out_len, &mut transferred, &mut ov);
            let r = if ok != 0 || GetLastError() == ERROR_IO_PENDING {
                if GetOverlappedResult(self.handle, &mut ov, &mut transferred, 1) != 0 { Ok(transferred) } else { Err(anyhow::anyhow!("IOCTL 0x{code:x} failed ({})", GetLastError())) }
            } else {
                Err(anyhow::anyhow!("IOCTL 0x{code:x} failed ({})", GetLastError()))
            };
            CloseHandle(event);
            r
        }
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.handle) };
    }
}

/// One plugged-in virtual Xbox 360 controller.
pub struct Pad {
    bus: Arc<Bus>,
    serial: u32,
    stop: Arc<AtomicBool>,
    notifier: Option<std::thread::JoinHandle<()>>,
}

impl Pad {
    pub fn plug(bus: Arc<Bus>, index: u8, feedback: Sender<Feedback>) -> anyhow::Result<Self> {
        // The bus assigns targets by serial number; take the first free one.
        let mut serial = 1;
        loop {
            let mut p = PluginTarget { size: 16, serial, target_type: TARGET_XBOX360_WIRED, vendor_id: 0x045E, product_id: 0x028E };
            if bus.ioctl(IOCTL_PLUGIN_TARGET, &mut p as *mut _ as *mut c_void, 16, 0).is_ok() {
                break;
            }
            serial += 1;
            if serial > 16 {
                anyhow::bail!("ViGEmBus refused to plug in a controller");
            }
        }
        let mut ready = SerialOnly { size: 8, serial };
        let _ = bus.ioctl(IOCTL_WAIT_DEVICE_READY, &mut ready as *mut _ as *mut c_void, 8, 0);
        let stop = Arc::new(AtomicBool::new(false));
        let notifier = {
            let (bus, stop) = (bus.clone(), stop.clone());
            std::thread::Builder::new().name("host-vigem-rumble".into()).spawn(move || rumble_loop(&bus, serial, index, &stop, &feedback)).ok()
        };
        tracing::info!(index, serial, "virtual Xbox 360 controller plugged in (ViGEmBus)");
        Ok(Self { bus, serial, stop, notifier })
    }

    pub fn update(&self, s: &GamepadState) {
        // Moonlight's low 16 button bits are XUSB's wButtons layout.
        let report = XusbReport {
            buttons: s.buttons as u16,
            left_trigger: s.left_trigger,
            right_trigger: s.right_trigger,
            lx: s.left_x,
            ly: s.left_y,
            rx: s.right_x,
            ry: s.right_y,
        };
        let mut r = XusbSubmitReport { size: std::mem::size_of::<XusbSubmitReport>() as u32, serial: self.serial, report };
        if let Err(e) = self.bus.ioctl(IOCTL_XUSB_SUBMIT_REPORT, &mut r as *mut _ as *mut c_void, r.size, 0) {
            tracing::debug!("gamepad report: {e:#}");
        }
    }
}

impl Drop for Pad {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let mut u = SerialOnly { size: 8, serial: self.serial };
        let _ = self.bus.ioctl(IOCTL_UNPLUG_TARGET, &mut u as *mut _ as *mut c_void, 8, 0);
        if let Some(t) = self.notifier.take() {
            let _ = t.join();
        }
    }
}

/// Keep one notification request pending; each completion carries new motor values.
fn rumble_loop(bus: &Bus, serial: u32, index: u8, stop: &AtomicBool, feedback: &Sender<Feedback>) {
    unsafe {
        let event = CreateEventW(std::ptr::null_mut(), 0, 0, std::ptr::null());
        let mut last = (0u8, 0u8);
        while !stop.load(Ordering::Relaxed) {
            let mut n = XusbNotification { size: std::mem::size_of::<XusbNotification>() as u32, serial, ..Default::default() };
            let mut ov = Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event };
            let mut transferred = 0u32;
            let ok = DeviceIoControl(bus.handle, IOCTL_XUSB_REQUEST_NOTIFICATION, &mut n as *mut _ as *mut c_void, n.size, &mut n as *mut _ as *mut c_void, n.size, &mut transferred, &mut ov);
            if ok == 0 && GetLastError() != ERROR_IO_PENDING {
                break;
            }
            loop {
                if WaitForSingleObject(event, 100) == WAIT_OBJECT_0 {
                    break;
                }
                if stop.load(Ordering::Relaxed) {
                    CancelIoEx(bus.handle, &mut ov);
                    GetOverlappedResult(bus.handle, &mut ov, &mut transferred, 1);
                    CloseHandle(event);
                    return;
                }
            }
            if GetOverlappedResult(bus.handle, &mut ov, &mut transferred, 1) == 0 {
                break;
            }
            if (n.large_motor, n.small_motor) != last {
                last = (n.large_motor, n.small_motor);
                let _ = feedback.send(Feedback::Rumble { index, low: n.large_motor as u16 * 257, high: n.small_motor as u16 * 257 });
            }
        }
        CloseHandle(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_codes_match_vigem() {
        assert_eq!(IOCTL_PLUGIN_TARGET, 0x2AA004);
        assert_eq!(IOCTL_XUSB_SUBMIT_REPORT, 0x2AA808);
        assert_eq!(IOCTL_XUSB_REQUEST_NOTIFICATION, 0x2AE804);
        assert_eq!(std::mem::size_of::<XusbSubmitReport>(), 20);
        assert_eq!(std::mem::size_of::<XusbNotification>(), 12);
    }
}

//! Connected displays, so each can be offered as its own "Desktop" app.
//!
//! The id is what the capture backend selects by: the CGDirectDisplayID on
//! macOS (ScreenCaptureKit), the DXGI output index on Windows (`ddagrab`).

#[derive(Debug, Clone)]
pub struct Display {
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub main: bool,
}

#[cfg(target_os = "macos")]
pub fn list() -> Vec<Display> {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayPixelsWide(d: u32) -> usize;
        fn CGDisplayPixelsHigh(d: u32) -> usize;
    }
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    if unsafe { CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut n) } != 0 {
        return Vec::new();
    }
    let main = unsafe { CGMainDisplayID() };
    let mut out: Vec<Display> = ids[..n as usize]
        .iter()
        .map(|&d| Display { id: d.to_string(), width: unsafe { CGDisplayPixelsWide(d) } as u32, height: unsafe { CGDisplayPixelsHigh(d) } as u32, main: d == main })
        .collect();
    out.sort_by_key(|d| !d.main);
    out
}

#[cfg(target_os = "windows")]
pub fn list() -> Vec<Display> {
    use std::ffi::c_void;
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct MonitorInfo {
        size: u32,
        monitor: Rect,
        work: Rect,
        flags: u32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumDisplayMonitors(hdc: *mut c_void, clip: *const Rect, cb: extern "system" fn(*mut c_void, *mut c_void, *mut Rect, isize) -> i32, data: isize) -> i32;
        fn GetMonitorInfoW(monitor: *mut c_void, info: *mut MonitorInfo) -> i32;
    }
    extern "system" fn cb(monitor: *mut c_void, _: *mut c_void, _: *mut Rect, data: isize) -> i32 {
        let out = unsafe { &mut *(data as *mut Vec<Display>) };
        let mut info = MonitorInfo { size: std::mem::size_of::<MonitorInfo>() as u32, monitor: Rect { left: 0, top: 0, right: 0, bottom: 0 }, work: Rect { left: 0, top: 0, right: 0, bottom: 0 }, flags: 0 };
        if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
            let m = &info.monitor;
            // DXGI enumerates outputs in the same order on single-GPU systems.
            out.push(Display { id: out.len().to_string(), width: (m.right - m.left) as u32, height: (m.bottom - m.top) as u32, main: info.flags & 1 != 0 });
        }
        1
    }
    let mut out: Vec<Display> = Vec::new();
    unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), cb, &mut out as *mut _ as isize) };
    out
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn list() -> Vec<Display> {
    Vec::new()
}

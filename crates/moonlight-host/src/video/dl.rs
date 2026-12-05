//! Loading driver libraries at run time (NVENC, AMF, oneVPL): none of them may
//! be installed, and the host must still start.

#![allow(dead_code)]

#[cfg(target_os = "windows")]
pub mod imp {
    use std::ffi::{CString, c_void};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryA(name: *const i8) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const i8) -> *mut c_void;
        fn GetModuleHandleA(name: *const i8) -> *mut c_void;
    }
    /// A library some other code already loaded into the process, if any.
    pub fn loaded(name: &str) -> *mut c_void {
        let c = CString::new(name).unwrap();
        unsafe { GetModuleHandleA(c.as_ptr()) }
    }
    pub fn open(name: &str) -> *mut c_void {
        let c = CString::new(name).unwrap();
        unsafe { LoadLibraryA(c.as_ptr()) }
    }
    pub fn sym(lib: *mut c_void, name: &str) -> *mut c_void {
        let c = CString::new(name).unwrap();
        unsafe { GetProcAddress(lib, c.as_ptr()) }
    }
}

#[cfg(target_os = "linux")]
pub mod imp {
    use std::ffi::{CString, c_void};
    pub fn open(name: &str) -> *mut c_void {
        let c = CString::new(name).unwrap();
        unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW) }
    }
    pub fn sym(lib: *mut c_void, name: &str) -> *mut c_void {
        let c = CString::new(name).unwrap();
        unsafe { libc::dlsym(lib, c.as_ptr()) }
    }
}

pub use imp::{open, sym};
#[cfg(target_os = "windows")]
pub use imp::loaded;

/// The first of `names` that loads, and its name.
pub fn open_any(names: &[&'static str]) -> Option<(*mut std::ffi::c_void, &'static str)> {
    names.iter().find_map(|&n| {
        let h = open(n);
        (!h.is_null()).then_some((h, n))
    })
}

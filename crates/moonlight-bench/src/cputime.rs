//! CPU time per thread name, so a run shows *where* the stream spends its CPU
//! (`host-video`, `ml-video-recv`, …) and not just how much.

use std::collections::BTreeMap;

/// Seconds of CPU (user + system) consumed so far, summed per thread name.
/// Threads that already exited are missing; [`process`] has the full total.
pub fn by_thread() -> BTreeMap<String, f64> {
    imp::by_thread()
}

/// Seconds of CPU (user + system) the whole process has consumed, or `None`
/// where that cannot be read.
pub fn process() -> Option<f64> {
    imp::process()
}

#[cfg(target_os = "macos")]
mod imp {
    use std::collections::BTreeMap;
    use std::ffi::{CStr, c_char, c_void};

    const THREAD_BASIC_INFO: u32 = 3;

    #[repr(C)]
    #[derive(Default)]
    struct ThreadBasicInfo {
        user_secs: i32,
        user_usecs: i32,
        system_secs: i32,
        system_usecs: i32,
        cpu_usage: i32,
        policy: i32,
        run_state: i32,
        flags: i32,
        suspend_count: i32,
        sleep_time: i32,
    }

    #[repr(C)]
    struct Timeval {
        secs: i64,
        usecs: i32,
    }

    #[repr(C)]
    struct Rusage {
        user: Timeval,
        system: Timeval,
        rest: [i64; 14],
    }

    unsafe extern "C" {
        static mach_task_self_: u32;
        fn task_threads(task: u32, list: *mut *mut u32, count: *mut u32) -> i32;
        fn thread_info(thread: u32, flavor: u32, out: *mut i32, count: *mut u32) -> i32;
        fn pthread_from_mach_thread_np(thread: u32) -> *mut c_void;
        fn pthread_getname_np(thread: *mut c_void, name: *mut c_char, len: usize) -> i32;
        fn mach_port_deallocate(task: u32, name: u32) -> i32;
        fn vm_deallocate(task: u32, address: usize, size: usize) -> i32;
        fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    }

    pub fn by_thread() -> BTreeMap<String, f64> {
        let mut out = BTreeMap::new();
        unsafe {
            let task = mach_task_self_;
            let mut list: *mut u32 = std::ptr::null_mut();
            let mut count = 0u32;
            if task_threads(task, &mut list, &mut count) != 0 {
                return out;
            }
            for &thread in std::slice::from_raw_parts(list, count as usize) {
                let mut info = ThreadBasicInfo::default();
                let mut n = (size_of::<ThreadBasicInfo>() / size_of::<i32>()) as u32;
                if thread_info(thread, THREAD_BASIC_INFO, &mut info as *mut _ as *mut i32, &mut n) == 0 {
                    let secs = (info.user_secs + info.system_secs) as f64 + (info.user_usecs + info.system_usecs) as f64 / 1e6;
                    let mut name = [0 as c_char; 64];
                    let pthread = pthread_from_mach_thread_np(thread);
                    let named = !pthread.is_null() && pthread_getname_np(pthread, name.as_mut_ptr(), name.len()) == 0 && name[0] != 0;
                    let name = if named { CStr::from_ptr(name.as_ptr()).to_string_lossy().into_owned() } else { "(unnamed)".into() };
                    *out.entry(name).or_default() += secs;
                }
                mach_port_deallocate(task, thread);
            }
            vm_deallocate(task, list as usize, count as usize * size_of::<u32>());
        }
        out
    }

    pub fn process() -> Option<f64> {
        let mut u: Rusage = unsafe { std::mem::zeroed() };
        if unsafe { getrusage(0, &mut u) } != 0 {
            return None;
        }
        Some((u.user.secs + u.system.secs) as f64 + (u.user.usecs + u.system.usecs) as f64 / 1e6)
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::BTreeMap;

    /// `utime + stime` from a `/proc/.../stat` line, in seconds (USER_HZ is 100 everywhere).
    fn cpu_secs(stat: &str) -> Option<f64> {
        // Fields after the `(comm)` — comm may itself contain spaces.
        let rest = stat.rsplit_once(") ")?.1;
        let mut f = rest.split(' ');
        let utime: f64 = f.nth(11)?.parse().ok()?;
        let stime: f64 = f.next()?.parse().ok()?;
        Some((utime + stime) / 100.0)
    }

    pub fn by_thread() -> BTreeMap<String, f64> {
        let mut out = BTreeMap::new();
        let Ok(tasks) = std::fs::read_dir("/proc/self/task") else { return out };
        for task in tasks.flatten() {
            let name = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
            let Some(secs) = std::fs::read_to_string(task.path().join("stat")).ok().and_then(|s| cpu_secs(&s)) else { continue };
            *out.entry(name.trim().to_string()).or_default() += secs;
        }
        out
    }

    pub fn process() -> Option<f64> {
        std::fs::read_to_string("/proc/self/stat").ok().and_then(|s| cpu_secs(&s))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    pub fn by_thread() -> std::collections::BTreeMap<String, f64> {
        Default::default()
    }
    pub fn process() -> Option<f64> {
        None
    }
}

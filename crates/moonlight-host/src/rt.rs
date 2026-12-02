//! Real-time helpers: thread priorities, precise sleeping, timer resolution.

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub enum Priority {
    /// Audio: must never miss its 5 ms deadline.
    Critical,
    /// Video capture / encode / send.
    High,
}

/// Raise the calling thread's scheduling priority (best effort).
pub fn set_thread_priority(p: Priority) {
    #[cfg(target_os = "macos")]
    {
        // QOS_CLASS_USER_INTERACTIVE: scheduled like the UI thread, ahead of normal work.
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
        }
        let _ = p;
        unsafe { pthread_set_qos_class_self_np(0x21, 0) };
    }
    #[cfg(target_os = "windows")]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThread() -> isize;
            fn SetThreadPriority(thread: isize, priority: i32) -> i32;
        }
        let level = match p {
            Priority::Critical => 15, // THREAD_PRIORITY_TIME_CRITICAL
            Priority::High => 2,      // THREAD_PRIORITY_HIGHEST
        };
        unsafe { SetThreadPriority(GetCurrentThread(), level) };
    }
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" {
            fn setpriority(which: i32, who: u32, prio: i32) -> i32;
        }
        // PRIO_PROCESS with who = 0 affects the calling thread on Linux. Fails without
        // CAP_SYS_NICE, which is fine.
        let nice = match p {
            Priority::Critical => -15,
            Priority::High => -10,
        };
        unsafe { setpriority(0, 0, nice) };
    }
}

/// Make `Sleep` / waitable timers 1 ms accurate for the whole process (Windows).
pub fn init_timer_resolution() {
    #[cfg(target_os = "windows")]
    {
        #[link(name = "winmm")]
        unsafe extern "system" {
            fn timeBeginPeriod(ms: u32) -> u32;
        }
        unsafe { timeBeginPeriod(1) };
    }
}

/// Sleep until `deadline` with sub-millisecond accuracy: OS sleep for the bulk,
/// then yield-spin the last stretch.
pub fn sleep_until(deadline: Instant) {
    // How early the OS sleep ends, leaving the rest to the spin. Measured on the
    // loopback benchmark: macOS and Linux wake well within 150 µs at this thread
    // priority, and a larger margin only burns CPU (the 5 ms audio clock spent 14 %
    // of a core spinning at 700 µs). Windows timers are coarser even at 1 ms resolution.
    #[cfg(not(windows))]
    const SPIN: Duration = Duration::from_micros(150);
    #[cfg(windows)]
    const SPIN: Duration = Duration::from_micros(700);
    loop {
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let left = deadline - now;
        if left > SPIN {
            std::thread::sleep(left - SPIN);
        } else {
            std::thread::yield_now();
        }
    }
}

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

/// Block until `sock` has a datagram to read, or `timeout` passes. Lets a thread that
/// services a non-blocking socket react to a packet at once instead of on its next poll.
pub fn wait_readable(sock: &std::net::UdpSocket, timeout: Duration) {
    let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        #[repr(C)]
        struct PollFd {
            fd: i32,
            events: i16,
            revents: i16,
        }
        // `nfds_t` is `unsigned long` on Linux and `unsigned int` on the BSDs and macOS.
        #[cfg(target_os = "linux")]
        type Nfds = std::ffi::c_ulong;
        #[cfg(not(target_os = "linux"))]
        type Nfds = std::ffi::c_uint;
        unsafe extern "C" {
            fn poll(fds: *mut PollFd, count: Nfds, timeout_ms: i32) -> i32;
        }
        const POLLIN: i16 = 1;
        let mut fd = PollFd { fd: sock.as_raw_fd(), events: POLLIN, revents: 0 };
        // An error (EINTR) just returns early, which callers treat as a spurious wake.
        unsafe { poll(&mut fd, 1, ms) };
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        #[repr(C)]
        struct PollFd {
            fd: usize,
            events: i16,
            revents: i16,
        }
        #[link(name = "ws2_32")]
        unsafe extern "system" {
            fn WSAPoll(fds: *mut PollFd, count: u32, timeout_ms: i32) -> i32;
        }
        const POLLRDNORM: i16 = 0x0100;
        let mut fd = PollFd { fd: sock.as_raw_socket() as usize, events: POLLRDNORM, revents: 0 };
        if unsafe { WSAPoll(&mut fd, 1, ms) } < 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = sock;
        std::thread::sleep(Duration::from_millis(ms.min(1) as u64));
    }
}

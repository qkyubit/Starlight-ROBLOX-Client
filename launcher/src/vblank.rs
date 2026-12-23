//! `drmWaitVBlank` for drivers without it. WebKit waits with it for the screen's next refresh; NVIDIA's driver answers
//! "not supported", and WebKit then draws at a fixed 60 fps on any screen. Only then we keep the screen's time instead.
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// Time between two refreshes of the screen our window is on, in ns (`gui.rs` keeps it up to date).
// ponytail: one for all windows; with windows on screens of different rates the last one drawn decides.
pub static PERIOD: AtomicU64 = AtomicU64::new(16_666_667);

/// `drmVBlank` as a request.
#[repr(C)]
pub struct Wait {
    kind: u32,
    count: u32,
    signal: usize,
}

#[unsafe(no_mangle)]
extern "C" fn drmWaitVBlank(fd: c_int, wait: *mut Wait) -> c_int {
    static REAL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let real = *REAL.get_or_init(|| unsafe {
        let lib = libc::dlopen(c"libdrm.so.2".as_ptr(), libc::RTLD_NOW);
        if lib.is_null() { 0 } else { libc::dlsym(lib, c"drmWaitVBlank".as_ptr()) as usize }
    });
    unsafe {
        if real != 0 {
            let r = std::mem::transmute::<*mut c_void, extern "C" fn(c_int, *mut Wait) -> c_int>(real as *mut c_void)(fd, wait);
            if r == 0 || *libc::__errno_location() != libc::EOPNOTSUPP {
                return r;
            }
        }
        if (*wait).count > 0 {
            // ponytail: right rate, but not the screen's own moment of refresh: a rare frame shows twice or not at all.
            let mut now: libc::timespec = std::mem::zeroed();
            libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now);
            let (now, period) = (now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64, PERIOD.load(Relaxed));
            std::thread::sleep(Duration::from_nanos(period - now % period));
        }
    }
    0
}

//! Mach and dyld: ports as plain numbers, semaphores and __ulock on futexes, Mach time on
//! CLOCK_MONOTONIC (timebase 1/1, so ticks are nanoseconds), the loaded-image list, and
//! dispatch_once (the only libdispatch piece static initializers need).

use super::pthread::{futex_wait, futex_wake};
use std::ffi::{c_char, c_int, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};

const KERN_SUCCESS: c_int = 0;
const KERN_INVALID_ARGUMENT: c_int = 4;
const KERN_OPERATION_TIMED_OUT: c_int = 49;

static TASK_SELF: u32 = 0x103;
static BOOTSTRAP_PORT: u32 = 0x107;
/// Port names handed out for allocations, replies and semaphores.
static NEXT_PORT: AtomicU32 = AtomicU32::new(0x1000);

fn new_port() -> u32 {
    NEXT_PORT.fetch_add(4, Relaxed)
}

extern "C" fn host_self() -> u32 {
    0x203
}
extern "C" fn thread_self() -> u32 {
    unsafe { libc::gettid() as u32 }
}
extern "C" fn port_allocate(_task: u32, _right: u32, name: *mut u32) -> c_int {
    unsafe { *name = new_port() };
    KERN_SUCCESS
}
extern "C" fn mig_get_reply_port() -> u32 {
    new_port()
}
extern "C" fn success() -> c_int {
    KERN_SUCCESS
}
extern "C" fn nothing() {}
/// A /proc/meminfo field in KiB, scaled down with the soft memory cap (see `physical_memory`).
fn proc_kb(field: &str) -> u64 {
    let kb: u64 = std::fs::read_to_string("/proc/meminfo").ok().and_then(|m| m.lines().find(|l| l.starts_with(field)).and_then(|l| l.split_whitespace().nth(1)?.parse().ok())).unwrap_or(0);
    (kb as f64 * memory_scale()) as u64
}

/// The machine's RAM as Roblox sees it: the real amount, or less with $STARLIGHT_RAM_MB (the launcher's soft
/// memory cap). Roblox sizes its caches to it. sysctl hw.memsize and -[NSProcessInfo physicalMemory] use this.
pub fn physical_memory() -> u64 {
    let real = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES) * libc::sysconf(libc::_SC_PAGESIZE)) as u64 };
    (real as f64 * memory_scale()) as u64
}
/// Cap ÷ real RAM, at most 1. System-wide page counts are scaled by it so "free" stays consistent with the total.
fn memory_scale() -> f64 {
    static SCALE: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *SCALE.get_or_init(|| {
        let real = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES) * libc::sysconf(libc::_SC_PAGESIZE)) as f64 };
        let cap = std::env::var("STARLIGHT_RAM_MB").ok().and_then(|v| v.parse::<f64>().ok()).filter(|&m| m > 0.0);
        cap.map_or(1.0, |mb| (mb * 1048576.0 / real).min(1.0))
    })
}
/// This process's memory from /proc/self/status, in bytes: (virtual, resident, resident peak,
/// footprint). macOS's phys_footprint is roughly anonymous resident memory plus swapped pages.
fn self_memory() -> (u64, u64, u64, u64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let kb = |field: &str| status.lines().find(|l| l.starts_with(field)).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok()).unwrap_or(0) * 1024;
    (kb("VmSize:"), kb("VmRSS:"), kb("VmHWM:"), kb("RssAnon:") + kb("VmSwap:"))
}
/// MACH_TASK_BASIC_INFO (20): virtual, resident, resident max (bytes), user and system time
/// ({sec, usec} pairs), policy, suspend count; 12 natural_t words.
/// TASK_VM_INFO (22): task_vm_info (rev 2 and earlier fields): sizes, then phys_footprint at
/// byte 144, which is what macOS apps (and Roblox's "Mem" stat) read as memory use.
extern "C" fn task_info(_task: u32, flavor: i32, info: *mut u8, count: *mut u32) -> c_int {
    let (virt, res, peak, footprint) = self_memory();
    if flavor == 22 {
        let words = unsafe { *count } as usize;
        let mut v = [0u8; 168]; // through rev 2 (min/max address)
        let mut put = |off: usize, x: u64| v[off..off + 8].copy_from_slice(&x.to_le_bytes());
        put(0, virt);
        put(16, res);
        put(24, peak);
        put(48, footprint); // internal
        put(56, footprint); // internal peak (no better figure)
        put(144, footprint);
        v[12..16].copy_from_slice(&4096u32.to_le_bytes()); // page_size
        let n = (words * 4).min(v.len());
        unsafe {
            std::ptr::write_bytes(info, 0, words * 4);
            std::ptr::copy_nonoverlapping(v.as_ptr(), info, n);
            *count = (n / 4) as u32;
        }
        return KERN_SUCCESS;
    }
    if flavor != 20 || unsafe { *count } < 12 {
        return KERN_INVALID_ARGUMENT;
    }
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe {
        libc::getrusage(libc::RUSAGE_SELF, &mut ru);
        let p = info as *mut u64;
        *p = virt;
        *p.add(1) = res;
        *p.add(2) = peak;
        let t = info.add(24) as *mut i32;
        *t = ru.ru_utime.tv_sec as i32;
        *t.add(1) = ru.ru_utime.tv_usec as i32;
        *t.add(2) = ru.ru_stime.tv_sec as i32;
        *t.add(3) = ru.ru_stime.tv_usec as i32;
        *t.add(4) = 0;
        *t.add(5) = 0;
        *count = 12;
    }
    KERN_SUCCESS
}
/// getrusage: Darwin reports ru_maxrss in bytes, Linux in kilobytes (same struct layout).
extern "C" fn getrusage(who: c_int, ru: *mut libc::rusage) -> c_int {
    let r = unsafe { libc::getrusage(who, ru) };
    if r == 0 {
        unsafe { (*ru).ru_maxrss *= 1024 };
    }
    r
}
/// proc_pidinfo: PROC_PIDLISTFDS (1) only, for this process: one 8-byte proc_fdinfo
/// {fd, type} per open descriptor (types: vnode 1, socket 2, kqueue 5, pipe 6). Roblox counts them.
extern "C" fn proc_pidinfo(pid: c_int, flavor: c_int, _arg: u64, buf: *mut [i32; 2], size: c_int) -> c_int {
    if flavor != 1 || pid != unsafe { libc::getpid() } {
        unsafe { *libc::__errno_location() = libc::ESRCH };
        return 0;
    }
    let fds: Vec<[i32; 2]> = std::fs::read_dir("/proc/self/fd")
        .map(|d| {
            d.flatten()
                .filter_map(|e| {
                    let fd = e.file_name().to_str()?.parse().ok()?;
                    let target = std::fs::read_link(e.path()).ok()?;
                    let t = target.to_string_lossy();
                    let kind = if t.starts_with("socket:") { 2 } else if t.starts_with("pipe:") { 6 } else if t.contains("eventpoll") { 5 } else { 1 };
                    Some([fd, kind])
                })
                .collect()
        })
        .unwrap_or_default();
    if buf.is_null() {
        return (fds.len() * 8) as c_int; // size query
    }
    let n = fds.len().min(size.max(0) as usize / 8);
    unsafe { std::ptr::copy_nonoverlapping(fds.as_ptr(), buf, n) };
    (n * 8) as c_int
}
/// HOST_VM_INFO (2): page counts (free, active, inactive, wire, ...); HOST_CPU_LOAD_INFO (3):
/// user/system/idle/nice ticks.
extern "C" fn host_statistics(_host: u32, flavor: i32, info: *mut u32, count: *mut u32) -> c_int {
    unsafe {
        match flavor {
            2 if *count >= 15 => {
                std::ptr::write_bytes(info, 0, *count as usize);
                *info = (proc_kb("MemFree:") / 4) as u32;
                *info.add(1) = (proc_kb("Active:") / 4) as u32;
                *info.add(2) = (proc_kb("Inactive:") / 4) as u32;
                *info.add(3) = (proc_kb("Unevictable:") / 4) as u32;
            }
            3 if *count >= 4 => {
                let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
                let v: Vec<u32> = stat.lines().next().unwrap_or("").split_whitespace().skip(1).filter_map(|x| x.parse::<u64>().ok().map(|n| n as u32)).collect();
                let get = |i: usize| v.get(i).copied().unwrap_or(0);
                *info = get(0);
                *info.add(1) = get(2);
                *info.add(2) = get(3);
                *info.add(3) = get(1);
                *count = 4;
            }
            _ => return KERN_INVALID_ARGUMENT,
        }
    }
    KERN_SUCCESS
}

/// host_statistics64 with HOST_VM_INFO64 (4): vm_statistics64 (152 bytes, 38 natural_t), the
/// page counts from /proc/meminfo in 4 KiB pages. Other flavors fall back to host_statistics.
extern "C" fn host_statistics64(host: u32, flavor: i32, info: *mut u32, count: *mut u32) -> c_int {
    if flavor != 4 {
        return host_statistics(host, flavor, info, count);
    }
    unsafe {
        if *count < 38 {
            return KERN_INVALID_ARGUMENT;
        }
        std::ptr::write_bytes(info, 0, 38);
        let pages = |key: &str| (proc_kb(key) / 4) as u32;
        *info = pages("MemFree:"); // free_count
        *info.add(1) = pages("Active:"); // active_count
        *info.add(2) = pages("Inactive:"); // inactive_count
        *info.add(3) = pages("Unevictable:"); // wire_count
        *info.add(35) = pages("AnonPages:"); // internal_page_count (offset 140)
        *info.add(34) = pages("Cached:"); // external_page_count (offset 136)
        *count = 38;
    }
    KERN_SUCCESS
}

/// Every service name resolves: ports are plain numbers, and nothing listens on them.
extern "C" fn bootstrap_look_up(_bp: u32, _name: *const c_char, port: *mut u32) -> c_int {
    unsafe { *port = new_port() };
    KERN_SUCCESS
}

const MACH_SEND_MSG: c_int = 1;
const MACH_RCV_MSG: c_int = 2;
const MACH_RCV_TIMEOUT: c_int = 0x100;
const MACH_RCV_TIMED_OUT: c_int = 0x1000_4003;
/// Sends succeed (no one receives); receives wait out their timeout. No guest thread depends
/// on Mach IPC answering: it only carries Crashpad's handshake.
extern "C" fn mach_msg(_msg: usize, option: c_int, _send: u32, _rcv: u32, _name: u32, timeout: u32, _notify: u32) -> c_int {
    if option & MACH_RCV_MSG == 0 {
        return if option & MACH_SEND_MSG != 0 { KERN_SUCCESS } else { KERN_INVALID_ARGUMENT };
    }
    let wait = if option & MACH_RCV_TIMEOUT != 0 { std::time::Duration::from_millis(timeout as u64) } else { std::time::Duration::from_secs(3600) };
    std::thread::sleep(wait);
    MACH_RCV_TIMED_OUT
}

/// A new send right for `name`: ports are plain numbers here.
extern "C" fn port_extract_right(_task: u32, _name: u32, msgt: u32, out: *mut u32, out_type: *mut u32) -> c_int {
    unsafe {
        *out = new_port();
        *out_type = msgt;
    }
    KERN_SUCCESS
}
extern "C" fn port_request_notification(_task: u32, _name: u32, _variant: i32, _sync: u32, _notify: u32, _poly: u32, previous: *mut u32) -> c_int {
    unsafe { *previous = 0 };
    KERN_SUCCESS
}
/// Lazy binding never happens (every bind is resolved at load), so this is never called.
extern "C" fn stub_binder() -> ! {
    eprintln!("starlight-rt: dyld_stub_binder called: a lazy bind was missed");
    std::process::abort()
}
extern "C" fn error_string(_kr: c_int) -> *const c_char {
    c"(os/kern) failure".as_ptr()
}

/// task/thread/host_get_exception_ports: report that no handlers are registered.
extern "C" fn get_exception_ports(_target: u32, _mask: u32, _masks: *mut u32, count: *mut u32) -> c_int {
    unsafe { *count = 0 };
    KERN_SUCCESS
}
/// *_swap_exception_ports: accept the new handler, report no previous ones.
extern "C" fn swap_exception_ports(_t: u32, _mask: u32, _port: u32, _behavior: c_int, _flavor: c_int, _masks: *mut u32, count: *mut u32) -> c_int {
    unsafe { *count = 0 };
    KERN_SUCCESS
}

/// Nanoseconds of CLOCK_MONOTONIC: mach_absolute_time and CoreAudio host time.
pub fn now() -> u64 {
    absolute_time()
}
/// The same clock in seconds.
extern "C" fn media_time() -> f64 {
    absolute_time() as f64 / 1e9
}
extern "C" fn absolute_time() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}
extern "C" fn timebase_info(info: *mut [u32; 2]) -> c_int {
    unsafe { *info = [1, 1] };
    KERN_SUCCESS
}
extern "C" fn swtch_pri(_pri: c_int) -> c_int {
    unsafe { libc::sched_yield() };
    0
}
extern "C" fn host_page_size(_host: u32, size: *mut usize) -> c_int {
    unsafe { *size = 4096 };
    KERN_SUCCESS
}

/// vm_allocate: VM_FLAGS_ANYWHERE (1) picks an address, otherwise *addr is fixed.
extern "C" fn vm_allocate(_task: u32, addr: *mut usize, size: usize, flags: c_int) -> c_int {
    unsafe {
        let anywhere = flags & 1 != 0;
        let (hint, fixed) = if anywhere { (0, 0) } else { (*addr, libc::MAP_FIXED_NOREPLACE) };
        let p = libc::mmap(hint as *mut c_void, size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | fixed, -1, 0);
        if p == libc::MAP_FAILED {
            return 3; // KERN_NO_SPACE
        }
        *addr = p as usize;
    }
    KERN_SUCCESS
}
extern "C" fn vm_deallocate(_task: u32, addr: usize, size: usize) -> c_int {
    unsafe { libc::munmap(addr as *mut c_void, size) };
    KERN_SUCCESS
}

// ---- semaphores -----------------------------------------------------------------------

const SEM_SLOTS: usize = 1 << 14;
/// Semaphore port name -> leaked `AtomicU32` counter. Names are allocated from NEXT_PORT
/// in steps of 4, so (name / 4) % SEM_SLOTS is unique while fewer than 64k names live.
static SEMAPHORES: [AtomicUsize; SEM_SLOTS] = [const { AtomicUsize::new(0) }; SEM_SLOTS];

fn sem(name: u32) -> Option<&'static AtomicU32> {
    let p = SEMAPHORES[(name as usize / 4) % SEM_SLOTS].load(Acquire);
    (p != 0).then(|| unsafe { &*(p as *const AtomicU32) })
}

/// A semaphore's word: its count in the low 20 bits, and above them how often `semaphore_signal_all` was called. That one
/// lets go everybody who waits at the time and leaves nothing for who comes later.
const ROUND: u32 = 1 << 20;

extern "C" fn semaphore_create(_task: u32, out: *mut u32, _policy: c_int, value: c_int) -> c_int {
    let name = new_port();
    let counter = Box::into_raw(Box::new(AtomicU32::new(value.max(0) as u32)));
    SEMAPHORES[(name as usize / 4) % SEM_SLOTS].store(counter as usize, Release);
    unsafe { *out = name };
    KERN_SUCCESS
}
extern "C" fn semaphore_destroy(_task: u32, name: u32) -> c_int {
    // ponytail: counters leak (a few bytes each); free them if semaphores churn.
    SEMAPHORES[(name as usize / 4) % SEM_SLOTS].store(0, Release);
    KERN_SUCCESS
}
extern "C" fn semaphore_signal(name: u32) -> c_int {
    let Some(s) = sem(name) else { return KERN_INVALID_ARGUMENT };
    s.fetch_add(1, Release);
    futex_wake(s, 1);
    KERN_SUCCESS
}
extern "C" fn semaphore_signal_all(name: u32) -> c_int {
    let Some(s) = sem(name) else { return KERN_INVALID_ARGUMENT };
    s.fetch_add(ROUND, Release);
    futex_wake(s, i32::MAX as u32);
    KERN_SUCCESS
}
fn semaphore_wait_until(name: u32, deadline: Option<std::time::Instant>) -> c_int {
    let Some(s) = sem(name) else { return KERN_INVALID_ARGUMENT };
    let round = s.load(Acquire) / ROUND;
    loop {
        let v = s.load(Acquire);
        if v / ROUND != round {
            return KERN_SUCCESS;
        }
        if v % ROUND > 0 {
            if s.compare_exchange_weak(v, v - 1, AcqRel, Relaxed).is_ok() {
                return KERN_SUCCESS;
            }
            continue;
        }
        let timeout = match deadline {
            None => None,
            Some(d) => match d.checked_duration_since(std::time::Instant::now()) {
                Some(left) if !left.is_zero() => Some(libc::timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos() as _ }),
                _ => return KERN_OPERATION_TIMED_OUT,
            },
        };
        futex_wait(s, v, timeout.as_ref().map_or(std::ptr::null(), |t| t));
    }
}
extern "C" fn semaphore_wait(name: u32) -> c_int {
    semaphore_wait_until(name, None)
}
/// mach_timespec_t is passed by value: { unsigned int tv_sec; int tv_nsec } in one register.
extern "C" fn semaphore_timedwait(name: u32, wait: u64) -> c_int {
    let (sec, nsec) = (wait as u32 as u64, (wait >> 32) as i32 as i64);
    let d = std::time::Duration::from_secs(sec) + std::time::Duration::from_nanos(nsec.max(0) as u64);
    semaphore_wait_until(name, Some(std::time::Instant::now() + d))
}

// ---- __ulock (os_unfair_lock and friends) ---------------------------------------------

const ULF_WAKE_ALL: u32 = 0x100;
const ULF_NO_ERRNO: u32 = 0x0100_0000;

extern "C" fn ulock_wait(op: u32, addr: *const AtomicU32, value: u64, timeout_us: u32) -> c_int {
    let ts = libc::timespec { tv_sec: (timeout_us / 1_000_000) as _, tv_nsec: (timeout_us % 1_000_000) as i64 * 1000 };
    let r = futex_wait(unsafe { &*addr }, value as u32, if timeout_us == 0 { std::ptr::null() } else { &ts });
    if r == 0 {
        return 0;
    }
    let e = match unsafe { *libc::__errno_location() } {
        libc::EAGAIN => return 0, // the value changed: not an error for ulock
        e => super::to_mac(e),
    };
    if op & ULF_NO_ERRNO != 0 {
        -e
    } else {
        unsafe { *libc::__errno_location() = e };
        -1
    }
}
extern "C" fn ulock_wake(op: u32, addr: *const AtomicU32, _wake_value: u64) -> c_int {
    futex_wake(unsafe { &*addr }, if op & ULF_WAKE_ALL != 0 { i32::MAX as u32 } else { 1 });
    0
}

// ---- dyld -----------------------------------------------------------------------------

struct Image {
    header: usize,
    slide: usize,
    /// [lo, hi) host range of the mapped segments.
    range: (usize, usize),
    path: std::ffi::CString,
    eh_frame: (usize, usize),
    unwind_info: (usize, usize),
    exports: std::collections::HashMap<String, usize>,
}
static IMAGES: Mutex<Vec<Image>> = Mutex::new(Vec::new());

/// A __TEXT section's (address, size) in a mapped image, read from its load commands.
fn text_section(header: usize, slide: usize, want: &[u8]) -> (usize, usize) {
    unsafe {
        let ncmds = *((header + 16) as *const u32);
        let mut cmd = header + 32;
        for _ in 0..ncmds {
            let (kind, size) = (*(cmd as *const u32), *((cmd + 4) as *const u32) as usize);
            if kind == 0x19 {
                let nsects = *((cmd + 64) as *const u32) as usize;
                for i in 0..nsects {
                    let sect = cmd + 72 + i * 80;
                    let name = std::slice::from_raw_parts(sect as *const u8, 16);
                    let seg = std::slice::from_raw_parts((sect + 16) as *const u8, 16);
                    if name.starts_with(want) && name.get(want.len()) == Some(&0) && seg.starts_with(b"__TEXT\0") {
                        return (*((sect + 32) as *const u64) as usize + slide, *((sect + 40) as *const u64) as usize);
                    }
                }
            }
            cmd += size;
        }
    }
    (0, 0)
}

pub fn add_image(header: usize, slide: u64, range: (usize, usize), path: &str, exports: std::collections::HashMap<String, usize>) {
    let slide = slide as usize;
    let image = Image {
        header,
        slide,
        range,
        path: std::ffi::CString::new(path).unwrap_or_default(),
        eh_frame: text_section(header, slide, b"__eh_frame"),
        unwind_info: text_section(header, slide, b"__unwind_info"),
        exports,
    };
    IMAGES.lock().unwrap().push(image);
}

/// (image name, offset) for an address inside a loaded image other than the main one.
/// Called from the fault handler: never blocks.
pub fn image_offset(addr: usize) -> Option<(String, usize)> {
    let images = IMAGES.try_lock().ok()?;
    let m = images.iter().skip(1).find(|m| (m.range.0..m.range.1).contains(&addr))?;
    let name = m.path.to_string_lossy();
    Some((name.rsplit('/').next().unwrap_or("?").to_owned(), addr - m.header))
}

/// dlsym's search: the shims, then every loaded image's exports.
fn find_symbol(name: &str) -> usize {
    let mangled = format!("_{name}");
    super::lookup("libSystem.B.dylib", &mangled)
        .or_else(|| IMAGES.lock().unwrap().iter().find_map(|m| m.exports.get(&mangled).copied()))
        .unwrap_or(0)
}

extern "C" fn dlsym(handle: usize, name: *const c_char) -> usize {
    let name = unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy();
    // Every Qt plugin exports the same names.
    if let Some(own) = IMAGES.lock().unwrap().iter().find(|m| m.header == handle).and_then(|m| m.exports.get(&format!("_{name}"))) {
        return *own;
    }
    match crate::appkit::gl::gl_symbol(&name) {
        Some(f) => f,
        None => find_symbol(&name),
    }
}
/// The OpenGL framework opens to a marker handle (its symbols come from the host driver), a file that was loaded with the
/// app (its plugins) to its header; nothing else can be opened yet, and NULL sends callers down their fallback path.
const OPENGL_HANDLE: usize = 0x6f70_656e_676c;
extern "C" fn dlopen(path: *const c_char, _mode: c_int) -> usize {
    let p = if path.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(path) }.to_string_lossy().into_owned() };
    if p.contains("OpenGL") {
        return OPENGL_HANDLE;
    }
    let real = |p: &str| std::fs::canonicalize(p).ok();
    let Some(want) = real(&p) else { return 0 };
    IMAGES.lock().unwrap().iter().find(|m| m.path.to_str().ok().and_then(real).as_ref() == Some(&want)).map_or(0, |m| m.header)
}
extern "C" fn dlerror() -> *const c_char {
    c"image not found".as_ptr()
}
extern "C" fn dlclose(_handle: usize) -> c_int {
    0
}

#[repr(C)]
struct DlInfo {
    fname: *const c_char,
    fbase: usize,
    sname: *const c_char,
    saddr: usize,
}
extern "C" fn dladdr(addr: usize, info: *mut DlInfo) -> c_int {
    let images = IMAGES.lock().unwrap();
    let Some(m) = images.iter().find(|m| (m.range.0..m.range.1).contains(&addr)) else { return 0 };
    unsafe { info.write(DlInfo { fname: m.path.as_ptr(), fbase: m.header, sname: std::ptr::null(), saddr: 0 }) };
    1
}

#[repr(C)]
struct UnwindSections {
    mh: usize,
    dwarf_section: usize,
    dwarf_section_length: usize,
    compact_unwind_section: usize,
    compact_unwind_section_length: usize,
}
/// libunwind's way to find the unwind tables of the image holding `addr`.
extern "C" fn dyld_find_unwind_sections(addr: usize, out: *mut UnwindSections) -> bool {
    let images = IMAGES.lock().unwrap();
    let Some(m) = images.iter().find(|m| (m.range.0..m.range.1).contains(&addr)) else { return false };
    // Read the section headers now, not at load: the protector fills in their sizes while its
    // initializer runs.
    let (eh, unwind) = (text_section(m.header, m.slide, b"__eh_frame"), text_section(m.header, m.slide, b"__unwind_info"));
    if std::env::var_os("STARLIGHT_DEBUG_UNWIND").is_some() {
        eprintln!("unwind sections for {addr:#x}: eh_frame {:#x}+{:#x} (at load +{:#x}), unwind_info {:#x}+{:#x} (at load +{:#x})", eh.0, eh.1, m.eh_frame.1, unwind.0, unwind.1, m.unwind_info.1);
    }
    let s = UnwindSections {
        mh: m.header,
        dwarf_section: eh.0,
        dwarf_section_length: eh.1,
        compact_unwind_section: unwind.0,
        compact_unwind_section_length: unwind.1,
    };
    unsafe { out.write(s) };
    true
}

extern "C" fn dyld_image_count() -> u32 {
    IMAGES.lock().unwrap().len() as u32
}
extern "C" fn dyld_get_image_header(i: u32) -> usize {
    IMAGES.lock().unwrap().get(i as usize).map_or(0, |m| m.header)
}
extern "C" fn dyld_get_image_name(i: u32) -> *const c_char {
    IMAGES.lock().unwrap().get(i as usize).map_or(std::ptr::null(), |m| m.path.as_ptr())
}
extern "C" fn dyld_get_image_vmaddr_slide(i: u32) -> usize {
    IMAGES.lock().unwrap().get(i as usize).map_or(0, |m| m.slide)
}

/// getsegbyname: the main executable's LC_SEGMENT_64 for `name`, in mapped memory.
extern "C" fn getsegbyname(name: *const c_char) -> usize {
    let Some(header) = IMAGES.lock().unwrap().first().map(|m| m.header) else { return 0 };
    let want = unsafe { std::ffi::CStr::from_ptr(name) }.to_bytes();
    unsafe {
        let ncmds = *((header + 16) as *const u32);
        let mut cmd = header + 32;
        for _ in 0..ncmds {
            let (kind, size) = (*(cmd as *const u32), *((cmd + 4) as *const u32) as usize);
            let segname = std::slice::from_raw_parts((cmd + 8) as *const u8, 16);
            let len = segname.iter().position(|&c| c == 0).unwrap_or(16);
            if kind == 0x19 && &segname[..len] == want {
                return cmd;
            }
            cmd += size;
        }
    }
    0
}

// ---- dispatch_once --------------------------------------------------------------------

/// Predicate: 0 = not run, 1 = running, !0 = done (what the inline fast path checks).
extern "C" fn dispatch_once_f(pred: *const AtomicUsize, ctx: usize, f: extern "C" fn(usize)) {
    let p = unsafe { &*pred };
    if p.load(Acquire) == !0 {
        return;
    }
    // Waiters sleep on the predicate's low 32 bits (little-endian), which read 1 while running.
    let low = unsafe { &*(pred as *const AtomicU32) };
    match p.compare_exchange(0, 1, AcqRel, Acquire) {
        Ok(_) => {
            f(ctx);
            p.store(!0, Release);
            futex_wake(low, i32::MAX as u32);
        }
        Err(_) => {
            while p.load(Acquire) != !0 {
                futex_wait(low, 1, std::ptr::null());
            }
        }
    }
}
/// Block layout: { isa, flags:i32, reserved:i32, invoke, descriptor }.
extern "C" fn dispatch_once(pred: *const AtomicUsize, block: usize) {
    let invoke: extern "C" fn(usize) = unsafe { std::mem::transmute(*((block + 16) as *const usize)) };
    dispatch_once_f(pred, block, invoke);
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    let mut t = table! {
        "_mach_host_self" => host_self,
        "_mach_thread_self" => thread_self,
        "_mach_port_allocate" => port_allocate,
        "_mach_port_deallocate" => success,
        "_mach_port_mod_refs" => success,
        "_mach_port_extract_right" => port_extract_right,
        "_mach_port_request_notification" => port_request_notification,
        "_bootstrap_look_up" => bootstrap_look_up,
        "_mach_msg" => mach_msg,
        "_task_info" => task_info, "_getrusage" => getrusage, "_proc_pidinfo" => proc_pidinfo,
        "_host_statistics" => host_statistics,
        "_mach_msg_destroy" => nothing,
        "_mig_get_reply_port" => mig_get_reply_port,
        "_mig_put_reply_port" => nothing,
        "_mig_dealloc_reply_port" => nothing,
        "_mach_error_string" => error_string,
        "_task_set_exception_ports" => success,
        "_thread_set_exception_ports" => success,
        "_host_set_exception_ports" => success,
        "_task_get_exception_ports" => get_exception_ports,
        "_thread_get_exception_ports" => get_exception_ports,
        "_host_get_exception_ports" => get_exception_ports,
        "_task_swap_exception_ports" => swap_exception_ports,
        "_thread_swap_exception_ports" => swap_exception_ports,
        "_host_swap_exception_ports" => swap_exception_ports,
        "_mach_absolute_time" => absolute_time, "_CACurrentMediaTime" => media_time,
        "_mach_timebase_info" => timebase_info,
        "_swtch_pri" => swtch_pri,
        "_host_page_size" => host_page_size,
        "_vm_allocate" => vm_allocate,
        "_vm_deallocate" => vm_deallocate,
        "_semaphore_create" => semaphore_create,
        "_semaphore_destroy" => semaphore_destroy,
        "_semaphore_signal" => semaphore_signal,
        "_semaphore_signal_all" => semaphore_signal_all,
        "_semaphore_wait" => semaphore_wait,
        "_semaphore_timedwait" => semaphore_timedwait,
        "___ulock_wait" => ulock_wait,
        "___ulock_wake" => ulock_wake,
        "__dyld_image_count" => dyld_image_count,
        "__dyld_get_image_header" => dyld_get_image_header,
        "__dyld_get_image_name" => dyld_get_image_name,
        "_host_statistics64" => host_statistics64,
        "__dyld_get_image_vmaddr_slide" => dyld_get_image_vmaddr_slide,
        "_getsegbyname" => getsegbyname,
        "_dlsym" => dlsym,
        "_dlopen" => dlopen,
        "_dlerror" => dlerror,
        "_dlclose" => dlclose,
        "_dladdr" => dladdr,
        "__dyld_find_unwind_sections" => dyld_find_unwind_sections,
        "__dyld_register_func_for_remove_image" => nothing,
        "dyld_stub_binder" => stub_binder,
        "_dispatch_once" => dispatch_once,
        "_dispatch_once_f" => dispatch_once_f,
    };
    t.push(("_mach_task_self_", &TASK_SELF as *const u32 as usize));
    t.push(("_bootstrap_port", &BOOTSTRAP_PORT as *const u32 as usize));
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_all_lets_go_those_who_wait_and_nobody_later() {
        let mut name = 0;
        semaphore_create(0, &mut name, 0, 0);
        let brief = 20_000_000u64 << 32; // 20 ms
        assert_eq!(semaphore_signal_all(name), KERN_SUCCESS);
        assert_eq!(semaphore_timedwait(name, brief), KERN_OPERATION_TIMED_OUT);
        let waiting: Vec<_> = (0..3).map(|_| std::thread::spawn(move || semaphore_timedwait(name, 5))).collect();
        std::thread::sleep(std::time::Duration::from_millis(50));
        semaphore_signal_all(name);
        assert!(waiting.into_iter().all(|t| t.join().unwrap() == KERN_SUCCESS));
        semaphore_signal(name);
        assert_eq!(semaphore_wait(name), KERN_SUCCESS);
        assert_eq!(semaphore_timedwait(name, brief), KERN_OPERATION_TIMED_OUT);
    }
    #[test]
    fn memory_figures() {
        let mut info = [0u64; 23];
        let mut count = 46u32;
        assert_eq!(task_info(0, 22, info.as_mut_ptr().cast(), &mut count), KERN_SUCCESS);
        assert_eq!(count, 42);
        assert!(info[18] > 0 && info[2] > info[18] / 2, "phys_footprint at byte 144, resident at 16");
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        getrusage(libc::RUSAGE_SELF, &mut ru);
        assert!(ru.ru_maxrss > 1 << 20, "bytes, not kilobytes");
        assert!(proc_pidinfo(unsafe { libc::getpid() }, 1, 0, std::ptr::null_mut(), 0) >= 24, "stdin/out/err at least");
    }

    #[test]
    fn semaphore_and_once() {
        let mut s = 0;
        semaphore_create(0, &mut s, 0, 0);
        assert_eq!(semaphore_timedwait(s, 1_000_000u64 << 32), KERN_OPERATION_TIMED_OUT); // 1 ms
        semaphore_signal(s);
        assert_eq!(semaphore_wait(s), KERN_SUCCESS);

        static PRED: AtomicUsize = AtomicUsize::new(0);
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        extern "C" fn once(_: usize) {
            RUNS.fetch_add(1, Relaxed);
        }
        dispatch_once_f(&PRED, 0, once);
        dispatch_once_f(&PRED, 0, once);
        assert_eq!((RUNS.load(Relaxed), PRED.load(Relaxed)), (1, !0));
    }
}

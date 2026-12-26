//! Threads, thread-specific data, thread-local variables and locks, with macOS layouts.
//!
//! Each guest thread's %gs base points at its `Thread::tsd` array, as on macOS: slot 0 is
//! the thread itself (pthread_self), pthread keys index the array, and the TLV thunk is one
//! %gs load on its fast path. Locks keep Darwin's object sizes and static initializers but
//! hold glibc objects (or a futex) inside, so a zero-filled static initializer is valid.

use super::{fix_errno, to_mac};
use std::arch::{asm, naked_asm};
use std::ffi::{c_char, c_int, c_void};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI32, AtomicU8, AtomicU32, AtomicUsize, Ordering::*};

pub const TSD_SLOTS: usize = 512;
/// Slots below this are Darwin's reserved ones (self, errno, MIG reply port, ...).
const FIRST_KEY: usize = 16;
/// Guest threads get at least this much stack: GL drivers run deep on the render thread.
const MIN_STACK: usize = 8 << 20;

#[repr(C)]
pub struct Thread {
    tsd: [usize; TSD_SLOTS],
    host: libc::pthread_t,
    tid: c_int,
    stack_top: usize,
    stack_size: usize,
    start: usize,
    arg: usize,
    result: usize,
    state: AtomicU8,
    /// Where pthread_exit goes back to (`call_start`); 0 on threads we did not start.
    exit: usize,
    tlv_dtors: Vec<(usize, usize)>,
}

const RUNNING: u8 = 0;
const DETACHED: u8 = 1;
const EXITED: u8 = 2;

fn set_gs(t: *mut Thread) {
    const ARCH_SET_GS: c_int = 0x1001;
    unsafe { libc::syscall(libc::SYS_arch_prctl, ARCH_SET_GS, t as usize) };
}

/// The calling guest thread (slot 0 of its TSD).
pub fn current() -> *mut Thread {
    let t: usize;
    unsafe { asm!("mov {}, gs:[0]", out(reg) t, options(nostack, readonly, preserves_flags)) };
    t as *mut Thread
}

fn new_thread(start: usize, arg: usize) -> *mut Thread {
    let t = Box::new(Thread {
        tsd: [0; TSD_SLOTS],
        host: 0,
        tid: 0,
        stack_top: 0,
        stack_size: 0,
        start,
        arg,
        result: 0,
        state: AtomicU8::new(RUNNING),
        exit: 0,
        tlv_dtors: Vec::new(),
    });
    let t = Box::into_raw(t);
    unsafe { (*t).tsd[0] = t as usize };
    t
}

/// Binds the calling host thread to `t`: %gs, tid, stack bounds, fault alt-stack.
fn enter(t: *mut Thread) {
    set_gs(t);
    unsafe {
        (*t).host = libc::pthread_self();
        (*t).tid = libc::gettid();
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) == 0 {
            let (mut addr, mut size) = (null_mut(), 0usize);
            libc::pthread_attr_getstack(&attr, &mut addr, &mut size);
            libc::pthread_attr_destroy(&mut attr);
            (*t).stack_top = addr as usize + size;
            (*t).stack_size = size;
        }
    }
    crate::fault::install_altstack();
}

/// Makes a host-created thread (SDL's audio thread, say) a guest thread, once, before it
/// calls guest code. The Thread is never freed: such threads live as long as their device.
pub fn adopt_current() {
    thread_local!(static ADOPTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if !ADOPTED.replace(true) {
        enter(new_thread(0, 0));
    }
}

/// Sets up the main thread. Call before any guest code runs.
pub fn init_main_thread() {
    enter(new_thread(0, 0));
}

/// Runs pthread key destructors and TLV destructors of the calling thread.
fn cleanup(t: *mut Thread) {
    unsafe {
        while let Some((dtor, obj)) = (*t).tlv_dtors.pop() {
            let f: extern "C" fn(usize) = std::mem::transmute(dtor);
            f(obj);
        }
        let keys = NEXT_KEY.load(Acquire).min(TSD_SLOTS);
        #[allow(clippy::needless_range_loop)] // k indexes both tsd and DTORS
        for _round in 0..4 {
            let mut ran = false;
            for k in FIRST_KEY..keys {
                let (v, d) = ((*t).tsd[k], DTORS[k].load(Acquire));
                if v != 0 && d != 0 {
                    (*t).tsd[k] = 0;
                    let f: extern "C" fn(usize) = std::mem::transmute(d);
                    f(v);
                    ran = true;
                }
            }
            if !ran {
                break;
            }
        }
    }
}

/// Calls `start(arg)`, keeping the stack pointer in `*exit` so that `leave` can end it from anywhere below.
#[unsafe(naked)]
extern "C" fn call_start(start: extern "C" fn(usize) -> usize, arg: usize, exit: *mut usize) -> usize {
    std::arch::naked_asm!(
        "push rbx", "push rbp", "push r12", "push r13", "push r14", "push r15", "sub rsp, 8",
        "mov [rdx], rsp", "mov rax, rdi", "mov rdi, rsi", "call rax",
        "add rsp, 8", "pop r15", "pop r14", "pop r13", "pop r12", "pop rbp", "pop rbx", "ret",
    )
}
#[unsafe(naked)]
extern "C" fn leave(value: usize, stack: usize) -> ! {
    std::arch::naked_asm!("mov rax, rdi", "mov rsp, rsi", "add rsp, 8", "pop r15", "pop r14", "pop r13", "pop r12", "pop rbp", "pop rbx", "ret")
}
/// (Cleanup handlers of pthread_cleanup_push are macros around a list we do not keep; C++ frames in between are left without
/// running their destructors, as Darwin leaves them.)
extern "C" fn exit(value: usize) -> ! {
    let back = unsafe { (*current()).exit };
    if back != 0 {
        leave(value, back);
    }
    loop {
        unsafe { libc::pause() }; // the main thread: the others go on
    }
}
extern "C" fn kill(t: *mut Thread, signal: c_int) -> c_int {
    let signal = if signal == 0 { 0 } else { super::signal::to_linux_signal(signal) };
    to_mac(unsafe { libc::pthread_kill((*t).host, signal) })
}
/// Nothing is ever cancelled (Darwin's ENOTSUP): the callers use it as a last resort on threads that hang.
extern "C" fn cancel(_t: *mut Thread) -> c_int {
    45
}
extern "C" fn nothing() {}

extern "C" fn trampoline(t: *mut c_void) -> *mut c_void {
    let t = t as *mut Thread;
    enter(t);
    unsafe {
        let start: extern "C" fn(usize) -> usize = std::mem::transmute((*t).start);
        (*t).result = call_start(start, (*t).arg, &raw mut (*t).exit);
        cleanup(t);
        if (*t).state.swap(EXITED, AcqRel) == DETACHED {
            drop(Box::from_raw(t));
        }
    }
    null_mut()
}

// ---- pthread_attr_t (64 bytes: sig + our fields) -------------------------------------

const ATTR_SIG: i64 = 0x5448_4441;
#[repr(C)]
struct Attr {
    sig: i64,
    stack_size: usize,
    detached: c_int,
}

extern "C" fn attr_init(a: *mut Attr) -> c_int {
    unsafe { a.write(Attr { sig: ATTR_SIG, stack_size: 512 << 10, detached: 0 }) };
    0
}
extern "C" fn attr_destroy(_a: *mut Attr) -> c_int {
    0
}
extern "C" fn attr_setstacksize(a: *mut Attr, size: usize) -> c_int {
    unsafe { (*a).stack_size = size };
    0
}
/// Darwin PTHREAD_CREATE_JOINABLE 1, PTHREAD_CREATE_DETACHED 2.
extern "C" fn attr_setdetachstate(a: *mut Attr, state: c_int) -> c_int {
    unsafe { (*a).detached = (state == 2) as c_int };
    0
}
/// Scheduling attributes are accepted and ignored: the guest gets normal priority.
extern "C" fn ignore2(_a: *mut c_void, _b: usize) -> c_int {
    0
}

extern "C" fn create(out: *mut *mut Thread, attr: *const Attr, start: usize, arg: usize) -> c_int {
    let (stack, detached) = match unsafe { attr.as_ref() } {
        Some(a) if a.sig == ATTR_SIG => (a.stack_size, a.detached != 0),
        _ => (512 << 10, false),
    };
    let t = new_thread(start, arg);
    unsafe {
        if detached {
            (*t).state.store(DETACHED, Release);
        }
        let mut host_attr: libc::pthread_attr_t = std::mem::zeroed();
        libc::pthread_attr_init(&mut host_attr);
        libc::pthread_attr_setstacksize(&mut host_attr, stack.max(MIN_STACK));
        if detached {
            libc::pthread_attr_setdetachstate(&mut host_attr, libc::PTHREAD_CREATE_DETACHED);
        }
        let mut host = 0;
        let r = libc::pthread_create(&mut host, &host_attr, trampoline, t.cast());
        libc::pthread_attr_destroy(&mut host_attr);
        if r != 0 {
            drop(Box::from_raw(t));
            return to_mac(r);
        }
        (*t).host = host;
        *out = t;
    }
    0
}

/// Starts a guest thread running `start(arg)` (detached).
pub fn spawn(start: extern "C" fn(usize) -> usize, arg: usize) {
    let mut attr = Attr { sig: ATTR_SIG, stack_size: MIN_STACK, detached: 1 };
    let mut t = null_mut();
    create(&mut t, &raw mut attr, start as *const () as usize, arg);
}

extern "C" fn join(t: *mut Thread, out: *mut usize) -> c_int {
    unsafe {
        let r = libc::pthread_join((*t).host, null_mut());
        if r != 0 {
            return to_mac(r);
        }
        if !out.is_null() {
            *out = (*t).result;
        }
        drop(Box::from_raw(t));
    }
    0
}

extern "C" fn detach(t: *mut Thread) -> c_int {
    unsafe {
        let host = (*t).host;
        if (*t).state.swap(DETACHED, AcqRel) == EXITED {
            drop(Box::from_raw(t));
        }
        to_mac(libc::pthread_detach(host))
    }
}

extern "C" fn self_() -> *mut Thread {
    current()
}
extern "C" fn equal(a: usize, b: usize) -> c_int {
    (a == b) as c_int
}
/// Darwin's takes only a name and renames the calling thread.
extern "C" fn setname_np(name: *const c_char) -> c_int {
    let mut buf = [0u8; 16];
    let bytes = unsafe { std::ffi::CStr::from_ptr(name) }.to_bytes();
    let n = bytes.len().min(15);
    buf[..n].copy_from_slice(&bytes[..n]);
    unsafe { libc::pthread_setname_np(libc::pthread_self(), buf.as_ptr().cast()) };
    0
}
extern "C" fn get_stackaddr_np(t: *mut Thread) -> usize {
    unsafe { (*t).stack_top }
}
extern "C" fn get_stacksize_np(t: *mut Thread) -> usize {
    unsafe { (*t).stack_size }
}
extern "C" fn threadid_np(t: *mut Thread, out: *mut u64) -> c_int {
    let t = if t.is_null() { current() } else { t };
    unsafe { *out = (*t).tid as u64 };
    0
}
/// The Mach thread port of a thread: its tid.
extern "C" fn mach_thread_np(t: *mut Thread) -> u32 {
    unsafe { (*t).tid as u32 }
}
/// Darwin SCHED_OTHER (1) at the default priority (31).
extern "C" fn getschedparam(_t: usize, policy: *mut c_int, param: *mut c_int) -> c_int {
    unsafe {
        *policy = 1;
        *param = 31;
    }
    0
}
extern "C" fn setschedparam(_t: usize, _policy: c_int, _param: *const c_int) -> c_int {
    0
}
extern "C" fn priority_max(_policy: c_int) -> c_int {
    47
}
extern "C" fn priority_min(_policy: c_int) -> c_int {
    15
}
extern "C" fn setcanceltype(_t: c_int, old: *mut c_int) -> c_int {
    if !old.is_null() {
        unsafe { *old = 0 };
    }
    0
}
/// Darwin's sigset_t is 32 bits. Signal masks are not applied yet.
// ponytail: masks ignored; translate Darwin signal numbers if the guest relies on blocking.
extern "C" fn sigmask(_how: c_int, _set: *const u32, old: *mut u32) -> c_int {
    if !old.is_null() {
        unsafe { *old = 0 };
    }
    0
}

// ---- keys -----------------------------------------------------------------------------

static NEXT_KEY: AtomicUsize = AtomicUsize::new(FIRST_KEY);
static DTORS: [AtomicUsize; TSD_SLOTS] = [const { AtomicUsize::new(0) }; TSD_SLOTS];

pub fn allocate_key(dtor: usize) -> Option<usize> {
    let k = NEXT_KEY.fetch_add(1, AcqRel);
    (k < TSD_SLOTS).then(|| {
        DTORS[k].store(dtor, Release);
        k
    })
}

extern "C" fn key_create(key: *mut usize, dtor: usize) -> c_int {
    match allocate_key(dtor) {
        Some(k) => {
            unsafe { *key = k };
            0
        }
        None => 35, // EAGAIN
    }
}
extern "C" fn key_delete(key: usize) -> c_int {
    if key < TSD_SLOTS {
        DTORS[key].store(0, Release);
    }
    0
}
extern "C" fn getspecific(key: usize) -> usize {
    if key >= TSD_SLOTS {
        return 0;
    }
    let v: usize;
    unsafe { asm!("mov {}, gs:[{}*8]", out(reg) v, in(reg) key, options(nostack, readonly, preserves_flags)) };
    v
}
extern "C" fn setspecific(key: usize, value: usize) -> c_int {
    if key >= TSD_SLOTS {
        return 22; // EINVAL
    }
    unsafe { asm!("mov gs:[{}*8], {}", in(reg) key, in(reg) value, options(nostack, preserves_flags)) };
    0
}

// ---- thread-local variables (__thread_vars) -------------------------------------------

/// One image's thread-local template: per-thread blocks are copies of [start, start+size).
#[derive(Clone, Copy)]
pub struct Tlv {
    pub descriptors: usize,
    pub count: usize,
    pub start: usize,
    pub size: usize,
}

static TLV_IMAGES: [AtomicUsize; TSD_SLOTS] = [const { AtomicUsize::new(0) }; TSD_SLOTS];

/// Points each descriptor's thunk at `tlv_get_addr` and its key at a fresh pthread key.
pub fn init_tlv(tlv: Tlv) {
    let key = allocate_key(0).expect("TSD slots exhausted");
    TLV_IMAGES[key].store(Box::into_raw(Box::new(tlv)) as usize, Release);
    for i in 0..tlv.count {
        let d = (tlv.descriptors + i * 24) as *mut usize;
        unsafe {
            *d = tlv_get_addr as *const () as usize;
            *d.add(1) = key;
        }
    }
}

/// Slow path of `tlv_get_addr`: first access to an image's variables on this thread.
extern "C" fn tlv_allocate(descriptor: *const usize) -> usize {
    unsafe {
        let (key, offset) = (*descriptor.add(1), *descriptor.add(2));
        let tlv = &*(TLV_IMAGES[key].load(Acquire) as *const Tlv);
        let block = libc::malloc(tlv.size.max(1)) as *mut u8;
        std::ptr::copy_nonoverlapping(tlv.start as *const u8, block, tlv.size);
        setspecific(key, block as usize);
        block as usize + offset
    }
}

/// Darwin TLV thunk: rdi = descriptor {thunk, key, offset}; returns the variable's address
/// in rax and preserves every other register, so the slow path saves the extended state.
#[unsafe(naked)]
extern "C" fn tlv_get_addr() {
    naked_asm!(
        "mov rax, [rdi + 8]",
        "mov rax, gs:[rax*8]",
        "test rax, rax",
        "jz 2f",
        "add rax, [rdi + 16]",
        "ret",
        "2:",
        "push rbp",
        "mov rbp, rsp",
        "push rdi", "push rsi", "push rdx", "push rcx",
        "push r8", "push r9", "push r10", "push r11",
        "sub rsp, 4096",
        "and rsp, -64",
        // xsave needs a zeroed header.
        "xor eax, eax",
        "mov [rsp + 512], rax", "mov [rsp + 520], rax", "mov [rsp + 528], rax", "mov [rsp + 536], rax",
        "mov [rsp + 544], rax", "mov [rsp + 552], rax", "mov [rsp + 560], rax", "mov [rsp + 568], rax",
        // x87, SSE, AVX, AVX-512 state (at most 2688 bytes); not AMX, which needs opting in.
        "mov eax, 0xE7",
        "xor edx, edx",
        "xsave [rsp]",
        "call {alloc}",
        "mov rdi, rax",
        "mov eax, 0xE7",
        "xor edx, edx",
        "xrstor [rsp]",
        "mov rax, rdi",
        "lea rsp, [rbp - 64]",
        "pop r11", "pop r10", "pop r9", "pop r8",
        "pop rcx", "pop rdx", "pop rsi", "pop rdi",
        "pop rbp",
        "ret",
        alloc = sym tlv_allocate,
    )
}

/// Registers a destructor for a thread_local object of the calling thread.
extern "C" fn tlv_atexit(dtor: usize, obj: usize) {
    unsafe { (*current()).tlv_dtors.push((dtor, obj)) };
}

// ---- mutexes: Darwin 64-byte pthread_mutex_t holding a glibc mutex at offset 8 ---------

const MUTEX_SIG: i64 = 0x4D55_5458;
#[cfg(test)]
const MUTEX_INIT: i64 = 0x32AA_ABA7;
const RECURSIVE_INIT: i64 = 0x32AA_ABA2;
const ERRORCHECK_INIT: i64 = 0x32AA_ABA1;

fn glibc_mutex(m: *mut i64) -> *mut libc::pthread_mutex_t {
    unsafe { m.add(1).cast() }
}

/// Static recursive/error-checking initializers: set glibc's __kind (byte 16) before use.
/// Every caller stores the same value before locking, so the race is harmless.
#[inline]
fn fix_static(m: *mut i64) {
    let kind = match unsafe { *m } {
        RECURSIVE_INIT => libc::PTHREAD_MUTEX_RECURSIVE,
        ERRORCHECK_INIT => libc::PTHREAD_MUTEX_ERRORCHECK,
        _ => return,
    };
    unsafe { (*(glibc_mutex(m).cast::<u8>().add(16) as *const AtomicI32)).store(kind, Relaxed) };
}

/// Darwin mutexattr: 16 bytes, sig + type.
#[repr(C)]
struct MutexAttr {
    sig: i64,
    kind: c_int,
}
extern "C" fn mutexattr_init(a: *mut MutexAttr) -> c_int {
    unsafe { a.write(MutexAttr { sig: 0x4D54_5841, kind: 0 }) };
    0
}
/// Darwin NORMAL 0, ERRORCHECK 1, RECURSIVE 2.
extern "C" fn mutexattr_settype(a: *mut MutexAttr, kind: c_int) -> c_int {
    let kind = match kind {
        0 => libc::PTHREAD_MUTEX_NORMAL,
        1 => libc::PTHREAD_MUTEX_ERRORCHECK,
        2 => libc::PTHREAD_MUTEX_RECURSIVE,
        _ => return 22,
    };
    unsafe { (*a).kind = kind };
    0
}

extern "C" fn mutex_init(m: *mut i64, a: *const MutexAttr) -> c_int {
    unsafe {
        std::ptr::write_bytes(m, 0, 8);
        let mut host_attr: libc::pthread_mutexattr_t = std::mem::zeroed();
        libc::pthread_mutexattr_init(&mut host_attr);
        libc::pthread_mutexattr_settype(&mut host_attr, a.as_ref().map_or(0, |a| a.kind));
        libc::pthread_mutex_init(glibc_mutex(m), &host_attr);
        *m = MUTEX_SIG;
    }
    0
}
extern "C" fn mutex_destroy(m: *mut i64) -> c_int {
    unsafe { *m = 0 };
    0
}
extern "C" fn mutex_lock(m: *mut i64) -> c_int {
    fix_static(m);
    to_mac(unsafe { libc::pthread_mutex_lock(glibc_mutex(m)) })
}
extern "C" fn mutex_trylock(m: *mut i64) -> c_int {
    fix_static(m);
    to_mac(unsafe { libc::pthread_mutex_trylock(glibc_mutex(m)) })
}
extern "C" fn mutex_unlock(m: *mut i64) -> c_int {
    to_mac(unsafe { libc::pthread_mutex_unlock(glibc_mutex(m)) })
}

// ---- condition variables: futex sequence word at offset 8 -----------------------------

fn seq(c: *mut i64) -> &'static AtomicU32 {
    unsafe { &*(c.add(1) as *const AtomicU32) }
}

fn futex(word: &AtomicU32, op: c_int, val: u32, timeout: *const libc::timespec, val3: u32) -> isize {
    unsafe { libc::syscall(libc::SYS_futex, word.as_ptr(), op, val, timeout, null_mut::<u32>(), val3) as isize }
}

pub fn futex_wait(word: &AtomicU32, val: u32, timeout: *const libc::timespec) -> isize {
    futex(word, libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG, val, timeout, 0)
}

pub fn futex_wake(word: &AtomicU32, n: u32) {
    futex(word, libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG, n, std::ptr::null(), 0);
}

extern "C" fn condattr(_a: *mut c_void) -> c_int {
    0
}
extern "C" fn cond_init(c: *mut i64, _a: *const c_void) -> c_int {
    unsafe {
        std::ptr::write_bytes(c, 0, 6);
        *c = 0x3CB0_B1BB;
    }
    0
}
extern "C" fn cond_destroy(_c: *mut i64) -> c_int {
    0
}
extern "C" fn cond_signal(c: *mut i64) -> c_int {
    seq(c).fetch_add(1, Release);
    futex_wake(seq(c), 1);
    0
}
extern "C" fn cond_broadcast(c: *mut i64) -> c_int {
    seq(c).fetch_add(1, Release);
    futex_wake(seq(c), i32::MAX as u32);
    0
}
fn cond_wait_until(c: *mut i64, m: *mut i64, abstime: *const libc::timespec) -> c_int {
    let s = seq(c).load(Acquire);
    mutex_unlock(m);
    let r = if abstime.is_null() {
        futex_wait(seq(c), s, std::ptr::null())
    } else {
        let op = libc::FUTEX_WAIT_BITSET | libc::FUTEX_PRIVATE_FLAG | libc::FUTEX_CLOCK_REALTIME;
        futex(seq(c), op, s, abstime, u32::MAX)
    };
    let timed_out = r != 0 && unsafe { *libc::__errno_location() } == libc::ETIMEDOUT;
    mutex_lock(m);
    if timed_out { 60 } else { 0 }
}
extern "C" fn cond_wait(c: *mut i64, m: *mut i64) -> c_int {
    cond_wait_until(c, m, std::ptr::null())
}
extern "C" fn cond_timedwait(c: *mut i64, m: *mut i64, abstime: *const libc::timespec) -> c_int {
    cond_wait_until(c, m, abstime)
}
/// The time is a length, not a moment.
extern "C" fn cond_timedwait_relative(c: *mut i64, m: *mut i64, length: *const libc::timespec) -> c_int {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe {
        libc::clock_gettime(libc::CLOCK_REALTIME, &mut t);
        let nanos = t.tv_nsec + (*length).tv_nsec;
        t.tv_sec = t.tv_sec.saturating_add((*length).tv_sec).saturating_add(nanos / 1_000_000_000);
        t.tv_nsec = nanos % 1_000_000_000;
    }
    cond_wait_until(c, m, &t)
}

// ---- rwlocks (200 bytes) and once (16 bytes): glibc objects at offset 8 ---------------

fn glibc_rwlock(l: *mut i64) -> *mut libc::pthread_rwlock_t {
    unsafe { l.add(1).cast() }
}
extern "C" fn rwlock_init(l: *mut i64, _a: *const c_void) -> c_int {
    unsafe {
        std::ptr::write_bytes(l, 0, 25);
        *l = 0x2DA8_B3B4;
    }
    0
}
extern "C" fn rwlock_destroy(_l: *mut i64) -> c_int {
    0
}
extern "C" fn rwlock_rdlock(l: *mut i64) -> c_int {
    to_mac(unsafe { libc::pthread_rwlock_rdlock(glibc_rwlock(l)) })
}
extern "C" fn rwlock_wrlock(l: *mut i64) -> c_int {
    to_mac(unsafe { libc::pthread_rwlock_wrlock(glibc_rwlock(l)) })
}
extern "C" fn rwlock_tryrdlock(l: *mut i64) -> c_int {
    to_mac(unsafe { libc::pthread_rwlock_tryrdlock(glibc_rwlock(l)) })
}
extern "C" fn rwlock_trywrlock(l: *mut i64) -> c_int {
    to_mac(unsafe { libc::pthread_rwlock_trywrlock(glibc_rwlock(l)) })
}
extern "C" fn rwlock_unlock(l: *mut i64) -> c_int {
    to_mac(unsafe { libc::pthread_rwlock_unlock(glibc_rwlock(l)) })
}

extern "C" fn once(o: *mut i64, f: extern "C" fn()) -> c_int {
    to_mac(unsafe { libc::pthread_once(o.add(1).cast(), f) })
}

extern "C" fn sched_yield_() -> c_int {
    let r = unsafe { libc::sched_yield() };
    if r != 0 {
        fix_errno();
    }
    r
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

/// pthread_cpu_number_np (macOS 11): the CPU this thread runs on.
extern "C" fn cpu_number(out: *mut usize) -> i32 {
    let cpu = unsafe { libc::sched_getcpu() };
    if cpu < 0 || out.is_null() {
        return 22; // EINVAL
    }
    unsafe { *out = cpu as usize };
    0
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "__tlv_atexit" => tlv_atexit,
        // A descriptor's initial thunk; init_tlv repoints every descriptor anyway.
        "__tlv_bootstrap" => tlv_get_addr,
        "_pthread_attr_init" => attr_init,
        "_pthread_attr_destroy" => attr_destroy,
        "_pthread_attr_setstacksize" => attr_setstacksize,
        "_pthread_attr_setdetachstate" => attr_setdetachstate,
        "_pthread_attr_setschedparam" => ignore2,
        "_pthread_attr_setschedpolicy" => ignore2,
        "_pthread_create" => create,
        "_pthread_join" => join,
        "_pthread_detach" => detach,
        "_pthread_self" => self_, "_pthread_cpu_number_np" => cpu_number,
        "_pthread_equal" => equal,
        "_pthread_setname_np" => setname_np,
        "_pthread_get_stackaddr_np" => get_stackaddr_np,
        "_pthread_get_stacksize_np" => get_stacksize_np,
        "_pthread_threadid_np" => threadid_np,
        "_pthread_mach_thread_np" => mach_thread_np,
        "_pthread_getschedparam" => getschedparam,
        "_pthread_setschedparam" => setschedparam,
        "_pthread_setcanceltype" => setcanceltype,
        "_pthread_sigmask" => sigmask,
        "_sched_get_priority_max" => priority_max,
        "_sched_get_priority_min" => priority_min,
        "_sched_yield" => sched_yield_,
        "_pthread_key_create" => key_create,
        "_pthread_key_delete" => key_delete,
        "_pthread_getspecific" => getspecific,
        "_pthread_setspecific" => setspecific,
        "_pthread_mutexattr_init" => mutexattr_init,
        "_pthread_mutexattr_destroy" => attr_destroy,
        "_pthread_mutexattr_settype" => mutexattr_settype,
        "_pthread_mutexattr_setpolicy_np" => ignore2,
        "_pthread_mutex_init" => mutex_init,
        "_pthread_mutex_destroy" => mutex_destroy,
        "_pthread_mutex_lock" => mutex_lock,
        "_pthread_mutex_trylock" => mutex_trylock,
        "_pthread_mutex_unlock" => mutex_unlock,
        "_pthread_condattr_init" => condattr,
        "_pthread_condattr_destroy" => condattr,
        "_pthread_cond_init" => cond_init,
        "_pthread_cond_destroy" => cond_destroy,
        "_pthread_cond_signal" => cond_signal,
        "_pthread_cond_broadcast" => cond_broadcast,
        "_pthread_cond_wait" => cond_wait,
        "_pthread_cond_timedwait" => cond_timedwait,
        "_pthread_rwlock_init" => rwlock_init,
        "_pthread_rwlock_destroy" => rwlock_destroy,
        "_pthread_rwlock_rdlock" => rwlock_rdlock,
        "_pthread_rwlock_wrlock" => rwlock_wrlock,
        "_pthread_rwlock_tryrdlock" => rwlock_tryrdlock, "_pthread_rwlock_trywrlock" => rwlock_trywrlock,
        "_pthread_exit" => exit, "_pthread_kill" => kill, "_pthread_cancel" => cancel, "_pthread_testcancel" => nothing,
        "_pthread_setcancelstate" => setcanceltype, "_pthread_attr_setinheritsched" => ignore2, "_pthread_attr_setscope" => ignore2,
        "_pthread_mutexattr_setprotocol" => ignore2, "_pthread_cond_timedwait_relative_np" => cond_timedwait_relative,
        "_pthread_rwlock_unlock" => rwlock_unlock,
        "_pthread_once" => once,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Locks with Darwin static initializers, a condvar handoff between two guest threads,
    /// keys and TLV: run on threads created through our pthread_create.
    #[test]
    fn a_thread_ends_in_the_middle() {
        init_main_thread();
        extern "C" fn deep(arg: usize) -> usize {
            exit(arg + 1)
        }
        let mut t = null_mut();
        assert_eq!(create(&mut t, std::ptr::null(), deep as *const () as usize, 41), 0);
        let mut result = 0;
        assert_eq!(join(t, &mut result), 0);
        assert_eq!(result, 42);
    }
    #[test]
    fn threads_locks_keys_tlv() {
        init_main_thread();
        // Darwin PTHREAD_RECURSIVE_MUTEX_INITIALIZER: locking twice must not deadlock.
        let mut rec = [RECURSIVE_INIT, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(mutex_lock(rec.as_mut_ptr()), 0);
        assert_eq!(mutex_lock(rec.as_mut_ptr()), 0);
        mutex_unlock(rec.as_mut_ptr());
        mutex_unlock(rec.as_mut_ptr());

        let key = allocate_key(0).unwrap();
        setspecific(key, 42);
        assert_eq!(getspecific(key), 42);

        static TEMPLATE: [u8; 8] = [7, 0, 0, 0, 0, 0, 0, 0];
        static mut DESC: [usize; 3] = [0, 0, 4];
        init_tlv(Tlv { descriptors: (&raw mut DESC) as usize, count: 1, start: TEMPLATE.as_ptr() as usize, size: 8 });
        let get: extern "C" fn(*mut usize) -> *mut u8 = unsafe { std::mem::transmute(DESC[0]) };
        let p = get(&raw mut DESC as *mut usize);
        assert_eq!(get(&raw mut DESC as *mut usize), p, "fast path returns the same block");
        assert_eq!(unsafe { *p.sub(4) }, 7, "block copied from the template");

        // Handoff: the child waits on the condvar until the main thread flips the flag.
        static mut M: [i64; 8] = [MUTEX_INIT, 0, 0, 0, 0, 0, 0, 0];
        static mut C: [i64; 6] = [0x3CB0_B1BB, 0, 0, 0, 0, 0];
        static FLAG: AtomicU32 = AtomicU32::new(0);
        extern "C" fn child(_: usize) -> usize {
            let (m, c) = ((&raw mut M).cast::<i64>(), (&raw mut C).cast::<i64>());
            mutex_lock(m);
            while FLAG.load(Acquire) == 0 {
                cond_wait(c, m);
            }
            mutex_unlock(m);
            assert_eq!(getspecific(FIRST_KEY), 0, "keys start empty on a new thread");
            current() as usize
        }
        let mut t = null_mut();
        assert_eq!(create(&mut t, std::ptr::null(), child as *const () as usize, 0), 0);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let (m, c) = ((&raw mut M).cast::<i64>(), (&raw mut C).cast::<i64>());
        mutex_lock(m);
        FLAG.store(1, Release);
        cond_broadcast(c);
        mutex_unlock(m);
        let mut result = 0usize;
        let t_addr = t as usize;
        assert_eq!(join(t, &mut result), 0);
        assert_eq!(result, t_addr, "pthread_self on the child is its pthread_t");
    }
}

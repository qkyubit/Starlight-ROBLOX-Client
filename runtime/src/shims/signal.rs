//! Signals, setjmp/longjmp and named semaphores with Darwin numbering and layouts.

use super::fix_errno;
use std::arch::naked_asm;
use std::ffi::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicUsize, Ordering::*};

/// Darwin signal number -> Linux (0 when Linux has none: SIGEMT 7, SIGINFO 29).
pub fn to_linux_signal(s: c_int) -> c_int {
    match s {
        1..=6 | 8 | 9 | 11 | 13..=15 | 21 | 22 | 24..=28 => s,
        10 => libc::SIGBUS,
        12 => libc::SIGSYS,
        16 => libc::SIGURG,
        17 => libc::SIGSTOP,
        18 => libc::SIGTSTP,
        19 => libc::SIGCONT,
        20 => libc::SIGCHLD,
        23 => libc::SIGIO,
        30 => libc::SIGUSR1,
        31 => libc::SIGUSR2,
        _ => 0,
    }
}
fn to_mac_signal(l: c_int) -> c_int {
    (1..32).find(|&m| to_linux_signal(m) == l).unwrap_or(l)
}

/// Darwin struct sigaction: { handler, sigset_t mask (u32), int flags }. Flags: ONSTACK 1,
/// RESTART 2, RESETHAND 4, NOCLDSTOP 8, NODEFER 0x10, NOCLDWAIT 0x20, SIGINFO 0x40.
#[repr(C)]
pub struct MacSigaction {
    handler: usize,
    mask: u32,
    flags: c_int,
}

static GUEST_HANDLERS: [AtomicUsize; 65] = [const { AtomicUsize::new(0) }; 65];
static GUEST_FLAGS: [AtomicUsize; 65] = [const { AtomicUsize::new(0) }; 65];

/// Calls the guest's handler with the Darwin signal number. siginfo/ucontext are passed through
/// unchanged: their layouts differ, and handlers for these signals rarely read them.
extern "C" fn trampoline(sig: c_int, info: *mut c_void, ctx: *mut c_void) {
    let h = GUEST_HANDLERS[sig as usize].load(Acquire);
    if h > 1 {
        let f: extern "C" fn(c_int, *mut c_void, *mut c_void) = unsafe { std::mem::transmute(h) };
        f(to_mac_signal(sig), info, ctx);
    }
}

/// Crash signals stay with our fault reporter: the guest's crash handler would read Darwin
/// siginfo/ucontext layouts out of Linux ones.
const RESERVED: [c_int; 6] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGTRAP, libc::SIGABRT];

extern "C" fn sigaction(sig: c_int, act: *const MacSigaction, old: *mut MacSigaction) -> c_int {
    let linux = to_linux_signal(sig);
    if linux == 0 {
        unsafe { *libc::__errno_location() = 22 };
        return -1;
    }
    if !old.is_null() {
        let h = GUEST_HANDLERS[linux as usize].load(Acquire);
        unsafe { old.write(MacSigaction { handler: h, mask: 0, flags: GUEST_FLAGS[linux as usize].load(Acquire) as c_int }) };
    }
    let Some(a) = (unsafe { act.as_ref() }) else { return 0 };
    GUEST_HANDLERS[linux as usize].store(a.handler, Release);
    GUEST_FLAGS[linux as usize].store(a.flags as usize, Release);
    if RESERVED.contains(&linux) {
        return 0;
    }
    let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
    sa.sa_sigaction = match a.handler {
        0 => libc::SIG_DFL,
        1 => libc::SIG_IGN,
        _ => trampoline as *const () as usize,
    };
    let mut flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
    for (mac, l) in [(2, libc::SA_RESTART), (4, libc::SA_RESETHAND), (8, libc::SA_NOCLDSTOP), (0x10, libc::SA_NODEFER), (0x20, libc::SA_NOCLDWAIT)] {
        if a.flags & mac != 0 {
            flags |= l;
        }
    }
    sa.sa_flags = flags;
    let r = unsafe { libc::sigaction(linux, &sa, std::ptr::null_mut()) };
    if r != 0 {
        fix_errno();
    }
    r
}
extern "C" fn signal(sig: c_int, handler: usize) -> usize {
    let mut old = MacSigaction { handler: 0, mask: 0, flags: 0 };
    let act = MacSigaction { handler, mask: 0, flags: 2 };
    if sigaction(sig, &act, &mut old) != 0 { usize::MAX } else { old.handler }
}
extern "C" fn kill(pid: c_int, sig: c_int) -> c_int {
    let r = unsafe { libc::kill(pid, if sig == 0 { 0 } else { to_linux_signal(sig) }) };
    if r != 0 {
        fix_errno();
    }
    r
}

// ---- setjmp/longjmp --------------------------------------------------------------------------
// Darwin's jmp_buf is int[37] (148 bytes), smaller than glibc's: ours stores rbx, rbp, r12-r15,
// rsp, the return address, MXCSR and the x87 control word (72 bytes). Signal masks are not
// saved (the guest's sigmask calls are no-ops).

#[unsafe(naked)]
extern "C" fn setjmp() {
    naked_asm!(
        "mov [rdi], rbx",
        "mov [rdi + 8], rbp",
        "mov [rdi + 16], r12",
        "mov [rdi + 24], r13",
        "mov [rdi + 32], r14",
        "mov [rdi + 40], r15",
        "lea rdx, [rsp + 8]",
        "mov [rdi + 48], rdx",
        "mov rdx, [rsp]",
        "mov [rdi + 56], rdx",
        "stmxcsr [rdi + 64]",
        "fnstcw [rdi + 68]",
        "xor eax, eax",
        "ret",
    )
}

#[unsafe(naked)]
extern "C" fn longjmp() {
    naked_asm!(
        "mov eax, esi",
        "test eax, eax",
        "jnz 2f",
        "inc eax",
        "2:",
        "mov rbx, [rdi]",
        "mov rbp, [rdi + 8]",
        "mov r12, [rdi + 16]",
        "mov r13, [rdi + 24]",
        "mov r14, [rdi + 32]",
        "mov r15, [rdi + 40]",
        "mov rsp, [rdi + 48]",
        "ldmxcsr [rdi + 64]",
        "fldcw [rdi + 68]",
        "jmp qword ptr [rdi + 56]",
    )
}

// ---- named semaphores -------------------------------------------------------------------------

/// sem_open(name, oflag, mode, value) is variadic: mode and value arrive in rdx/rcx.
extern "C" fn sem_open(name: *const c_char, oflag: c_int, mode: u32, value: u32) -> *mut c_void {
    let mut flags = 0;
    if oflag & 0x200 != 0 {
        flags |= libc::O_CREAT;
    }
    if oflag & 0x800 != 0 {
        flags |= libc::O_EXCL;
    }
    let s = unsafe { libc::sem_open(name, flags, mode, value) };
    if s == libc::SEM_FAILED {
        fix_errno();
        return usize::MAX as *mut c_void; // Darwin SEM_FAILED is (sem_t *)-1, glibc's is NULL
    }
    s.cast()
}
macro_rules! sem_wrap {
    ($($name:ident($($a:ident: $t:ty),*);)*) => {$(
        extern "C" fn $name($($a: $t),*) -> c_int {
            let r = unsafe { libc::$name($($a),*) };
            if r != 0 { fix_errno() }
            r
        }
    )*};
}
sem_wrap! {
    sem_wait(s: *mut libc::sem_t);
    sem_post(s: *mut libc::sem_t);
    sem_close(s: *mut libc::sem_t);
    sem_unlink(name: *const c_char);
}

/// Darwin's sigset_t is a u32, signal n in bit n - 1.
extern "C" fn sigemptyset(set: *mut u32) -> c_int {
    unsafe { *set = 0 };
    0
}
extern "C" fn sigaddset(set: *mut u32, signal: c_int) -> c_int {
    if (1..32).contains(&signal) {
        unsafe { *set |= 1 << (signal - 1) };
    }
    0
}
/// Alternate stacks belong to our own crash handler: the guest hears that it has none.
extern "C" fn sigaltstack(_new: usize, old: *mut [u64; 3]) -> c_int {
    if !old.is_null() {
        unsafe { *old = [0, 0, 4] }; // address, size, SS_DISABLE
    }
    0
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "_sigaction" => sigaction, "_signal" => signal, "_kill" => kill,
        "_setjmp" => setjmp, "__setjmp" => setjmp, "_longjmp" => longjmp, "__longjmp" => longjmp,
        "_sem_open" => sem_open, "_sem_wait" => sem_wait, "_sem_post" => sem_post,
        "_sigemptyset" => sigemptyset, "_sigaddset" => sigaddset, "_sigaltstack" => sigaltstack,
        "_sem_close" => sem_close, "_sem_unlink" => sem_unlink,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setjmp_longjmp_round_trip() {
        let sj: extern "C" fn(*mut [u64; 19]) -> c_int = unsafe { std::mem::transmute(setjmp as *const ()) };
        let lj: extern "C" fn(*mut [u64; 19], c_int) -> ! = unsafe { std::mem::transmute(longjmp as *const ()) };
        let mut buf = [0u64; 19]; // 152 bytes >= Darwin's 148
        let mut count = std::hint::black_box(0);
        let r = sj(&mut buf);
        count += 1;
        if r == 0 {
            lj(&mut buf, 7);
        }
        assert_eq!((r, count), (7, 2));
        assert_eq!(to_linux_signal(30), libc::SIGUSR1);
        assert_eq!(to_mac_signal(libc::SIGCHLD), 20);
    }
}

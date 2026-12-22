//! A small loader for one Windows library: Intel's unmodified `libxess.dll` (XeSS has no public Linux build). It maps
//! the PE image, applies relocations, binds imports to `shims` and calls exports. Intel's licence forbids changing or
//! disassembling the library: loading it as Windows would is all that happens here.
//!
//! Windows code expects its own ABI and a thread block (TEB) at %gs, where the guest keeps its thread data. So calls go
//! through `Dll::call`: it points %gs at a TEB, switches to a large stack of our own (XeSS puts tens of MB on it),
//! makes the call with the win64 ABI and puts everything back. Anything we cannot carry on from (a C++ exception, a
//! missing import) ends that call with `None`, and the caller falls back to another upscaler.

mod cxx;
mod d3d12;
mod shims;

use std::collections::HashMap;
use std::ffi::{CStr, c_int};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock};

type Result<T> = std::result::Result<T, String>;

pub struct Dll {
    exports: HashMap<String, usize>,
    context: Mutex<Context>,
}

struct Context {
    teb: usize,
    stack_top: usize,
}

/// What Windows code reads through %gs, at its documented offsets, plus our own fields past the TEB's 4 KiB.
#[repr(C)]
struct Teb {
    words: [usize; 512],
    /// Stack pointer to return to when a call is given up (`bail`).
    bail_rsp: usize,
    /// What `__current_exception` and `__current_exception_context` point at.
    exception: [usize; 2],
}
const TEB_BAIL: usize = 4096;
const STACK: usize = 128 << 20;

/// TLS template, zero fill size and callbacks of the loaded library, for each new thread.
struct Tls {
    template: (usize, usize),
    zero: usize,
    callbacks: usize,
    entry: usize,
    base: usize,
}
static TLS: OnceLock<Tls> = OnceLock::new();
static RANGE: OnceLock<(usize, usize)> = OnceLock::new();
/// Set once a call was given up: the library's state is unknown, so nothing calls it again.
static BROKEN: AtomicBool = AtomicBool::new(false);

pub fn debug() -> bool {
    static D: OnceLock<bool> = OnceLock::new();
    *D.get_or_init(|| std::env::var("STARLIGHT_DEBUG_XESS").is_ok_and(|v| v == "1"))
}

/// Offset of `addr` in the library, for crash reports.
pub fn image_offset(addr: usize) -> Option<usize> {
    RANGE.get().filter(|r| (r.0..r.1).contains(&addr)).map(|r| addr - r.0)
}

fn os_error(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

fn map(size: usize, prot: c_int) -> Result<usize> {
    let p = unsafe { libc::mmap(std::ptr::null_mut(), size, prot, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE, -1, 0) };
    if p == libc::MAP_FAILED { Err(os_error("mmap")) } else { Ok(p as usize) }
}

const RW: c_int = libc::PROT_READ | libc::PROT_WRITE;

/// Bounds-checked little-endian reads from the file or the mapped image.
struct Bytes<'a>(&'a [u8]);
impl Bytes<'_> {
    fn u16(&self, at: usize) -> Result<usize> {
        Ok(u16::from_le_bytes(self.0.get(at..at.wrapping_add(2)).ok_or("truncated file")?.try_into().unwrap()) as usize)
    }
    fn u32(&self, at: usize) -> Result<usize> {
        Ok(u32::from_le_bytes(self.0.get(at..at.wrapping_add(4)).ok_or("truncated file")?.try_into().unwrap()) as usize)
    }
    fn u64(&self, at: usize) -> Result<usize> {
        Ok(u64::from_le_bytes(self.0.get(at..at.wrapping_add(8)).ok_or("truncated file")?.try_into().unwrap()) as usize)
    }
    fn str(&self, at: usize) -> Result<String> {
        let s = CStr::from_bytes_until_nul(self.0.get(at..).ok_or("truncated file")?).map_err(|_| "unterminated name")?;
        Ok(s.to_string_lossy().into_owned())
    }
}

struct Section {
    rva: usize,
    vsize: usize,
    raw: usize,
    raw_size: usize,
    exec: bool,
}

/// The headers' fields we need.
struct Headers {
    entry: usize,
    image_base: usize,
    image_size: usize,
    header_size: usize,
    /// (rva, size) by directory number.
    dirs: Vec<(usize, usize)>,
    sections: Vec<Section>,
}

fn headers(file: &[u8]) -> Result<Headers> {
    let f = Bytes(file);
    let pe = f.u32(0x3c)?;
    if f.u16(0)? != 0x5a4d || f.u32(pe)? != 0x4550 || f.u16(pe + 4)? != 0x8664 || f.u16(pe + 24)? != 0x20b {
        return Err("not a 64-bit x86 Windows library".into());
    }
    let opt = pe + 24;
    let dirs = (0..f.u32(opt + 108)?.min(16)).map(|i| Ok((f.u32(opt + 112 + i * 8)?, f.u32(opt + 116 + i * 8)?))).collect::<Result<Vec<_>>>()?;
    let table = opt + f.u16(pe + 20)?;
    let image_size = f.u32(opt + 56)?;
    let sections = (0..f.u16(pe + 6)?).map(|i| {
        let s = table + i * 40;
        let s = Section { vsize: f.u32(s + 8)?, rva: f.u32(s + 12)?, raw_size: f.u32(s + 16)?, raw: f.u32(s + 20)?, exec: f.u32(s + 36)? & 0x2000_0000 != 0 };
        if s.rva + s.vsize.max(s.raw_size) > image_size.next_multiple_of(4096) || s.raw + s.raw_size > file.len() {
            return Err("a section lies outside the image".into());
        }
        Ok(s)
    }).collect::<Result<Vec<_>>>()?;
    Ok(Headers { entry: f.u32(opt + 16)?, image_base: f.u64(opt + 24)?, image_size, header_size: f.u32(opt + 60)?.min(file.len()), dirs, sections })
}

impl Dll {
    /// Maps and initialises the library (runs its DllMain).
    pub fn load(path: &std::path::Path) -> Result<Dll> {
        let file = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let h = headers(&file)?;
        let size = h.image_size.next_multiple_of(4096);
        let base = map(size, RW)?;
        let image = unsafe { std::slice::from_raw_parts_mut(base as *mut u8, size) };
        image[..h.header_size].copy_from_slice(&file[..h.header_size]);
        for s in &h.sections {
            let n = s.raw_size.min(s.vsize.next_multiple_of(4096));
            image[s.rva..s.rva + n].copy_from_slice(&file[s.raw..s.raw + n]);
        }
        drop(file);
        let dir = |i: usize| h.dirs.get(i).copied().filter(|d| d.0 != 0).unwrap_or((0, 0));

        // Relocations: blocks of (page, size, entries); type 10 is a 64-bit address, 0 padding.
        let delta = base.wrapping_sub(h.image_base);
        let (mut at, len) = dir(5);
        let end = at + len;
        while at < end {
            let (page, block) = (Bytes(image).u32(at)?, Bytes(image).u32(at + 4)?);
            if block < 8 {
                break;
            }
            for e in (at + 8..at + block).step_by(2) {
                let e = Bytes(image).u16(e)?;
                match e >> 12 {
                    0 => {}
                    10 => {
                        let slot = page + (e & 0xfff);
                        let v = Bytes(image).u64(slot)?.wrapping_add(delta);
                        image[slot..slot + 8].copy_from_slice(&v.to_le_bytes());
                    }
                    t => return Err(format!("relocation type {t}")),
                }
            }
            at += block;
        }

        // Imports.
        let (mut d, len) = dir(1);
        let end = d + len;
        while d + 20 <= end {
            let (names, dll, slots) = (Bytes(image).u32(d)?, Bytes(image).u32(d + 12)?, Bytes(image).u32(d + 16)?);
            if dll == 0 {
                break;
            }
            let dll = Bytes(image).str(dll)?;
            for i in 0.. {
                let name = Bytes(image).u64(names + i * 8)?;
                if name == 0 {
                    break;
                }
                let name = if name >> 63 != 0 { format!("{dll}#{}", name & 0xffff) } else { Bytes(image).str(name + 2)? };
                let slot = slots + i * 8;
                let target = shims::import(&name);
                image.get_mut(slot..slot + 8).ok_or("import outside the image")?.copy_from_slice(&target.to_le_bytes());
            }
            d += 20;
        }

        // Exports: name table → ordinal table → address table.
        let mut exports = HashMap::new();
        let (e, _) = dir(0);
        if e != 0 {
            let b = Bytes(image);
            let (addrs, names, ords) = (b.u32(e + 28)?, b.u32(e + 32)?, b.u32(e + 36)?);
            for i in 0..b.u32(e + 24)? {
                exports.insert(b.str(b.u32(names + i * 4)?)?, base + b.u32(addrs + b.u16(ords + i * 2)? * 4)?);
            }
        }

        // Thread-local storage: this is the only library, so its index is 0.
        let (t, _) = dir(9);
        let mut tls = Tls { template: (0, 0), zero: 0, callbacks: 0, entry: base + h.entry, base };
        if t != 0 {
            let b = Bytes(image);
            let (start, stop, index) = (b.u64(t)?, b.u64(t + 8)?, b.u64(t + 16)?.wrapping_sub(base));
            tls.template = (start, stop.saturating_sub(start));
            tls.callbacks = b.u64(t + 24)?;
            tls.zero = b.u32(t + 32)?;
            image.get_mut(index..index + 4).ok_or("TLS index outside the image")?.fill(0);
        }
        for s in h.sections.iter().filter(|s| s.exec) {
            let r = unsafe { libc::mprotect((base + s.rva) as *mut _, s.vsize.next_multiple_of(4096), libc::PROT_READ | libc::PROT_EXEC) };
            if r != 0 {
                return Err(os_error("mprotect"));
            }
        }
        let _ = RANGE.set((base, base + size));
        let _ = TLS.set(tls);
        let dll = Dll { exports, context: Mutex::new(new_context()?) };
        match dll.run(attach as *const () as usize, &[1]) {
            Some(r) if r as u32 != 0 => Ok(dll),
            Some(_) => Err("its start-up code failed".into()),
            None => Err("its start-up code gave up".into()),
        }
    }

    /// Calls an export with integer or pointer arguments (at most 8). None: missing, or the call was given up.
    pub fn call(&self, name: &str, args: &[usize]) -> Option<usize> {
        let Some(&f) = self.exports.get(name) else {
            eprintln!("starlight-rt: XeSS: {name} missing");
            return None;
        };
        self.run(f, args)
    }

    fn run(&self, f: usize, args: &[usize]) -> Option<usize> {
        let c = self.context.lock().unwrap();
        if BROKEN.load(Relaxed) {
            return None;
        }
        enter_on(&c, f, args)
    }
}

/// DllMain and the TLS callbacks with `reason` (1 process attach, 2 thread attach), on the library's stack.
extern "win64" fn attach(reason: usize) -> usize {
    let t = TLS.get().unwrap();
    let mut cb = t.callbacks as *const usize;
    while !cb.is_null() && unsafe { *cb } != 0 {
        let f: extern "win64" fn(usize, usize, usize) = unsafe { std::mem::transmute(*cb) };
        f(t.base, reason, 0);
        cb = unsafe { cb.add(1) };
    }
    let main: extern "win64" fn(usize, usize, usize) -> i32 = unsafe { std::mem::transmute(t.entry) };
    main(t.base, reason, 0) as usize
}

/// A TEB with its TLS block, and a stack.
fn new_context() -> Result<Context> {
    let t = TLS.get().unwrap();
    let block = Box::leak(vec![0u128; (t.template.1 + t.zero).div_ceil(16).max(1)].into_boxed_slice()).as_mut_ptr() as usize;
    unsafe { std::ptr::copy_nonoverlapping(t.template.0 as *const u8, block as *mut u8, t.template.1) };
    // One slot is used; more than one so that a stray index reads null instead of the next heap block.
    let slots = Box::leak(vec![0usize; 64].into_boxed_slice());
    slots[0] = block;
    let stack = map(STACK, RW)?;
    unsafe { libc::mprotect(stack as *mut _, 4096, libc::PROT_NONE) };
    let teb: &mut Teb = Box::leak(Box::new(unsafe { std::mem::zeroed() }));
    let peb = Box::leak(vec![0usize; 512].into_boxed_slice()).as_ptr() as usize;
    static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
    let at = teb as *mut Teb as usize;
    teb.words[1] = stack + STACK; // StackBase
    teb.words[2] = stack + 4096; // StackLimit: all of it is usable, so stack probes stop at once
    teb.words[6] = at; // Self
    teb.words[8] = std::process::id() as usize;
    teb.words[9] = NEXT_ID.fetch_add(1, Relaxed) * 4; // thread ID
    teb.words[11] = slots.as_ptr() as usize; // ThreadLocalStoragePointer
    teb.words[12] = peb;
    Ok(Context { teb: at, stack_top: stack + STACK - 4096 })
}

/// The calling thread's TEB (only inside the library's calls into `shims`).
fn teb() -> &'static mut Teb {
    let t: usize;
    unsafe {
        std::arch::asm!("mov {}, gs:[0x30]", out(reg) t, options(nostack, readonly, preserves_flags));
        &mut *(t as *mut Teb)
    }
}

const ARCH_SET_GS: c_int = 0x1001;
const ARCH_GET_GS: c_int = 0x1004;

fn enter_on(c: &Context, f: usize, args: &[usize]) -> Option<usize> {
    let mut a = [0usize; 8];
    a[..args.len()].copy_from_slice(args);
    let teb = unsafe { &mut *(c.teb as *mut Teb) };
    unsafe {
        // Signals wait until %gs is the guest's again: its handlers read their thread data there.
        let (mut all, mut old): (libc::sigset_t, libc::sigset_t) = std::mem::zeroed();
        libc::sigfillset(&mut all);
        for s in [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGABRT] {
            libc::sigdelset(&mut all, s);
        }
        libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut old);
        let mut gs = 0usize;
        libc::syscall(libc::SYS_arch_prctl, ARCH_GET_GS, &mut gs);
        libc::syscall(libc::SYS_arch_prctl, ARCH_SET_GS, c.teb);
        let mut gave_up = 0usize;
        let r = enter(f, a.as_ptr(), c.stack_top, &mut teb.bail_rsp, &mut gave_up);
        libc::syscall(libc::SYS_arch_prctl, ARCH_SET_GS, gs);
        libc::pthread_sigmask(libc::SIG_SETMASK, &old, std::ptr::null_mut());
        (gave_up == 0).then_some(r)
    }
}

/// Calls `f` with the win64 ABI on `stack`. The way back is stored in `*bail`; `leave` takes it early and sets
/// `*gave_up`.
#[unsafe(naked)]
unsafe extern "C" fn enter(f: usize, args: *const usize, stack: usize, bail: *mut usize, gave_up: *mut usize) -> usize {
    std::arch::naked_asm!(
        "push rbp", "push rbx", "push r12", "push r13", "push r14", "push r15",
        "push r8",
        "mov [rcx], rsp",
        "mov rbx, rsp",
        "mov rsp, rdx",
        "sub rsp, 64",
        "mov rax, rdi",
        "mov r10, rsi",
        "mov r11, [r10 + 32]", "mov [rsp + 32], r11",
        "mov r11, [r10 + 40]", "mov [rsp + 40], r11",
        "mov r11, [r10 + 48]", "mov [rsp + 48], r11",
        "mov r11, [r10 + 56]", "mov [rsp + 56], r11",
        "mov rcx, [r10]", "mov rdx, [r10 + 8]", "mov r8, [r10 + 16]", "mov r9, [r10 + 24]",
        "call rax",
        "mov rsp, rbx",
        "pop r8",
        "pop r15", "pop r14", "pop r13", "pop r12", "pop rbx", "pop rbp",
        "ret",
    )
}

/// Drops the library's stack and returns from `enter` with `*gave_up` set.
#[unsafe(naked)]
unsafe extern "C" fn leave() -> ! {
    std::arch::naked_asm!(
        "cld",
        "mov rsp, gs:[{bail}]",
        "pop r8",
        "mov qword ptr [r8], 1",
        "xor eax, eax",
        "pop r15", "pop r14", "pop r13", "pop r12", "pop rbx", "pop rbp",
        "ret",
        bail = const TEB_BAIL,
    )
}

/// Gives up on the library: reports why and ends the current call. Only from `shims` (no Rust frame with something to
/// drop may be on the library's stack).
fn bail(why: &str) -> ! {
    if !BROKEN.swap(true, SeqCst) {
        eprintln!("starlight-rt: XeSS: {why}; it is off for this session");
    }
    unsafe { leave() }
}

/// For the crash handler: a fault in the library's own code, or its call of a null function, ends that call like
/// `bail` instead of the process. The thread goes on in `leave`.
pub fn recover(gregs: &mut [i64; 23]) -> bool {
    let rip = gregs[libc::REG_RIP as usize] as usize;
    let at = if rip == 0 { unsafe { *(gregs[libc::REG_RSP as usize] as *const usize) } } else { rip };
    if image_offset(at).is_none() {
        return false;
    }
    if !BROKEN.swap(true, SeqCst) {
        eprintln!("starlight-rt: XeSS: it crashed; it is off for this session");
    }
    gregs[libc::REG_RIP as usize] = leave as *const () as i64;
    true
}

/// Runs `f(arg)` (library code) on a new thread with its own TEB and stack.
fn spawn(f: usize, arg: usize) {
    let run = move || {
        crate::fault::install_altstack(); // Rust's own is too small for a crash report
        let Ok(c) = new_context() else { return };
        if enter_on(&c, attach as *const () as usize, &[2]).is_some() {
            enter_on(&c, f, &[arg]);
        }
        unsafe { libc::munmap((c.stack_top + 4096 - STACK) as *mut _, STACK) };
    };
    if let Err(e) = std::thread::Builder::new().name("xess".into()).spawn(run) {
        bail(&format!("no thread ({e})"));
    }
}

/// Futex wait inside the library's calls: wakes on `wake`, a timeout, or spuriously. Gives up if another of the
/// library's threads did.
fn wait(word: *const u32, value: u32, timeout: Option<std::time::Duration>) {
    let slice = std::time::Duration::from_millis(100);
    let t = timeout.map_or(slice, |t| t.min(slice));
    let ts = libc::timespec { tv_sec: 0, tv_nsec: t.as_nanos() as i64 };
    unsafe { libc::syscall(libc::SYS_futex, word, libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG, value, &ts) };
    if BROKEN.load(Relaxed) {
        unsafe { leave() }
    }
}
fn wake(word: *const u32) {
    unsafe { libc::syscall(libc::SYS_futex, word, libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG, i32::MAX) };
}

// ---- code stubs ------------------------------------------------------------------------------

/// Writes `mov eax, index; mov r10, target; mov r11, via; jmp r11` and returns its address.
fn stub(index: u32, target: usize, via: usize) -> usize {
    /// (next free byte, end) of the current page.
    static PAGE: Mutex<(usize, usize)> = Mutex::new((0, 0));
    let mut code = vec![0xb8];
    code.extend(index.to_le_bytes());
    code.extend([0x49, 0xba]);
    code.extend(target.to_le_bytes());
    code.extend([0x49, 0xbb]);
    code.extend(via.to_le_bytes());
    code.extend([0x41, 0xff, 0xe3]);
    let mut p = PAGE.lock().unwrap();
    if p.0 + 32 > p.1 {
        // ponytail: the page stays writable and executable; stubs are few and made at start-up.
        let at = map(16384, RW | libc::PROT_EXEC).expect("stub page");
        *p = (at, at + 16384);
    }
    let at = p.0;
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len()) };
    p.0 += 32;
    at
}

/// The win64 → System V bridge for host functions with integer and pointer arguments, at most 12 (every Vulkan
/// function XeSS uses): target in r10.
#[unsafe(naked)]
unsafe extern "C" fn to_host() {
    std::arch::naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "push rdi",
        "push rsi",
        "sub rsp, 208", // 48 for stack arguments, 160 for xmm6-15 (callee-saved on Windows only)
        "movups [rsp + 48], xmm6", "movups [rsp + 64], xmm7", "movups [rsp + 80], xmm8", "movups [rsp + 96], xmm9",
        "movups [rsp + 112], xmm10", "movups [rsp + 128], xmm11", "movups [rsp + 144], xmm12", "movups [rsp + 160], xmm13",
        "movups [rsp + 176], xmm14", "movups [rsp + 192], xmm15",
        "mov rdi, rcx", "mov rsi, rdx", "mov rdx, r8", "mov rcx, r9",
        "mov r8, [rbp + 48]", "mov r9, [rbp + 56]",
        "mov rax, [rbp + 64]", "mov [rsp], rax",
        "mov rax, [rbp + 72]", "mov [rsp + 8], rax",
        "mov rax, [rbp + 80]", "mov [rsp + 16], rax",
        "mov rax, [rbp + 88]", "mov [rsp + 24], rax",
        "mov rax, [rbp + 96]", "mov [rsp + 32], rax",
        "mov rax, [rbp + 104]", "mov [rsp + 40], rax",
        "xor eax, eax",
        "call r10",
        "movups xmm6, [rsp + 48]", "movups xmm7, [rsp + 64]", "movups xmm8, [rsp + 80]", "movups xmm9, [rsp + 96]",
        "movups xmm10, [rsp + 112]", "movups xmm11, [rsp + 128]", "movups xmm12, [rsp + 144]", "movups xmm13, [rsp + 160]",
        "movups xmm14, [rsp + 176]", "movups xmm15, [rsp + 192]",
        "add rsp, 208",
        "pop rsi",
        "pop rdi",
        "pop rbp",
        "ret",
    )
}

/// A win64-callable address for a host function (one stub each).
fn host_function(f: usize) -> usize {
    static MADE: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);
    if f == 0 {
        return 0;
    }
    *MADE.lock().unwrap().get_or_insert_default().entry(f).or_insert_with(|| stub(0, f, to_host as *const () as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bridge, `enter` and `leave`, without the library.
    #[test]
    fn calls_cross_the_abi_both_ways() {
        extern "C" fn host(a: usize, b: usize, c: usize, d: usize, e: usize, f: usize, g: usize, h: usize) -> usize {
            [a, b, c, d, e, f, g, h].iter().fold(0, |n, v| n * 10 + v)
        }
        static HOST: AtomicUsize = AtomicUsize::new(0);
        extern "win64" fn guest(a: usize, b: usize, c: usize, d: usize, e: usize, f: usize, g: usize, h: usize) -> usize {
            let call: extern "win64" fn(usize, usize, usize, usize, usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(HOST.load(Relaxed)) };
            call(a, b, c, d, e, f, g, h) + teb().words[9]
        }
        extern "win64" fn give_up() {
            unsafe { leave() }
        }
        HOST.store(host_function(host as *const () as usize), Relaxed);
        let _ = TLS.set(Tls { template: (HOST.as_ptr() as usize, 0), zero: 0, callbacks: 0, entry: 0, base: 0 });
        let c = new_context().unwrap();
        let id = unsafe { (*(c.teb as *const Teb)).words[9] };
        assert_eq!(enter_on(&c, guest as *const () as usize, &[1, 2, 3, 4, 5, 6, 7, 8]), Some(12345678 + id));
        assert_eq!(enter_on(&c, give_up as *const () as usize, &[]), None);
        assert_eq!(enter_on(&c, guest as *const () as usize, &[0, 0, 0, 0, 0, 0, 0, 9]), Some(9 + id));
        assert!(headers(b"MZ").is_err());
    }
}

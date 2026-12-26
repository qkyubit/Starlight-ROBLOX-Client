//! Crash diagnostics. Unresolved imports point into a PROT_NONE "poison" region, one
//! 16-byte slot per symbol, so calling one or reading through one faults; the SIGSEGV
//! handler names the symbol and prints a frame-pointer backtrace in guest addresses.
//!
//! With STARLIGHT_UNRESOLVED=log, an unresolved *call* is logged once and returns 0 instead,
//! to map every missing import in one run (the guest may misbehave on those zeros).

use std::fmt::Write as _;
use std::sync::OnceLock;

const SLOT: usize = 16;

struct Poison {
    base: usize,
    names: Vec<String>,
    logged: Vec<std::sync::atomic::AtomicBool>,
    log_only: bool,
}

struct Guest {
    /// Guest vmaddr = host address - slide, inside [lo, hi) host range.
    slide: u64,
    lo: usize,
    hi: usize,
}

static POISON: OnceLock<Poison> = OnceLock::new();
static GUEST: OnceLock<Guest> = OnceLock::new();

/// Collects unresolved symbols during binding; `finish` maps the region.
#[derive(Default)]
pub struct PoisonBuilder {
    names: Vec<String>,
    index: std::collections::HashMap<String, usize>,
}

impl PoisonBuilder {
    /// Slot index for `name`; the address is known only after `finish`.
    pub fn slot(&mut self, name: String) -> usize {
        let next = self.names.len();
        *self.index.entry(name.clone()).or_insert_with(|| {
            self.names.push(name);
            next
        })
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Reserves the region and returns its base; slot `i` lives at `base + i * 16`.
    pub fn finish(self) -> usize {
        let size = (self.names.len().max(1) * SLOT).next_multiple_of(4096);
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        assert!(base != libc::MAP_FAILED, "poison region mmap failed");
        let base = base as usize;
        let logged = self.names.iter().map(|_| Default::default()).collect();
        let log_only = std::env::var("STARLIGHT_UNRESOLVED").is_ok_and(|v| v == "log");
        let _ = POISON.set(Poison { base, names: self.names, logged, log_only });
        base
    }
}

pub fn slot_address(base: usize, index: usize) -> usize {
    base + index * SLOT
}

pub fn set_guest(slide: u64, lo: usize, hi: usize) {
    let _ = GUEST.set(Guest { slide, lo, hi });
}

/// Fixed-size formatter: the handler must not allocate.
struct Buf {
    bytes: [u8; 4096],
    len: usize,
}

impl std::fmt::Write for Buf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let n = s.len().min(self.bytes.len() - self.len);
        self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

fn describe(buf: &mut Buf, addr: usize) {
    match GUEST.get() {
        Some(g) if (g.lo..g.hi).contains(&addr) => {
            let _ = write!(buf, "{:#x} (guest)", addr as u64 - g.slide);
        }
        _ => {
            if let Some((name, offset)) = crate::shims::mach::image_offset(addr) {
                let _ = write!(buf, "{addr:#x} ({name}+{offset:#x})");
                return;
            }
            if let Some(offset) = crate::pe::image_offset(addr) {
                let _ = write!(buf, "{addr:#x} (libxess.dll+{offset:#x})");
                return;
            }
            // Host code: shared object and nearest exported symbol.
            let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
            if unsafe { libc::dladdr(addr as *const _, &mut info) } != 0 && !info.dli_fname.is_null() {
                let file = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }.to_bytes();
                let file = file.rsplit(|&b| b == b'/').next().unwrap_or(file);
                let _ = write!(buf, "{addr:#x} ({}", String::from_utf8_lossy(file));
                if !info.dli_sname.is_null() {
                    let sym = unsafe { std::ffi::CStr::from_ptr(info.dli_sname) }.to_string_lossy();
                    let _ = write!(buf, "!{sym}+{:#x}", addr - info.dli_saddr as usize);
                } else {
                    let _ = write!(buf, "+{:#x}", addr - info.dli_fbase as usize);
                }
                let _ = write!(buf, ")");
            } else {
                let _ = write!(buf, "{addr:#x} (host)");
            }
        }
    }
}

fn poisoned(addr: usize) -> Option<&'static str> {
    let p = POISON.get()?;
    let i = addr.checked_sub(p.base)? / SLOT;
    p.names.get(i).map(String::as_str)
}

/// Log mode: report the first call of an unresolved import, then return 0 to its caller.
unsafe fn log_and_return(rip: usize, gregs: &mut [libc::greg_t; 23]) -> bool {
    let Some(p) = POISON.get().filter(|p| p.log_only) else { return false };
    let Some(i) = rip.checked_sub(p.base).map(|o| o / SLOT).filter(|&i| i < p.names.len()) else { return false };
    let rsp = gregs[libc::REG_RSP as usize] as usize;
    let ret = unsafe { *(rsp as *const usize) };
    if !p.logged[i].swap(true, std::sync::atomic::Ordering::Relaxed) {
        let mut buf = Buf { bytes: [0; 4096], len: 0 };
        let _ = write!(buf, "unresolved {} from ", p.names[i]);
        describe(&mut buf, ret);
        let _ = writeln!(buf);
        unsafe { libc::write(2, buf.bytes.as_ptr().cast(), buf.len) };
    }
    gregs[libc::REG_RIP as usize] = ret as i64;
    gregs[libc::REG_RSP as usize] = (rsp + 8) as i64;
    gregs[libc::REG_RAX as usize] = 0;
    gregs[libc::REG_RDX as usize] = 0;
    true
}

extern "C" fn on_fault(sig: libc::c_int, info: *mut libc::siginfo_t, ctx: *mut libc::c_void) {
    let mut buf = Buf { bytes: [0; 4096], len: 0 };
    unsafe {
        let addr = (*info).si_addr() as usize;
        let gregs = &mut (*(ctx as *mut libc::ucontext_t)).uc_mcontext.gregs;
        let rip = gregs[libc::REG_RIP as usize] as usize;
        if sig == libc::SIGSEGV && log_and_return(rip, gregs) {
            return;
        }
        let mut rbp = gregs[libc::REG_RBP as usize] as usize;
        let rsp = gregs[libc::REG_RSP as usize] as usize;

        let _ = write!(buf, "\nstarlight-rt: signal {sig}");
        if let Some(name) = poisoned(rip) {
            // Called an unresolved import: the return address is at [rsp].
            let _ = write!(buf, ": unresolved call {name}\n  from ");
            describe(&mut buf, *(rsp as *const usize));
        } else if let Some(name) = poisoned(addr) {
            let _ = write!(buf, ": unresolved data {name}\n  at ");
            describe(&mut buf, rip);
        } else {
            let _ = write!(buf, ": fault address ");
            describe(&mut buf, addr);
            let _ = write!(buf, "\n  at ");
            describe(&mut buf, rip);
            // A fault in host code is usually a leaf libc routine called by the guest: its
            // caller's return address is still at [rsp], and the arguments are in registers.
            if !GUEST.get().is_some_and(|g| (g.lo..g.hi).contains(&rip)) {
                let r = |i: libc::c_int| gregs[i as usize] as usize;
                let _ = write!(
                    buf,
                    "\n  rdi {:#x} rsi {:#x} rdx {:#x} rcx {:#x}\n  [rsp] ",
                    r(libc::REG_RDI), r(libc::REG_RSI), r(libc::REG_RDX), r(libc::REG_RCX)
                );
                describe(&mut buf, *(rsp as *const usize));
            }
        }
        let _ = write!(buf, "\n  backtrace (frame pointers):");
        // Frames live above the interrupted rsp and grow upward; code that uses rbp as a
        // general register (the protector does) ends the walk.
        let mut floor = rsp;
        for _ in 0..24 {
            if !rbp.is_multiple_of(8) || rbp < floor || rbp >= rsp + (8 << 20) {
                break;
            }
            let ret = *((rbp + 8) as *const usize);
            let _ = write!(buf, "\n    ");
            describe(&mut buf, ret);
            floor = rbp + 16;
            rbp = *(rbp as *const usize);
        }
        // Frame pointers often stop early (rbp used as a general register, or a jump to a bad
        // address): list words on the stack that point into guest code, a likely call chain.
        if let Some(g) = GUEST.get() {
            let _ = write!(buf, "\n  guest code addresses on the stack:");
            let mut found = 0;
            for i in 0..2048 {
                let at = rsp + i * 8;
                // Stop at the end of readable stack: process_vm_readv fails (EFAULT) on unmapped and
                // PROT_NONE guard pages, where a plain read would fault inside this handler.
                let mut word = 0usize;
                let local = libc::iovec { iov_base: (&mut word as *mut usize).cast(), iov_len: 8 };
                let remote = libc::iovec { iov_base: at as *mut libc::c_void, iov_len: 8 };
                if libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) != 8 {
                    break;
                }
                // __TEXT of RobloxPlayer: link addresses 0x1_0000_0000..0x1_02a0_0000.
                let text = (0x1_0000_1000 + g.slide as usize)..(0x1_02a0_0000 + g.slide as usize);
                if (g.lo..g.hi).contains(&word) && text.contains(&word) && found < 16 {
                    let _ = write!(buf, "\n    [rsp+{:#x}] ", i * 8);
                    describe(&mut buf, word);
                    found += 1;
                }
            }
        }
        let _ = writeln!(buf);
        libc::write(2, buf.bytes.as_ptr().cast(), buf.len);
        if crate::pe::recover(gregs) {
            return;
        }
        libc::_exit(128 + sig);
    }
}

/// Roblox's code says `RBXCRASH: …` when it finds a fault of its own, waits some seconds for a crash reporter that is not there and
/// then stops itself with a trap.
/// This says who called, with `STARLIGHT_DEBUG_CRASH=1`.
#[cfg(feature = "dev")]
#[unsafe(naked)]
pub extern "C" fn watched_fwrite() {
    std::arch::naked_asm!("mov r8, rbp", "jmp {}", sym fwrite_from)
}
#[cfg(feature = "dev")]
extern "C" fn fwrite_from(data: *const u8, size: usize, n: usize, file: *mut libc::FILE, mut rbp: usize) -> usize {
    unsafe {
        if size * n > 8 && std::slice::from_raw_parts(data, 8) == b"RBXCRASH" {
            let mut buf = Buf { bytes: [0; 4096], len: 0 };
            let floor = &rbp as *const usize as usize;
            for _ in 0..60 {
                if !rbp.is_multiple_of(8) || rbp < floor || rbp > floor + (8 << 20) {
                    break;
                }
                let _ = write!(buf, "\n    ");
                describe(&mut buf, *((rbp + 8) as *const usize));
                rbp = *(rbp as *const usize);
            }
            let _ = writeln!(buf);
            libc::write(2, buf.bytes.as_ptr().cast(), buf.len);
        }
        libc::fwrite(data.cast(), size, n, file)
    }
}

/// Gives the calling thread an alternate signal stack, so faults report even on overflow.
pub fn install_altstack() {
    unsafe {
        const ALT: usize = 64 * 1024;
        let stack = libc::mmap(
            std::ptr::null_mut(),
            ALT,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        let ss = libc::stack_t { ss_sp: stack, ss_flags: 0, ss_size: ALT };
        libc::sigaltstack(&ss, std::ptr::null_mut());
    }
}

/// Installs the SIGSEGV/SIGBUS/SIGILL/SIGTRAP handler (process-wide) and this thread's alt-stack.
pub fn install() {
    install_altstack();
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_fault as *const () as usize;
        sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        for sig in [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGTRAP] {
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
}

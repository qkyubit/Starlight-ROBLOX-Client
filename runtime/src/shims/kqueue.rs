//! kqueue/kevent on epoll. Roblox runs a network event loop on a kqueue: EVFILT_READ/WRITE on
//! sockets and EVFILT_USER to wake the loop from other threads. A kqueue is an epoll descriptor plus
//! a side table of registrations; user events go through one eventfd per kqueue.

use super::fix_errno;
use std::collections::HashMap;
use std::ffi::c_int;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EVFILT_READ: i16 = -1;
const EVFILT_WRITE: i16 = -2;
const EVFILT_PROC: i16 = -5;
const EVFILT_USER: i16 = -10;
const EV_ADD: u16 = 0x1;
const EV_DELETE: u16 = 0x2;
const EV_DISABLE: u16 = 0x8;
const EV_ONESHOT: u16 = 0x10;
const EV_CLEAR: u16 = 0x20;
const EV_RECEIPT: u16 = 0x40;
const EV_DISPATCH: u16 = 0x80;
const EV_ERROR: u16 = 0x4000;
const EV_EOF: u16 = 0x8000;
const NOTE_TRIGGER: u32 = 0x0100_0000;
const NOTE_FFLAGSMASK: u32 = 0x00ff_ffff;
const NOTE_FFAND: u32 = 0x4000_0000;
const NOTE_FFOR: u32 = 0x8000_0000;
const NOTE_FFCOPY: u32 = 0xc000_0000;
/// The epoll key of a kqueue's eventfd (descriptors use their own number).
const USER_KEY: u64 = u64::MAX;
/// Marks the epoll key of a watched process (its number in the low bits).
const PROC_KEY: u64 = 1 << 40;
const NOTE_EXIT: u32 = 0x8000_0000;

/// Darwin `struct kevent` (64-bit).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct KEvent {
    ident: u64,
    filter: i16,
    flags: u16,
    fflags: u32,
    data: i64,
    udata: u64,
}

struct Reg {
    flags: u16,
    fflags: u32,
    udata: u64,
    enabled: bool,
    fired: bool,
}

struct Kq {
    regs: HashMap<(u64, i16), Reg>,
    user: c_int,
    /// Processes whose end is waited for: a pidfd and the caller's data.
    procs: HashMap<u64, (c_int, u64)>,
}
impl Drop for Kq {
    fn drop(&mut self) {
        self.procs.values().for_each(|p| unsafe { libc::close(p.0); });
        unsafe { libc::close(self.user) };
    }
}

// ponytail: a table entry outlives close(kq) until kqueue() reuses the number.
static KQS: Mutex<Option<HashMap<c_int, Arc<Mutex<Kq>>>>> = Mutex::new(None);

/// A duplicated descriptor is the same kqueue (tokio waits on one and registers through the other).
pub fn duplicated(old: c_int, new: c_int) {
    if let Some(kqs) = KQS.lock().unwrap().as_mut()
        && let Some(kq) = kqs.get(&old).cloned()
    {
        kqs.insert(new, kq);
    }
}

fn errno() -> c_int {
    unsafe { *libc::__errno_location() }
}
fn fail(e: c_int) -> c_int {
    unsafe { *libc::__errno_location() = e };
    fix_errno();
    -1
}

pub extern "C" fn kqueue() -> c_int {
    let ep = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
    if ep < 0 {
        return fail(errno());
    }
    let user = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    let mut ev = libc::epoll_event { events: libc::EPOLLIN as u32, u64: USER_KEY };
    unsafe { libc::epoll_ctl(ep, libc::EPOLL_CTL_ADD, user, &mut ev) };
    KQS.lock().unwrap().get_or_insert_with(HashMap::new).insert(ep, Arc::new(Mutex::new(Kq { regs: HashMap::new(), user, procs: HashMap::new() })));
    ep
}

/// Points the epoll registration of descriptor `fd` at the union of its enabled filters.
/// Edge-triggered when every filter on it asked for EV_CLEAR.
fn sync_fd(ep: c_int, kq: &Kq, fd: u64) -> Result<(), c_int> {
    let (mut events, mut all_clear) = (0u32, true);
    for (filter, bits) in [(EVFILT_READ, libc::EPOLLIN | libc::EPOLLRDHUP), (EVFILT_WRITE, libc::EPOLLOUT)] {
        if let Some(r) = kq.regs.get(&(fd, filter)).filter(|r| r.enabled) {
            events |= bits as u32;
            all_clear &= r.flags & EV_CLEAR != 0;
        }
    }
    let fd = fd as c_int;
    if events == 0 {
        unsafe { libc::epoll_ctl(ep, libc::EPOLL_CTL_DEL, fd, std::ptr::null_mut()) };
        return Ok(());
    }
    if all_clear {
        events |= libc::EPOLLET as u32;
    }
    let mut ev = libc::epoll_event { events, u64: fd as u64 };
    if unsafe { libc::epoll_ctl(ep, libc::EPOLL_CTL_MOD, fd, &mut ev) } == 0 {
        return Ok(());
    }
    // Not registered yet (or the descriptor was closed and its number reused).
    if unsafe { libc::epoll_ctl(ep, libc::EPOLL_CTL_ADD, fd, &mut ev) } == 0 { Ok(()) } else { Err(errno()) }
}

/// EVFILT_PROC, for the end of a process only (NOTE_EXIT, what libuv waits for).
fn watch_process(ep: c_int, kq: &mut Kq, c: &KEvent) -> Result<(), c_int> {
    if c.flags & EV_DELETE != 0 {
        let (fd, _) = kq.procs.remove(&c.ident).ok_or(libc::ENOENT)?;
        unsafe { libc::close(fd) }; // (which takes it out of epoll)
        return Ok(());
    }
    if c.fflags & NOTE_EXIT == 0 {
        return Err(libc::EINVAL);
    }
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, c.ident as c_int, 0) } as c_int;
    if fd < 0 {
        return Err(errno());
    }
    let mut ev = libc::epoll_event { events: libc::EPOLLIN as u32, u64: PROC_KEY | c.ident };
    unsafe { libc::epoll_ctl(ep, libc::EPOLL_CTL_ADD, fd, &mut ev) };
    if let Some((old, _)) = kq.procs.insert(c.ident, (fd, c.udata)) {
        unsafe { libc::close(old) };
    }
    Ok(())
}

fn apply(ep: c_int, kq: &mut Kq, c: &KEvent) -> Result<(), c_int> {
    let key = (c.ident, c.filter);
    if c.filter == EVFILT_PROC {
        return watch_process(ep, kq, c);
    }
    if !matches!(c.filter, EVFILT_READ | EVFILT_WRITE | EVFILT_USER) {
        return Err(libc::EINVAL);
    }
    if c.flags & EV_DELETE != 0 {
        kq.regs.remove(&key).ok_or(libc::ENOENT)?;
    } else {
        if c.flags & EV_ADD != 0 {
            let r = kq.regs.entry(key).or_insert(Reg { flags: 0, fflags: 0, udata: 0, enabled: true, fired: false });
            r.flags = c.flags;
            r.udata = c.udata;
        }
        let r = kq.regs.get_mut(&key).ok_or(libc::ENOENT)?;
        r.enabled = c.flags & EV_DISABLE == 0;
        if c.filter == EVFILT_USER {
            let v = c.fflags & NOTE_FFLAGSMASK;
            match c.fflags & NOTE_FFCOPY {
                NOTE_FFAND => r.fflags &= v,
                NOTE_FFOR => r.fflags |= v,
                NOTE_FFCOPY => r.fflags = v,
                _ => {}
            }
            if c.fflags & NOTE_TRIGGER != 0 {
                r.fired = true;
                unsafe { libc::eventfd_write(kq.user, 1) };
            }
            return Ok(());
        }
    }
    if c.filter == EVFILT_USER {
        return Ok(());
    }
    let r = sync_fd(ep, kq, c.ident);
    if r.is_err() && c.flags & EV_ADD != 0 {
        kq.regs.remove(&key);
    }
    r
}

/// Turns one epoll result into kevents (up to two for a descriptor), honouring ONESHOT/DISPATCH/CLEAR.
fn collect(ep: c_int, kq: &mut Kq, e: &libc::epoll_event, out: &mut Vec<KEvent>, cap: usize) {
    let mut emitted = Vec::new();
    if e.u64 != USER_KEY && e.u64 & PROC_KEY != 0 {
        if out.len() < cap
            && let Some((fd, udata)) = kq.procs.remove(&(e.u64 & !PROC_KEY))
        {
            unsafe { libc::close(fd) };
            out.push(KEvent { ident: e.u64 & !PROC_KEY, filter: EVFILT_PROC, flags: EV_ONESHOT | EV_EOF, fflags: NOTE_EXIT, data: 0, udata });
        }
        return;
    }
    if e.u64 == USER_KEY {
        let mut n = 0u64;
        unsafe { libc::eventfd_read(kq.user, &mut n) };
        let mut still_fired = false;
        for (&(ident, filter), r) in kq.regs.iter_mut().filter(|(k, _)| k.1 == EVFILT_USER) {
            if r.enabled && r.fired && out.len() + emitted.len() < cap {
                emitted.push((KEvent { ident, filter, flags: r.flags & (EV_CLEAR | EV_ONESHOT | EV_DISPATCH), fflags: r.fflags, data: 0, udata: r.udata }, r.flags));
                if r.flags & EV_CLEAR != 0 {
                    r.fired = false;
                    r.fflags = 0;
                }
            }
            still_fired |= r.enabled && r.fired;
        }
        if still_fired {
            // Level-triggered user events stay pending.
            unsafe { libc::eventfd_write(kq.user, 1) };
        }
    } else {
        let fd = e.u64;
        let ev = e.events as c_int;
        let err = ev & libc::EPOLLERR != 0;
        let hup = ev & (libc::EPOLLHUP | libc::EPOLLRDHUP) != 0;
        let mut so_error = 0;
        if err {
            let mut len = 4 as libc::socklen_t;
            unsafe { libc::getsockopt(fd as c_int, libc::SOL_SOCKET, libc::SO_ERROR, (&raw mut so_error).cast(), &mut len) };
            so_error = super::to_mac(so_error);
        }
        for (filter, ready) in [(EVFILT_READ, ev & libc::EPOLLIN != 0 || hup || err), (EVFILT_WRITE, ev & libc::EPOLLOUT != 0 || err || ev & libc::EPOLLHUP != 0)] {
            let Some(r) = kq.regs.get(&(fd, filter)).filter(|r| r.enabled && ready) else { continue };
            if out.len() + emitted.len() >= cap {
                break;
            }
            let data = if filter == EVFILT_READ {
                let mut n: c_int = 0;
                unsafe { libc::ioctl(fd as c_int, libc::FIONREAD, &mut n) };
                n as i64
            } else {
                65536 // ponytail: nominal send space; SIOCOUTQ against SO_SNDBUF if a caller sizes writes by it
            };
            let eof = if filter == EVFILT_READ { hup } else { ev & libc::EPOLLHUP != 0 || err };
            let flags = (r.flags & (EV_CLEAR | EV_ONESHOT | EV_DISPATCH)) | if eof { EV_EOF } else { 0 };
            emitted.push((KEvent { ident: fd, filter, flags, fflags: if eof { so_error as u32 } else { 0 }, data, udata: r.udata }, r.flags));
        }
    }
    let mut resync = false;
    for (k, flags) in emitted {
        if flags & EV_ONESHOT != 0 {
            kq.regs.remove(&(k.ident, k.filter));
            resync = true;
        } else if flags & EV_DISPATCH != 0 {
            if let Some(r) = kq.regs.get_mut(&(k.ident, k.filter)) {
                r.enabled = false;
            }
            resync = true;
        }
        out.push(k);
    }
    if resync && e.u64 != USER_KEY {
        let _ = sync_fd(ep, kq, e.u64);
    }
}

pub extern "C" fn kevent(ep: c_int, changes: *const KEvent, nchanges: c_int, events: *mut KEvent, nevents: c_int, timeout: *const libc::timespec) -> c_int {
    let cap = nevents.max(0) as usize;
    let mut out = Vec::with_capacity(cap.min(256));
    let Some(shared) = KQS.lock().unwrap().as_ref().and_then(|m| m.get(&ep).cloned()) else { return fail(libc::EBADF) };
    {
        let kq = &mut *shared.lock().unwrap();
        let changes = if nchanges > 0 { unsafe { std::slice::from_raw_parts(changes, nchanges as usize) } } else { &[] };
        for c in changes {
            let r = apply(ep, kq, c);
            if r.is_err() || c.flags & EV_RECEIPT != 0 {
                if out.len() < cap {
                    out.push(KEvent { flags: EV_ERROR, data: r.err().map_or(0, |e| super::to_mac(e) as i64), ..*c });
                } else if let Err(e) = r {
                    return fail(e);
                }
            }
        }
    }
    if !out.is_empty() || cap == 0 {
        return write_out(events, &out);
    }
    let deadline = (!timeout.is_null()).then(|| {
        let t = unsafe { &*timeout };
        Instant::now() + Duration::new(t.tv_sec.max(0) as u64, t.tv_nsec.clamp(0, 999_999_999) as u32)
    });
    let mut buf = vec![libc::epoll_event { events: 0, u64: 0 }; cap.div_ceil(2).clamp(1, 512)];
    loop {
        // epoll_pwait2 takes nanoseconds: epoll_wait's whole milliseconds would add up to 1 ms to
        // every short timer of Roblox's network loop (pacing, acks).
        let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        let ts = left.map(|l| libc::timespec { tv_sec: l.as_secs() as libc::time_t, tv_nsec: l.subsec_nanos() as _ });
        let n = unsafe { libc::epoll_pwait2(ep, buf.as_mut_ptr(), buf.len() as c_int, ts.as_ref().map_or(std::ptr::null(), |t| t as *const _), std::ptr::null()) };
        if n < 0 {
            return fail(errno());
        }
        let kq = &mut *shared.lock().unwrap();
        for e in &buf[..n as usize] {
            collect(ep, kq, e, &mut out, cap);
        }
        // Stale wakeups (a closed descriptor, a drained user event) yield nothing: keep waiting.
        if !out.is_empty() || left.is_some_and(|l| l.is_zero()) {
            return write_out(events, &out);
        }
    }
}

fn write_out(events: *mut KEvent, out: &[KEvent]) -> c_int {
    if !out.is_empty() {
        unsafe { std::ptr::copy_nonoverlapping(out.as_ptr(), events, out.len()) };
    }
    out.len() as c_int
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_and_read_events() {
        assert_eq!(std::mem::size_of::<KEvent>(), 32);
        let kq = kqueue();
        let zero = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        let mut out = [KEvent::default(); 4];
        // The same kqueue through a duplicate of its descriptor.
        let copy = unsafe { libc::dup(kq) };
        duplicated(kq, copy);
        let wake = KEvent { ident: 9, filter: EVFILT_USER, flags: EV_ADD | EV_CLEAR, fflags: NOTE_TRIGGER, ..Default::default() };
        assert_eq!(kevent(copy, &wake, 1, std::ptr::null_mut(), 0, std::ptr::null()), 0);
        let mut got = [KEvent::default(); 2];
        let now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        assert_eq!(kevent(kq, std::ptr::null(), 0, got.as_mut_ptr(), 2, &now), 1);
        assert_eq!(got[0].ident, 9);
        // EVFILT_USER: add with EV_CLEAR, trigger, receive once.
        let add = KEvent { ident: 7, filter: EVFILT_USER, flags: EV_ADD | EV_CLEAR, udata: 99, ..Default::default() };
        assert_eq!(kevent(kq, &add, 1, out.as_mut_ptr(), 0, &zero), 0);
        let trig = KEvent { ident: 7, filter: EVFILT_USER, fflags: NOTE_TRIGGER, ..Default::default() };
        assert_eq!(kevent(kq, &trig, 1, out.as_mut_ptr(), 4, &zero), 1);
        assert_eq!((out[0].ident, out[0].filter, out[0].udata), (7, EVFILT_USER, 99));
        assert_eq!(kevent(kq, std::ptr::null(), 0, out.as_mut_ptr(), 4, &zero), 0, "EV_CLEAR resets it");
        // EVFILT_READ on a pipe: quiet until written, then reports the byte count.
        let mut p = [0; 2];
        unsafe { libc::pipe(p.as_mut_ptr()) };
        let rd = KEvent { ident: p[0] as u64, filter: EVFILT_READ, flags: EV_ADD, udata: 5, ..Default::default() };
        assert_eq!(kevent(kq, &rd, 1, out.as_mut_ptr(), 4, &zero), 0);
        unsafe { libc::write(p[1], b"abc".as_ptr().cast(), 3) };
        assert_eq!(kevent(kq, std::ptr::null(), 0, out.as_mut_ptr(), 4, &zero), 1);
        assert_eq!((out[0].filter, out[0].data, out[0].udata), (EVFILT_READ, 3, 5));
        // Unknown descriptor: an EV_ERROR receipt with Darwin ENOENT.
        let bad = KEvent { ident: 12345, filter: EVFILT_READ, flags: EV_DELETE, ..Default::default() };
        assert_eq!(kevent(kq, &bad, 1, out.as_mut_ptr(), 4, &zero), 1);
        assert_eq!((out[0].flags, out[0].data), (EV_ERROR, 2));
        unsafe { libc::close(p[0]); libc::close(p[1]); libc::close(kq) };
    }
}

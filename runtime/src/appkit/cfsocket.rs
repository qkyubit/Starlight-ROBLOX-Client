//! CFSocket: tells the main run loop when a socket can be read or written (Qt's socket notifiers). One thread watches them all
//! and only signals; each kind is reported once and then waits until it is enabled again, which is how Qt uses it.

use super::runloop;
use crate::objc::*;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use std::sync::{Mutex, OnceLock};

const READ: u32 = 1;
const WRITE: u32 = 8;

struct Socket {
    fd: i32,
    call: extern "C" fn(Id, usize, Id, usize, usize),
    info: usize,
    enabled: AtomicU32,
    ready: AtomicU32,
    source: Id,
    valid: AtomicBool,
}
/// The valid ones (not retained: `invalidate` takes them out).
static SOCKETS: Mutex<Vec<Id>> = Mutex::new(Vec::new());

fn watcher() -> i32 {
    static EPOLL: OnceLock<i32> = OnceLock::new();
    *EPOLL.get_or_init(|| {
        let ep = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        std::thread::Builder::new().name("sockets".into()).spawn(move || watch(ep)).unwrap();
        ep
    })
}
fn watch(ep: i32) {
    let mut events = [libc::epoll_event { events: 0, u64: 0 }; 32];
    loop {
        let n = unsafe { libc::epoll_wait(ep, events.as_mut_ptr(), 32, -1) };
        for e in &events[..n.max(0) as usize] {
            let (bits, obj) = (e.events, e.u64 as Id);
            let sockets = SOCKETS.lock().unwrap();
            let Some(s) = sockets.contains(&obj).then(|| state::<Socket>(obj)).flatten() else { continue };
            let gone = bits & (libc::EPOLLERR | libc::EPOLLHUP) as u32 != 0;
            let mut ready = 0;
            if gone || bits & libc::EPOLLIN as u32 != 0 {
                ready |= READ;
            }
            if gone || bits & libc::EPOLLOUT as u32 != 0 {
                ready |= WRITE;
            }
            s.ready.fetch_or(ready, AcqRel);
            runloop::cf_source_signal(s.source);
            drop(sockets);
            runloop::wake_main();
        }
    }
}
/// Watches for what is enabled, for one report.
fn arm(obj: Id, s: &Socket) {
    let enabled = s.enabled.load(Acquire);
    let bits = if enabled & READ != 0 { libc::EPOLLIN } else { 0 } | if enabled & WRITE != 0 { libc::EPOLLOUT } else { 0 };
    let mut e = libc::epoll_event { events: (bits | libc::EPOLLONESHOT) as u32, u64: obj as u64 };
    if !s.valid.load(Acquire) || s.source == 0 {
        return;
    }
    unsafe {
        if bits == 0 {
            libc::epoll_ctl(watcher(), libc::EPOLL_CTL_DEL, s.fd, &mut e);
        } else if libc::epoll_ctl(watcher(), libc::EPOLL_CTL_MOD, s.fd, &mut e) < 0 {
            libc::epoll_ctl(watcher(), libc::EPOLL_CTL_ADD, s.fd, &mut e);
        }
    }
}
extern "C" fn perform(obj: usize) {
    retain(obj);
    for kind in [READ, WRITE] {
        let Some(s) = state::<Socket>(obj).filter(|s| s.valid.load(Acquire)) else { break };
        if s.ready.fetch_and(!kind, AcqRel) & s.enabled.load(Acquire) & kind != 0 {
            s.enabled.fetch_and(!kind, AcqRel);
            (s.call)(obj, kind as usize, 0, 0, s.info);
        }
    }
    if let Some(s) = state::<Socket>(obj).filter(|s| s.enabled.load(Acquire) != 0) {
        arm(obj, s);
    }
    release(obj);
}

extern "C" fn create(_a: usize, fd: i32, kinds: usize, call: extern "C" fn(Id, usize, Id, usize, usize), context: *const usize) -> Id {
    let obj = create_instance(class_named("NSObject").unwrap());
    let info = if context.is_null() { 0 } else { unsafe { *context.add(1) } };
    let enabled = AtomicU32::new(kinds as u32 & (READ | WRITE));
    set_state(obj, Socket { fd, call, info, enabled, ready: AtomicU32::new(0), source: 0, valid: AtomicBool::new(true) });
    SOCKETS.lock().unwrap().push(obj);
    obj
}
extern "C" fn create_source(_a: usize, obj: Id, _order: isize) -> Id {
    let Some(s) = state::<Socket>(obj) else { return 0 };
    if s.source == 0 {
        let mut context = [0usize; 10];
        (context[1], context[9]) = (obj, perform as *const () as usize);
        s.source = runloop::cf_source_create(0, 0, context.as_ptr());
        arm(obj, s);
    }
    retain(s.source)
}
extern "C" fn enable(obj: Id, kinds: usize) {
    if let Some(s) = state::<Socket>(obj) {
        s.enabled.fetch_or(kinds as u32 & (READ | WRITE), AcqRel);
        arm(obj, s);
    }
}
extern "C" fn disable(obj: Id, kinds: usize) {
    if let Some(s) = state::<Socket>(obj) {
        s.enabled.fetch_and(!(kinds as u32), AcqRel);
        arm(obj, s);
    }
}
extern "C" fn is_valid(obj: Id) -> bool {
    state::<Socket>(obj).is_some_and(|s| s.valid.load(Acquire))
}
/// The descriptor stays open: Qt asks for that, and it is Qt's own.
extern "C" fn invalidate(obj: Id) {
    let Some(s) = state::<Socket>(obj).filter(|s| s.valid.load(Acquire)) else { return };
    s.enabled.store(0, Release);
    arm(obj, s);
    s.valid.store(false, Release);
    let mut sockets = SOCKETS.lock().unwrap();
    sockets.retain(|&x| x != obj);
    let source = std::mem::take(&mut s.source);
    drop(sockets);
    if source != 0 {
        runloop::cf_source_invalidate(source);
        release(source);
    }
}
extern "C" fn native(obj: Id) -> i32 {
    state::<Socket>(obj).map_or(-1, |s| s.fd)
}
extern "C" fn flags(_obj: Id) -> usize {
    0
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    vec![
        ("_CFSocketCreateWithNative", create as *const () as usize),
        ("_CFSocketCreateRunLoopSource", create_source as *const () as usize),
        ("_CFSocketEnableCallBacks", enable as *const () as usize),
        ("_CFSocketDisableCallBacks", disable as *const () as usize),
        ("_CFSocketIsValid", is_valid as *const () as usize),
        ("_CFSocketInvalidate", invalidate as *const () as usize),
        ("_CFSocketGetNative", native as *const () as usize),
        ("_CFSocketGetSocketFlags", flags as *const () as usize),
        ("_CFSocketSetSocketFlags", flags as *const () as usize),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsRawFd;

    static SEEN: AtomicU32 = AtomicU32::new(0);
    extern "C" fn count(_s: Id, kind: usize, _address: Id, _data: usize, info: usize) {
        assert_eq!(info, 77);
        SEEN.fetch_add(kind as u32, AcqRel);
    }

    /// A report comes once, and again only after `enable`.
    #[test]
    fn one_report_each_time() {
        crate::objc::foundation::init();
        let (mut a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        let context = [0usize, 77, 0, 0, 0];
        let s = create(0, b.as_raw_fd(), READ as usize, count, context.as_ptr());
        let source = create_source(0, s, 0);
        a.write_all(b"x").unwrap();
        let ready = || {
            (0..200).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(5));
                state::<Socket>(s).unwrap().ready.load(Acquire) != 0
            })
        };
        assert!(ready());
        perform(s);
        perform(s);
        assert_eq!(SEEN.load(Acquire), READ);
        enable(s, READ as usize);
        assert!(ready(), "still unread");
        perform(s);
        assert_eq!(SEEN.load(Acquire), 2 * READ);
        invalidate(s);
        assert!(!is_valid(s));
        release(source);
    }
}

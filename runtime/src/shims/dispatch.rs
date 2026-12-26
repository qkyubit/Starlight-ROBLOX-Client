//! libdispatch subset. Queues are Objective-C objects (dispatch_release is objc_release).
//! The main queue runs on the main run loop; global queues and serial queues run on a pool of
//! guest worker threads (a serial queue drains on one worker at a time). dispatch_time values
//! are nanoseconds of mach_absolute_time (CLOCK_MONOTONIC).

use super::pthread::{futex_wait, futex_wake};
use crate::objc::{Id, class_named, create_instance, define_class, release, retain, set_state, state};
use std::collections::VecDeque;
use std::ffi::c_char;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering::*};
use std::sync::{Condvar, Mutex, OnceLock};

pub type Work = (usize, extern "C" fn(usize));

struct Queue {
    label: std::ffi::CString,
    main: bool,
    concurrent: bool,
    jobs: Mutex<VecDeque<Work>>,
    draining: AtomicBool,
    context: AtomicUsize,
}

fn queue(q: Id) -> &'static Queue {
    state::<Queue>(q).expect("not a dispatch queue")
}

fn new_queue(label: &str, main: bool, concurrent: bool) -> Id {
    crate::objc::foundation::init();
    let obj = create_instance(class_named("OS_dispatch_queue").unwrap());
    set_state(obj, Queue {
        label: std::ffi::CString::new(label).unwrap_or_default(),
        main,
        concurrent,
        jobs: Mutex::new(VecDeque::new()),
        draining: AtomicBool::new(false),
        context: AtomicUsize::new(0),
    });
    obj
}

fn forever(q: Id) -> Id {
    unsafe { (*crate::objc::header(q)).refs.store(isize::MAX / 2, Relaxed) };
    q
}

pub fn main_queue() -> Id {
    static MAIN: OnceLock<usize> = OnceLock::new();
    *MAIN.get_or_init(|| forever(new_queue("com.apple.main-thread", true, false)))
}
fn global_queue() -> Id {
    static GLOBAL: OnceLock<usize> = OnceLock::new();
    *GLOBAL.get_or_init(|| forever(new_queue("com.apple.root.default-qos", false, true)))
}

// ---- worker pool ------------------------------------------------------------------------------

static POOL: Mutex<VecDeque<Work>> = Mutex::new(VecDeque::new());
static POOL_READY: Condvar = Condvar::new();
static WORKERS: AtomicUsize = AtomicUsize::new(0);
static IDLE: AtomicUsize = AtomicUsize::new(0);

extern "C" fn worker(_: usize) -> usize {
    loop {
        let job = {
            let mut pool = POOL.lock().unwrap();
            loop {
                if let Some(j) = pool.pop_front() {
                    break j;
                }
                IDLE.fetch_add(1, AcqRel);
                pool = POOL_READY.wait(pool).unwrap();
                IDLE.fetch_sub(1, AcqRel);
            }
        };
        let token = crate::objc::pool_push();
        (job.1)(job.0);
        crate::objc::pool_pop(token);
    }
}

fn pool_submit(w: Work) {
    POOL.lock().unwrap().push_back(w);
    // Grow the pool when nobody is idle, up to twice the CPU count (blocking jobs exist).
    let max = 2 * super::posix::ncpu() as usize;
    if IDLE.load(Acquire) == 0 && WORKERS.load(Acquire) < max.max(4) {
        WORKERS.fetch_add(1, AcqRel);
        super::pthread::spawn(worker, 0);
    }
    POOL_READY.notify_one();
}

extern "C" fn drain(q: usize) {
    let qq = queue(q);
    loop {
        let job = qq.jobs.lock().unwrap().pop_front();
        match job {
            Some((ctx, f)) => f(ctx),
            None => {
                qq.draining.store(false, Release);
                // A job may have arrived between the pop and the store.
                if qq.jobs.lock().unwrap().is_empty() || qq.draining.swap(true, AcqRel) {
                    break;
                }
            }
        }
    }
    release(q);
}

pub fn submit(q: Id, w: Work) {
    let qq = queue(q);
    if qq.main {
        let (ctx, f) = (w.0, w.1);
        crate::appkit::runloop::run_on_main(move || f(ctx));
    } else if qq.concurrent {
        pool_submit(w);
    } else {
        qq.jobs.lock().unwrap().push_back(w);
        if !qq.draining.swap(true, AcqRel) {
            pool_submit((retain(q), drain));
        }
    }
}

// ---- blocks as work items ---------------------------------------------------------------------

extern "C" fn run_block(block: usize) {
    let invoke: extern "C" fn(usize) = unsafe { std::mem::transmute(*((block + 16) as *const usize)) };
    invoke(block);
    crate::objc::foundation::block_release(block);
}
fn block_work(block: Id) -> Work {
    (crate::objc::foundation::block_copy(block), run_block)
}

/// For NSOperationQueue: run a block on the main queue or a global one.
pub fn async_block(main: bool, block: Id) {
    submit(if main { main_queue() } else { global_queue() }, block_work(block));
}
extern "C" fn dispatch_async(q: Id, block: Id) {
    submit(q, block_work(block));
}
extern "C" fn dispatch_async_f(q: Id, ctx: usize, f: extern "C" fn(usize)) {
    submit(q, (ctx, f));
}

/// Waits for a job queued behind everything already on `q`.
fn sync(q: Id, ctx: usize, f: extern "C" fn(usize)) {
    let qq = queue(q);
    let on_main = crate::objc::system::is_main_thread();
    if qq.concurrent || (qq.main && on_main) {
        return f(ctx);
    }
    struct Done(AtomicU32, usize, extern "C" fn(usize));
    extern "C" fn run(done: usize) {
        let d = unsafe { &*(done as *const Done) };
        (d.2)(d.1);
        d.0.store(1, Release);
        futex_wake(&d.0, 1);
    }
    let done = Done(AtomicU32::new(0), ctx, f);
    submit(q, (&done as *const Done as usize, run));
    while done.0.load(Acquire) == 0 {
        futex_wait(&done.0, 0, std::ptr::null());
    }
}
extern "C" fn dispatch_sync(q: Id, block: Id) {
    let invoke: extern "C" fn(usize) = unsafe { std::mem::transmute(*((block + 16) as *const usize)) };
    sync(q, block, invoke);
}
extern "C" fn dispatch_sync_f(q: Id, ctx: usize, f: extern "C" fn(usize)) {
    sync(q, ctx, f);
}

// ---- time and delayed work --------------------------------------------------------------------

fn now_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}
const FOREVER: u64 = !0;
/// dispatch_time(base, delta): base 0 is "now"; negative bases are wall-clock (treated as now).
extern "C" fn dispatch_time(base: u64, delta: i64) -> u64 {
    if base == FOREVER {
        return FOREVER;
    }
    let b = if base == 0 || (base as i64) < 0 { now_ns() } else { base };
    (b as i64).saturating_add(delta).max(0) as u64
}
fn seconds_until(when: u64) -> Option<f64> {
    (when != FOREVER).then(|| when.saturating_sub(now_ns()) as f64 * 1e-9)
}

extern "C" fn dispatch_after(when: u64, q: Id, block: Id) {
    let (ctx, f) = block_work(block);
    dispatch_after_f(when, q, ctx, f);
}
extern "C" fn dispatch_after_f(when: u64, q: Id, ctx: usize, f: extern "C" fn(usize)) {
    let delay = seconds_until(when).unwrap_or(f64::MAX);
    if queue(q).main {
        extern "C" fn fire(_obj: usize, packed: usize) {
            let (ctx, f) = *unsafe { Box::from_raw(packed as *mut Work) };
            f(ctx);
        }
        let packed = Box::into_raw(Box::new((ctx, f))) as usize;
        crate::appkit::runloop::add_timer(delay, 0.0, false, crate::appkit::runloop::Action::Callback(fire, packed), 0);
    } else {
        let job = Box::into_raw(Box::new((retain(q), ctx, f, delay)));
        extern "C" fn later(job: usize) -> usize {
            let (q, ctx, f, delay) = *unsafe { Box::from_raw(job as *mut (Id, usize, extern "C" fn(usize), f64)) };
            std::thread::sleep(std::time::Duration::from_secs_f64(delay.min(1e9)));
            submit(q, (ctx, f));
            release(q);
            0
        }
        super::pthread::spawn(later, job as usize);
    }
}

// ---- queues -----------------------------------------------------------------------------------

extern "C" fn dispatch_get_global_queue(_priority: isize, _flags: usize) -> Id {
    global_queue()
}
/// attr NULL is serial; DISPATCH_QUEUE_CONCURRENT is a non-null attribute.
extern "C" fn dispatch_queue_create(label: *const c_char, attr: usize) -> Id {
    let l = if label.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(label) }.to_string_lossy().into_owned() };
    new_queue(&l, false, attr != 0)
}
extern "C" fn dispatch_queue_create_with_target(label: *const c_char, attr: usize, _target: Id) -> Id {
    dispatch_queue_create(label, attr)
}
extern "C" fn dispatch_queue_get_label(q: Id) -> *const c_char {
    let q = if q == 0 { main_queue() } else { q };
    queue(q).label.as_ptr()
}
extern "C" fn dispatch_set_context(q: Id, ctx: usize) {
    if let Some(qq) = state::<Queue>(q) {
        qq.context.store(ctx, Release);
    }
}
extern "C" fn dispatch_ignore2(_a: Id, _b: usize) {}
extern "C" fn dispatch_release(obj: Id) {
    release(obj);
}

// ---- groups and semaphores ----------------------------------------------------------------------

struct Group {
    count: AtomicI32,
    notify: Mutex<Vec<(Id, Work)>>,
}
extern "C" fn dispatch_group_create() -> Id {
    crate::objc::foundation::init();
    let g = create_instance(class_named("OS_dispatch_group").unwrap());
    set_state(g, Group { count: AtomicI32::new(0), notify: Mutex::new(Vec::new()) });
    g
}
extern "C" fn dispatch_group_enter(g: Id) {
    state::<Group>(g).unwrap().count.fetch_add(1, AcqRel);
}
extern "C" fn dispatch_group_leave(g: Id) {
    let gr = state::<Group>(g).unwrap();
    if gr.count.fetch_sub(1, AcqRel) == 1 {
        for (q, w) in gr.notify.lock().unwrap().drain(..) {
            submit(q, w);
            release(q);
        }
    }
}
extern "C" fn dispatch_group_notify(g: Id, q: Id, block: Id) {
    let gr = state::<Group>(g).unwrap();
    let mut notify = gr.notify.lock().unwrap();
    if gr.count.load(Acquire) == 0 {
        drop(notify);
        submit(q, block_work(block));
    } else {
        notify.push((retain(q), block_work(block)));
    }
}

struct Semaphore(AtomicU32);
extern "C" fn dispatch_semaphore_create(value: isize) -> Id {
    crate::objc::foundation::init();
    let s = create_instance(class_named("OS_dispatch_semaphore").unwrap());
    set_state(s, Semaphore(AtomicU32::new(value.max(0) as u32)));
    s
}
extern "C" fn dispatch_semaphore_signal(s: Id) -> isize {
    let c = &state::<Semaphore>(s).unwrap().0;
    c.fetch_add(1, Release);
    futex_wake(c, 1);
    0
}
/// 0 on success, non-zero on timeout.
extern "C" fn dispatch_semaphore_wait(s: Id, timeout: u64) -> isize {
    let c = &state::<Semaphore>(s).unwrap().0;
    let deadline = (timeout != FOREVER).then(|| dispatch_time(timeout, 0));
    loop {
        let v = c.load(Acquire);
        if v > 0 {
            if c.compare_exchange_weak(v, v - 1, AcqRel, Relaxed).is_ok() {
                return 0;
            }
            continue;
        }
        let ts = match deadline {
            None => None,
            Some(d) => {
                let left = d.saturating_sub(now_ns());
                if left == 0 {
                    return 1;
                }
                Some(libc::timespec { tv_sec: (left / 1_000_000_000) as _, tv_nsec: (left % 1_000_000_000) as _ })
            }
        };
        futex_wait(c, 0, ts.as_ref().map_or(std::ptr::null(), |t| t));
    }
}

// ---- sources ------------------------------------------------------------------------------------

/// A source that waits for the end of a process, the one kind the programs ask for (Studio, for its local servers and players).
struct Source {
    pid: libc::pid_t,
    queue: Id,
    handler: AtomicUsize,
    started: AtomicBool,
}
impl Drop for Source {
    fn drop(&mut self) {
        crate::objc::foundation::block_release(*self.handler.get_mut());
        release(self.queue);
    }
}
static TYPE_PROC: usize = 0; // only its address counts
extern "C" fn dispatch_source_create(kind: usize, handle: usize, _events: usize, q: Id) -> Id {
    if kind != &raw const TYPE_PROC as usize {
        eprintln!("starlight-rt: dispatch: a source of an unknown kind");
        return 0;
    }
    crate::objc::foundation::init();
    let s = create_instance(class_named("OS_dispatch_source").unwrap());
    let queue = retain(if q == 0 { global_queue() } else { q });
    set_state(s, Source { pid: handle as _, queue, handler: AtomicUsize::new(0), started: AtomicBool::new(false) });
    s
}
fn set_handler(s: Id, block: Id) {
    if let Some(s) = state::<Source>(s) {
        crate::objc::foundation::block_release(s.handler.swap(block, AcqRel));
    }
}
extern "C" fn dispatch_source_set_event_handler(s: Id, block: Id) {
    set_handler(s, crate::objc::foundation::block_copy(block));
}
extern "C" fn dispatch_source_cancel(s: Id) {
    set_handler(s, 0);
}
/// Sources are made stopped and start with this.
extern "C" fn dispatch_resume(obj: Id) {
    if state::<Source>(obj).is_some_and(|s| !s.started.swap(true, AcqRel)) {
        super::pthread::spawn(watch, retain(obj));
    }
}
// ponytail: a thread per process waited for, which stays until that process ends, cancelled or not.
extern "C" fn watch(source: usize) -> usize {
    let s = state::<Source>(source).unwrap();
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, s.pid, 0) } as libc::c_int;
    if fd >= 0 {
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        while unsafe { libc::poll(&mut p, 1, -1) } < 0 {}
        unsafe { libc::close(fd) };
    } // else it is gone already, which is told as well
    let handler = s.handler.swap(0, AcqRel);
    if handler != 0 {
        submit(s.queue, (handler, run_block));
    }
    release(source);
    0
}

// ---- data -------------------------------------------------------------------------------------

/// dispatch_data_create copies the buffer (the default destructor) and returns an NSData.
extern "C" fn dispatch_data_create(buffer: *const u8, size: usize, _q: Id, _destructor: Id) -> Id {
    let bytes = if buffer.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(buffer, size) }.to_vec() };
    crate::objc::collections::data(bytes)
}

pub fn install() {
    let object = class_named("NSObject");
    for name in ["OS_dispatch_queue", "OS_dispatch_group", "OS_dispatch_semaphore", "OS_dispatch_source"] {
        define_class(name, object, 8, &[], &[]);
    }
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    let mut t = table! {
        "_dispatch_async" => dispatch_async, "_dispatch_async_f" => dispatch_async_f,
        "_dispatch_sync" => dispatch_sync, "_dispatch_sync_f" => dispatch_sync_f,
        "_dispatch_after_f" => dispatch_after_f, "_dispatch_after" => dispatch_after, "_dispatch_time" => dispatch_time,
        "_dispatch_get_global_queue" => dispatch_get_global_queue, "_dispatch_queue_create" => dispatch_queue_create,
        "_dispatch_queue_create_with_target$V2" => dispatch_queue_create_with_target,
        "_dispatch_queue_get_label" => dispatch_queue_get_label, "_dispatch_set_context" => dispatch_set_context,
        "_dispatch_set_finalizer_f" => dispatch_ignore2, "_dispatch_set_target_queue" => dispatch_ignore2,
        "_dispatch_release" => dispatch_release, "_dispatch_group_create" => dispatch_group_create,
        "_dispatch_group_enter" => dispatch_group_enter, "_dispatch_group_leave" => dispatch_group_leave,
        "_dispatch_group_notify" => dispatch_group_notify, "_dispatch_semaphore_create" => dispatch_semaphore_create,
        "_dispatch_semaphore_signal" => dispatch_semaphore_signal, "_dispatch_semaphore_wait" => dispatch_semaphore_wait,
        "_dispatch_data_create" => dispatch_data_create, "_dispatch_resume" => dispatch_resume,
        "_dispatch_source_create" => dispatch_source_create, "_dispatch_source_cancel" => dispatch_source_cancel,
        "_dispatch_source_set_event_handler" => dispatch_source_set_event_handler,
    };
    t.push(("__dispatch_main_q", main_queue()));
    t.push(("__dispatch_source_type_proc", &raw const TYPE_PROC as usize));
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_tells_of_a_process_end() {
        crate::shims::pthread::init_main_thread();
        static TOLD: AtomicU32 = AtomicU32::new(0);
        extern "C" fn told(_block: usize) {
            TOLD.fetch_add(1, AcqRel);
        }
        let watched = |pid: u32| {
            let s = dispatch_source_create(&raw const TYPE_PROC as usize, pid as usize, 1 << 31, 0);
            dispatch_source_set_event_handler(s, crate::objc::foundation::rust_block(told as *const () as usize, 0));
            dispatch_resume(s);
            s
        };
        let wait = |n| (0..200).any(|_| TOLD.load(Acquire) == n || { std::thread::sleep(std::time::Duration::from_millis(10)); false });
        let mut child = std::process::Command::new("cat").stdin(std::process::Stdio::piped()).spawn().unwrap();
        watched(child.id());
        dispatch_source_cancel(watched(child.id())); // this one stays silent
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(TOLD.load(Acquire), 0, "it still runs");
        drop(child.stdin.take());
        assert!(wait(1));
        child.wait().unwrap();
        watched(child.id()); // gone before anyone looked
        assert!(wait(2));
    }
}
